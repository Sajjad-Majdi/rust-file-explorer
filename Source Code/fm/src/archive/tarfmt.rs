//! tar (plain or in gz/bz2/xz/zst/lz4) read; tar.gz / tar.zst write.
//!
//! The compressor is found from the bytes. Names: GNU long names, PAX paths, UTF-8 or old code pages
//! (`names::decode_legacy`). Links never point out of the target folder: a hard link or a symbolic link whose target
//! is a file of the same archive is written as a copy of that file; any other link is skipped and listed in
//! `report.failed`. Progress counts archive bytes read against the archive size (a compressed tar is read in full
//! even for a few items).
use super::single::{self, Codec, Counted};
use super::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::sync::atomic::AtomicU64;

/// The archive's tar byte stream (unpacked when compressed) and a counter of archive bytes read.
fn open(path: &Path) -> AResult<(Box<dyn Read + Send>, Arc<AtomicU64>)> {
    let mut h = [0u8; 6];
    let n = File::open(path)?.read(&mut h)?;
    let counter = Arc::new(AtomicU64::new(0));
    let raw = Counted::new(File::open(path)?, counter.clone());
    let r: Box<dyn Read + Send> = match Codec::sniff(&h[..n]) {
        Some(c) => single::decode(c, raw)?,
        None => Box::new(BufReader::with_capacity(256 * 1024, raw)),
    };
    Ok((r, counter))
}

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    File,
    Dir,
    /// hard link to an inside path (from the archive root)
    Hard(String),
    /// symbolic link with its raw target
    Sym(String),
    /// devices, fifos, global headers: nothing to write
    Skip,
}

struct Item {
    name: String,
    kind: Kind,
    size: u64,
    modified: u64,
}

fn decode_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => names::decode_legacy(raw),
    }
}

fn item<R: Read>(e: &tar::Entry<'_, R>) -> Item {
    use tar::EntryType as T;
    let h = e.header();
    let name = norm(&decode_name(&e.path_bytes()));
    let link = || e.link_name_bytes().map(|b| decode_name(&b)).unwrap_or_default();
    let kind = match h.entry_type() {
        T::Regular | T::Continuous | T::GNUSparse => Kind::File,
        T::Directory => Kind::Dir,
        T::Link => Kind::Hard(norm(&link())),
        T::Symlink => Kind::Sym(link()),
        // very old tars mark a folder only by the trailing slash
        _ if e.path_bytes().ends_with(b"/") => Kind::Dir,
        _ => Kind::Skip,
    };
    let size = if kind == Kind::File { e.size() } else { 0 };
    Item { name, kind, size, modified: h.mtime().map(|t| filetime_from_unix(t as i64)).unwrap_or(0) }
}

pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let mut out = vec![];
    let mut err = None;
    let compressed = single::Codec::sniff(&{
        let mut h = [0u8; 6];
        let n = File::open(path)?.read(&mut h)?;
        h[..n].to_vec()
    })
    .is_some();
    let mut push = |e: io::Result<tar::Entry<'_, Box<dyn Read + Send>>>| -> AResult<bool> {
        opts.check()?;
        match e {
            Ok(e) => {
                let it = item(&e);
                if it.kind != Kind::Skip && !it.name.is_empty() {
                    out.push(Entry { path: it.name, is_dir: it.kind == Kind::Dir, size: it.size, packed: if compressed { 0 } else { it.size }, modified: it.modified, encrypted: false });
                }
                Ok(true)
            }
            Err(e) => {
                err = Some(e.to_string());
                Ok(false)
            }
        }
    };
    if compressed {
        let (r, _) = open(path)?;
        let mut a = tar::Archive::new(r);
        for e in a.entries()? {
            if !push(e)? {
                break;
            }
        }
    } else {
        // a plain tar: jump over the data instead of reading it
        let mut a = tar::Archive::new(BufReader::new(File::open(path)?));
        for e in a.entries_with_seek()? {
            opts.check()?;
            match e {
                Ok(e) => {
                    let it = item(&e);
                    if it.kind != Kind::Skip && !it.name.is_empty() {
                        out.push(Entry { path: it.name, is_dir: it.kind == Kind::Dir, size: it.size, packed: it.size, modified: it.modified, encrypted: false });
                    }
                }
                Err(e) => {
                    err = Some(e.to_string());
                    break;
                }
            }
        }
    }
    if out.is_empty()
        && let Some(e) = err
    {
        return Err(Error::Other(format!("not a readable tar: {e}")));
    }
    Ok(Listing { format: Some(Format::Tar), entries: out, names_encrypted: false, volumes: vec![path.to_path_buf()], solid: compressed })
}

