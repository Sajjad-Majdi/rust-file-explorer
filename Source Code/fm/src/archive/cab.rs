//! Microsoft CAB read.
//!
//! The `cab` crate unpacks None, MSZIP and LZX folders. Not read: Quantum folders (the crate has no Quantum
//! decoder) and items that continue into another cabinet of a multi-cabinet set; both are listed and reported in
//! `report.failed` with that reason. Names are read from the raw CFFILE records (UTF-8 flag, else the best code page
//! by `names::decode_legacy`), since the crate decodes them lossily.
use super::*;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};

struct Item {
    /// decoded inside path
    path: String,
    /// the name as the crate knows it (for `read_file`)
    key: String,
    size: u64,
    modified: u64,
    /// why it cannot be read, when it cannot
    blocked: Option<String>,
}

fn rd<const N: usize>(f: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0u8; N];
    f.read_exact(&mut b)?;
    Ok(b)
}

/// The CFFILE records, read straight from the file.
fn items(path: &Path) -> AResult<Vec<Item>> {
    let mut f = BufReader::new(File::open(path)?);
    let h = rd::<36>(&mut f)?;
    if &h[0..4] != b"MSCF" {
        return Err(Error::Unsupported(file_name(path)));
    }
    let coff_files = u32::from_le_bytes(h[16..20].try_into().unwrap()) as u64;
    let n_folders = u16::from_le_bytes([h[26], h[27]]) as usize;
    let n_files = u16::from_le_bytes([h[28], h[29]]) as usize;
    let flags = u16::from_le_bytes([h[30], h[31]]);
    // folder table: after the header, the optional reserve fields and the prev/next cabinet names
    let mut at = 36u64;
    let mut folder_reserve = 0u64;
    if flags & 4 != 0 {
        let r = rd::<4>(&mut f)?;
        let hdr_reserve = u16::from_le_bytes([r[0], r[1]]) as u64;
        folder_reserve = r[2] as u64;
        at += 4 + hdr_reserve;
    }
    f.seek(SeekFrom::Start(at))?;
    for _ in 0..((flags & 1 != 0) as u8 + (flags & 2 != 0) as u8) * 2 {
        // a cabinet name and a disk name, each zero-terminated
        let mut b = [0u8; 1];
        loop {
            f.read_exact(&mut b)?;
            at += 1;
            if b[0] == 0 {
                break;
            }
        }
    }
    f.seek(SeekFrom::Start(at))?;
    let mut ctypes = vec![];
    for _ in 0..n_folders {
        let r = rd::<8>(&mut f)?;
        ctypes.push(u16::from_le_bytes([r[6], r[7]]) & 0x0F);
        if folder_reserve > 0 {
            f.seek(SeekFrom::Current(folder_reserve as i64))?;
        }
    }
    f.seek(SeekFrom::Start(coff_files))?;
    let mut out = Vec::with_capacity(n_files);
    for _ in 0..n_files {
        let r = rd::<16>(&mut f)?;
        let size = u32::from_le_bytes(r[0..4].try_into().unwrap()) as u64;
        let ifolder = u16::from_le_bytes([r[8], r[9]]);
        let date = u16::from_le_bytes([r[10], r[11]]);
        let time = u16::from_le_bytes([r[12], r[13]]);
        let attr = u16::from_le_bytes([r[14], r[15]]);
        let mut raw = vec![];
        let mut b = [0u8; 1];
        loop {
            f.read_exact(&mut b)?;
            if b[0] == 0 || raw.len() > 1024 {
                break;
            }
            raw.push(b[0]);
        }
        let name = if attr & 0x80 != 0 { String::from_utf8_lossy(&raw).into_owned() } else { names::decode_legacy(&raw) };
        let blocked = if ifolder >= 0xFFFD {
            Some("this item continues in another cabinet file of the set (multi-cabinet sets are not read)".to_string())
        } else {
            match ctypes.get(ifolder as usize) {
                Some(2) => Some("Quantum compression is not supported".into()),
                Some(0) | Some(1) | Some(3) => None,
                Some(t) => Some(format!("unknown compression type {t}")),
                None => Some("damaged folder number".into()),
            }
        };
        out.push(Item { path: norm(&name), key: String::from_utf8_lossy(&raw).into_owned(), size, modified: zipfmt::dos_to_filetime(date, time), blocked });
    }
    Ok(out)
}

pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let _ = opts;
    let entries = items(path)?.into_iter().filter(|i| !i.path.is_empty()).map(|i| Entry { path: i.path, is_dir: false, size: i.size, packed: 0, modified: i.modified, encrypted: false }).collect();
    Ok(Listing { format: Some(Format::Cab), entries, names_encrypted: false, volumes: vec![path.to_path_buf()], solid: true })
}

pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let all = items(path)?;
    let mut cab = ::cab::Cabinet::new(BufReader::new(File::open(path)?)).map_err(|e| Error::Other(format!("{}: {e}", file_name(path))))?;
    let mut report = Report::default();
    let wanted: Vec<&Item> = all.iter().filter(|i| !i.path.is_empty() && pick.wants(&i.path) && pick.rel(&i.path).is_some()).collect();
    let mut prog = Progress { done: 0, total: wanted.iter().map(|i| i.size).sum(), current: String::new() };
    for it in &wanted {
        opts.check()?;
        if let Some(why) = &it.blocked {
            report.failed.push((it.path.clone(), why.clone()));
            prog.done += it.size;
            continue;
        }
        let Some(rel) = pick.rel(&it.path) else { continue };
        let Some(target) = safe_join(dest, &rel, &mut report.renamed) else { continue };
        if let Some(parent) = target.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            report.failed.push((it.path.clone(), e.to_string()));
            continue;
        }
        prog.current = it.path.clone();
        let tmp = target.with_file_name(format!("{}.{}.fmpart", file_name(&target), std::process::id()));
        let before = prog.done;
        let res = (|| -> AResult<()> {
            let mut r = cab.read_file(&it.key)?;
            let mut out = io::BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
            copy_with_progress(&mut r, &mut out, opts, &mut prog)?;
            out.flush()?;
            drop(out);
            std::fs::rename(&tmp, &target)?;
            Ok(())
        })();
        match res {
            Ok(()) => {
                set_modified(&target, it.modified);
                report.written += 1;
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                if e == Error::Cancelled {
                    return Err(e);
                }
                prog.done = before + it.size;
                report.failed.push((it.path.clone(), e.to_string()));
            }
        }
    }
    opts.report(&prog);
    if report.written == 0 && !report.failed.is_empty() {
        let (n, why) = &report.failed[0];
        return Err(Error::Other(format!("nothing could be read ({n}: {why})")));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fx(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/archives/cab").join(name)
    }

    #[test]
    fn mszip_and_lzx() {
        for f in ["mszip.cab", "lzx.cab", "none.cab"] {
            let p = fx(f);
            assert_eq!(detect(&p), Some(Format::Cab), "{f}");
            let l = super::super::list(&p, &Opts::default()).unwrap();
            let names: Vec<&str> = l.entries.iter().map(|e| e.path.as_str()).collect();
            assert!(names.contains(&"hello.txt") && names.contains(&"sub/inner.txt"), "{f}: {names:?}");
            let d = std::env::temp_dir().join(format!("fm-cab-{f}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let r = super::super::extract(&p, &d, None, "", &Opts::default()).unwrap();
            assert!(r.failed.is_empty(), "{f}: {:?}", r.failed);
            assert!(std::fs::read_to_string(d.join("hello.txt")).unwrap().starts_with("Hello cab"), "{f}");
            assert!(std::fs::read_to_string(d.join("sub/inner.txt")).unwrap().starts_with("inner"), "{f}");
            let e = l.entries.iter().find(|e| e.path == "hello.txt").unwrap();
            let t = std::fs::metadata(d.join("hello.txt")).unwrap().modified().unwrap();
            assert_eq!(zipfmt::filetime_of(t), e.modified);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn quantum_is_reported() {
        let l = list(&fx("quantum.cab"), &Opts::default()).unwrap();
        assert_eq!(l.entries.len(), 2);
        let d = std::env::temp_dir().join(format!("fm-cab-q-{}", std::process::id()));
        match extract(&fx("quantum.cab"), &d, &Pick::all(), &Opts::default()) {
            Err(Error::Other(s)) => assert!(s.contains("Quantum"), "{s}"),
            r => panic!("{r:?}"),
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn persian_names() {
        let l = list(&fx("names.cab"), &Opts::default()).unwrap();
        assert!(l.entries.iter().any(|e| e.path == "گزارش.txt"), "{:?}", l.entries);
    }
}