/// `a/b/../c` -> `a/c`; None when the path climbs above the root.
fn resolve(p: &str) -> Option<String> {
    let mut out: Vec<&str> = vec![];
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            s => out.push(s),
        }
    }
    Some(out.join("/"))
}

pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let (r, counter) = open(path)?;
    let mut prog = Progress { done: 0, total: std::fs::metadata(path)?.len(), current: String::new() };
    let mut report = Report::default();
    let mut a = tar::Archive::new(r);
    // inside path -> file written on disk (link targets)
    let mut written: HashMap<String, PathBuf> = HashMap::new();
    let mut links: Vec<(String, String, PathBuf)> = vec![];
    let mut any = false;
    let mut stream_err = None;
    for e in a.entries()? {
        opts.check()?;
        let mut e = match e {
            Ok(e) => e,
            Err(err) => {
                stream_err = Some(err.to_string());
                break;
            }
        };
        any = true;
        let it = item(&e);
        if it.kind == Kind::Skip || it.name.is_empty() || !pick.wants(&it.name) {
            continue;
        }
        let Some(rel) = pick.rel(&it.name) else { continue };
        let Some(target) = safe_join(dest, &rel, &mut report.renamed) else { continue };
        match &it.kind {
            Kind::Dir => {
                if let Err(err) = std::fs::create_dir_all(&target) {
                    report.failed.push((it.name.clone(), err.to_string()));
                }
            }
            Kind::Hard(t) => links.push((it.name.clone(), t.clone(), target)),
            Kind::Sym(t) => {
                // relative to the link's own folder; an absolute target is outside by definition
                let base = it.name.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                let inside = if t.starts_with('/') || t.contains(':') { None } else { resolve(&format!("{base}/{}", t.replace('\\', "/"))) };
                links.push((it.name.clone(), inside.unwrap_or_else(|| format!("\0{t}")), target));
            }
            Kind::File => {
                if let Some(parent) = target.parent()
                    && let Err(err) = std::fs::create_dir_all(parent)
                {
                    report.failed.push((it.name.clone(), err.to_string()));
                    continue;
                }
                prog.current = it.name.clone();
                let tmp = target.with_file_name(format!("{}.{}.fmpart", file_name(&target), std::process::id()));
                let res = (|| -> AResult<()> {
                    let mut out = File::create(&tmp)?;
                    single::copy_counted(&mut e, &mut out, &counter, opts, &mut prog)?;
                    out.flush()?;
                    drop(out);
                    std::fs::rename(&tmp, &target)?;
                    Ok(())
                })();
                match res {
                    Ok(()) => {
                        set_modified(&target, it.modified);
                        report.written += 1;
                        written.insert(it.name.clone(), target);
                    }
                    Err(Error::Cancelled) => {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(Error::Cancelled);
                    }
                    Err(err) => {
                        let _ = std::fs::remove_file(&tmp);
                        report.failed.push((it.name.clone(), err.to_string()));
                    }
                }
                opts.report(&prog);
            }
            Kind::Skip => {}
        }
    }
    // links: a copy of a file written above, never a real link (it could point out of the target folder)
    for (name, to, target) in links {
        opts.check()?;
        let src = (!to.starts_with('\0')).then(|| written.get(&to)).flatten();
        match src {
            Some(src) => match target.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::copy(src, &target)) {
                Ok(_) => report.written += 1,
                Err(err) => report.failed.push((name, err.to_string())),
            },
            None => {
                let shown = to.trim_start_matches('\0');
                report.failed.push((name, format!("link to {shown} not created (its target is not a file of this archive)")));
            }
        }
    }
    if let Some(err) = stream_err {
        if !any {
            return Err(Error::Other(format!("not a readable tar: {err}")));
        }
        report.failed.push(("(rest of the archive)".into(), err));
    }
    prog.done = prog.total;
    opts.report(&prog);
    if report.written == 0 && !report.failed.is_empty() {
        let (n, why) = &report.failed[0];
        return Err(Error::Other(format!("nothing could be read ({n}: {why})")));
    }
    Ok(report)
}

/// A file reader for `create`: checks the cancel flag and adds to the progress.
struct ProgRead<'a> {
    inner: File,
    opts: &'a Opts,
    prog: &'a mut Progress,
    last: std::time::Instant,
}

impl Read for ProgRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.opts.cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.prog.done += n as u64;
        if self.last.elapsed().as_millis() >= 50 {
            self.opts.report(self.prog);
            self.last = std::time::Instant::now();
        }
        Ok(n)
    }
}

pub fn create(sources: &[PathBuf], out: &Path, co: &CreateOpts, opts: &Opts) -> AResult<()> {
    let items = walk_sources(sources)?;
    let mut total = 0;
    for (disk, _, is_dir) in &items {
        if !is_dir {
            total += std::fs::metadata(disk).map(|m| m.len()).unwrap_or(0);
        }
    }
    let mut prog = Progress { done: 0, total, current: String::new() };
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(out)?;
    let w = BufWriter::with_capacity(1 << 20, file);
    let lvl = co.level.min(9);
    let enc: Box<dyn Write> = match co.format {
        CreateFormat::TarGz => Box::new(flate2::write::GzEncoder::new(w, flate2::Compression::new(lvl as u32))),
        CreateFormat::TarZst => {
            let z = [1, 1, 2, 3, 5, 7, 9, 12, 15, 19][lvl as usize];
            Box::new(zstd::stream::write::Encoder::new(w, z)?.auto_finish())
        }
        _ => return Err(Error::Other("not a tar format".into())),
    };
    let mut b = tar::Builder::new(enc);
    for (disk, inside, is_dir) in &items {
        opts.check()?;
        let md = std::fs::metadata(disk)?;
        let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        let mut h = tar::Header::new_gnu();
        h.set_mtime(mtime);
        if *is_dir {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            b.append_data(&mut h, format!("{inside}/"), io::empty())?;
            continue;
        }
        h.set_entry_type(tar::EntryType::Regular);
        h.set_mode(0o644);
        h.set_size(md.len());
        prog.current = inside.clone();
        let r = ProgRead { inner: File::open(disk)?, opts, prog: &mut prog, last: std::time::Instant::now() };
        if let Err(e) = b.append_data(&mut h, inside, r) {
            return Err(if opts.cancelled() { Error::Cancelled } else { Error::Io(e.to_string()) });
        }
    }
    let mut enc = b.into_inner()?;
    enc.flush()?;
    // the zstd encoder finishes when dropped; gzip finishes here
    drop(enc);
    opts.report(&prog);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fx(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/archives/tar").join(name)
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fm-tar-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_compressor() {
        // the names say nothing: the bytes decide
        for f in ["plain.tar", "t.tgz", "t.tbz", "t.txz", "t.tzst", "t.tlz4", "gz_named.bin"] {
            let p = fx(f);
            assert_eq!(detect(&p), Some(Format::Tar), "{f}");
            let l = super::super::list(&p, &Opts::default()).unwrap();
            assert!(l.entries.iter().any(|e| e.path == "dir/hello.txt" && e.size > 0), "{f}: {:?}", l.entries);
            let d = tmp(f);
            let r = extract(&p, &d, &Pick::all(), &Opts::default()).unwrap();
            assert!(r.failed.is_empty(), "{f}: {:?}", r.failed);
            assert!(std::fs::read_to_string(d.join("dir/hello.txt")).unwrap().starts_with("Hello tar"));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn long_and_unicode_names() {
        let l = list(&fx("names.tar.gz"), &Opts::default()).unwrap();
        let long = format!("{}/file.txt", "deep-folder-name".repeat(8));
        let names: Vec<&str> = l.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(names.contains(&long.as_str()), "GNU long: {names:?}");
        assert!(names.contains(&"پوشه/فایل فارسی.txt"), "{names:?}");
        let pax = format!("pax/{}.txt", "خیلی-طولانی-".repeat(12));
        assert!(names.contains(&pax.as_str()), "PAX: {names:?}");
        let d = tmp("names");
        let r = extract(&fx("names.tar.gz"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        assert!(d.join("پوشه/فایل فارسی.txt").exists());
        assert!(d.join(&long).exists());
        // the modified time is kept
        let t = std::fs::metadata(d.join("پوشه/فایل فارسی.txt")).unwrap().modified().unwrap();
        assert_eq!(zipfmt::filetime_of(t), filetime_from_unix(1_400_000_000));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn links_stay_inside() {
        let d = tmp("links");
        let r = extract(&fx("links.tar"), &d, &Pick::all(), &Opts::default()).unwrap();
        // the hard link and the inside symlink become copies; the outside ones are refused
        assert_eq!(std::fs::read_to_string(d.join("hard.txt")).unwrap(), "target text");
        assert_eq!(std::fs::read_to_string(d.join("sub/sym.txt")).unwrap(), "target text");
        let failed: Vec<&str> = r.failed.iter().map(|f| f.0.as_str()).collect();
        assert!(failed.contains(&"evil_abs") && failed.contains(&"evil_up") && failed.contains(&"evil_hard"), "{:?}", r.failed);
        // nothing appeared outside the target
        assert!(!d.parent().unwrap().join("escaped.txt").exists());
        // the path traversal item lands inside
        assert!(d.join("up.txt").exists() || d.join("x/up.txt").exists());
        for e in walk(&d) {
            assert!(e.starts_with(&d));
            assert!(!std::fs::symlink_metadata(&e).unwrap().file_type().is_symlink());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    fn walk(d: &Path) -> Vec<PathBuf> {
        let mut v = vec![];
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                v.extend(walk(&p));
            }
            v.push(p);
        }
        v
    }

    #[test]
    fn damaged_tar() {
        // the gzip stream is cut in the middle of the third file: the first two come out
        let d = tmp("cut");
        let r = extract(&fx("cut.tar.gz"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.written, 2, "{r:?}");
        assert!(!r.failed.is_empty());
        assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".fmpart")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn create_roundtrip() {
        let src = tmp("src");
        std::fs::create_dir_all(src.join("ریشه/sub")).unwrap();
        std::fs::write(src.join("ریشه/a.txt"), "aaa ".repeat(2000)).unwrap();
        std::fs::write(src.join(format!("ریشه/sub/{}.txt", "n".repeat(150))), "long name").unwrap();
        set_modified(&src.join("ریشه/a.txt"), filetime_from_unix(1_300_000_000));
        for (fmt, level) in [(CreateFormat::TarGz, 6u8), (CreateFormat::TarZst, 3), (CreateFormat::TarGz, 0)] {
            let out = src.parent().unwrap().join(format!("fm-tar-out-{}-{level}-{}.{}", fmt.ext().len(), std::process::id(), fmt.ext()));
            let _ = std::fs::remove_file(&out);
            let co = CreateOpts { format: fmt, level, password: None, encrypt_names: false };
            create(&[src.join("ریشه")], &out, &co, &Opts::default()).unwrap();
            assert_eq!(detect(&out), Some(Format::Tar));
            let d = tmp("dst");
            let r = extract(&out, &d, &Pick::all(), &Opts::default()).unwrap();
            assert_eq!(r.written, 2);
            assert_eq!(std::fs::read_to_string(d.join("ریشه/a.txt")).unwrap(), "aaa ".repeat(2000));
            assert!(d.join(format!("ریشه/sub/{}.txt", "n".repeat(150))).exists());
            let t = std::fs::metadata(d.join("ریشه/a.txt")).unwrap().modified().unwrap();
            assert_eq!(zipfmt::filetime_of(t), filetime_from_unix(1_300_000_000));
            let _ = std::fs::remove_dir_all(&d);
            let _ = std::fs::remove_file(&out);
        }
        // a cancelled run leaves no archive
        let o = Opts::default();
        o.cancel.store(true, Ordering::Relaxed);
        let out = src.parent().unwrap().join(format!("fm-tar-cancel-{}.tar.gz", std::process::id()));
        let co = CreateOpts { format: CreateFormat::TarGz, level: 6, password: None, encrypt_names: false };
        assert_eq!(super::super::create(&[src.join("ریشه")], &out, &co, &o).unwrap_err(), Error::Cancelled);
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&src);
    }
}
