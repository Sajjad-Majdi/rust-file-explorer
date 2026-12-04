//! one compressed file (.gz .bz2 .xz .zst .lz4) with no tar inside.
//!
//! The compressor is found from the first bytes, never the name. Joined streams (several gzip members, bzip2
//! streams, xz streams, zstd or lz4 frames one after the other) are read as one. Progress counts compressed bytes
//! read against the file size (the unpacked size is often not stored).
use super::*;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::sync::atomic::AtomicU64;

/// The stream compressors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Gzip,
    Bzip2,
    Xz,
    Zstd,
    Lz4,
}

impl Codec {
    /// The compressor from the first bytes of a stream.
    pub fn sniff(h: &[u8]) -> Option<Codec> {
        if h.starts_with(&[0x1F, 0x8B]) {
            Some(Codec::Gzip)
        } else if h.starts_with(b"BZh") {
            Some(Codec::Bzip2)
        } else if h.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
            Some(Codec::Xz)
        } else if h.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            Some(Codec::Zstd)
        } else if h.starts_with(&[0x04, 0x22, 0x4D, 0x18]) {
            Some(Codec::Lz4)
        } else {
            None
        }
    }

    fn exts(self) -> &'static [&'static str] {
        match self {
            Codec::Gzip => &["gz", "gzip", "z"],
            Codec::Bzip2 => &["bz2", "bzip2", "bz"],
            Codec::Xz => &["xz", "lzma"],
            Codec::Zstd => &["zst", "zstd"],
            Codec::Lz4 => &["lz4"],
        }
    }
}

/// Counts the bytes read through it (shared, so a progress loop can read it while the decoder owns the reader).
pub struct Counted<R> {
    inner: R,
    pub n: Arc<AtomicU64>,
}

impl<R> Counted<R> {
    pub fn new(inner: R, n: Arc<AtomicU64>) -> Counted<R> {
        Counted { inner, n }
    }
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let k = self.inner.read(buf)?;
        self.n.fetch_add(k as u64, Ordering::Relaxed);
        Ok(k)
    }
}

/// Wrap a raw stream in the decoder for its codec.
pub fn decode<R: Read + Send + 'static>(codec: Codec, r: R) -> io::Result<Box<dyn Read + Send>> {
    let r = BufReader::with_capacity(256 * 1024, r);
    Ok(match codec {
        Codec::Gzip => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Codec::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Codec::Xz => Box::new(liblzma::read::XzDecoder::new_multi_decoder(r)),
        Codec::Zstd => Box::new(zstd::stream::read::Decoder::with_buffer(r)?),
        Codec::Lz4 => Box::new(lz4_flex::frame::FrameDecoder::new(r)),
    })
}

/// Open a compressed file: its codec, the unpacking reader, and a counter of compressed bytes read.
pub fn open(path: &Path) -> AResult<(Codec, Box<dyn Read + Send>, Arc<AtomicU64>)> {
    let mut f = File::open(path)?;
    let mut h = [0u8; 6];
    let n = read_some(&mut f, &mut h)?;
    let codec = Codec::sniff(&h[..n]).ok_or_else(|| Error::Unsupported(file_name(path)))?;
    let f = File::open(path)?;
    let n = Arc::new(AtomicU64::new(0));
    let r = decode(codec, Counted { inner: f, n: n.clone() })?;
    Ok((codec, r, n))
}

fn read_some(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// True when the compressed stream holds a tar (its first 512 bytes after unpacking carry "ustar" at 257, or form
/// an old-style tar header with a right checksum).
pub fn holds_tar(path: &Path) -> bool {
    let Ok((_, mut r, _)) = open(path) else { return false };
    let mut h = [0u8; 512];
    match read_some(&mut r, &mut h) {
        Ok(512) => is_tar_header(&h),
        _ => false,
    }
}

/// A tar header: the "ustar" magic, or (old v7 tar) a checksum that matches.
pub fn is_tar_header(h: &[u8; 512]) -> bool {
    if &h[257..262] == b"ustar" {
        return true;
    }
    if h[0] == 0 {
        return false;
    }
    let field = std::str::from_utf8(&h[148..156]).unwrap_or("");
    let want = u32::from_str_radix(field.trim_matches(|c: char| c == '\0' || c == ' '), 8);
    let sum: u32 = h.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { b as u32 }).sum();
    want == Ok(sum)
}

/// The name and time of the one item: the gzip header's name and time when stored, else the file name without the
/// compressor's extension and the file's own time.
fn item_of(path: &Path) -> AResult<(Codec, String, u64, u64)> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut head = vec![0u8; 64 * 1024];
    let n = read_some(&mut f, &mut head)?;
    head.truncate(n);
    let codec = Codec::sniff(&head).ok_or_else(|| Error::Unsupported(file_name(path)))?;
    let fname = file_name(path);
    let mut name = match fname.rsplit_once('.') {
        Some((stem, ext)) if codec.exts().contains(&ext.to_ascii_lowercase().as_str()) && !stem.is_empty() => stem.to_string(),
        Some((stem, ext)) if ext.eq_ignore_ascii_case("tgz") || ext.eq_ignore_ascii_case("tbz2") || ext.eq_ignore_ascii_case("txz") => format!("{stem}.tar"),
        _ => fname.clone(),
    };
    let mut modified = std::fs::metadata(path).and_then(|m| m.modified()).map(zipfmt::filetime_of).unwrap_or(0);
    let mut size = 0u64;
    match codec {
        Codec::Gzip if head.len() >= 10 => {
            let flg = head[3];
            let mtime = u32::from_le_bytes(head[4..8].try_into().unwrap());
            if mtime != 0 {
                modified = filetime_from_unix(mtime as i64);
            }
            let mut i = 10;
            if flg & 4 != 0 && i + 2 <= head.len() {
                i += 2 + u16::from_le_bytes([head[i], head[i + 1]]) as usize;
            }
            if flg & 8 != 0 && i < head.len()
                && let Some(z) = head[i..].iter().position(|&b| b == 0)
            {
                let raw = &head[i..i + z];
                // only the last part of a stored path, and never an empty one
                let s = names::decode_legacy(raw);
                if let Some(base) = norm(&s).rsplit('/').next().filter(|b| !b.is_empty() && *b != "..") {
                    name = base.to_string();
                }
            }
            // ISIZE: the unpacked size mod 4 GB (right for one member under 4 GB)
            if len >= 18 {
                let mut t = [0u8; 4];
                use std::io::{Seek, SeekFrom};
                f.seek(SeekFrom::End(-4))?;
                f.read_exact(&mut t)?;
                size = u32::from_le_bytes(t) as u64;
            }
        }
        Codec::Zstd if head.len() >= 6 => {
            // frame header: the content size when stored
            let fhd = head[4];
            let fcs_flag = fhd >> 6;
            let single = fhd & 0x20 != 0;
            let did = [0usize, 1, 2, 4][(fhd & 3) as usize];
            let at = 5 + if single { 0 } else { 1 } + did;
            let fcs_len = match fcs_flag {
                0 => single as usize,
                1 => 2,
                2 => 4,
                _ => 8,
            };
            if fcs_len > 0 && at + fcs_len <= head.len() {
                let mut v = [0u8; 8];
                v[..fcs_len].copy_from_slice(&head[at..at + fcs_len]);
                size = u64::from_le_bytes(v) + if fcs_len == 2 { 256 } else { 0 };
            }
        }
        Codec::Lz4 if head.len() >= 14 => {
            if head[4] & 0x08 != 0 {
                size = u64::from_le_bytes(head[6..14].try_into().unwrap());
            }
        }
        _ => {}
    }
    Ok((codec, name, modified, size))
}

pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let _ = opts;
    let (_, name, modified, size) = item_of(path)?;
    let packed = std::fs::metadata(path)?.len();
    Ok(Listing { format: Some(Format::Single), entries: vec![Entry { path: name, is_dir: false, size, packed, modified, encrypted: false }], volumes: vec![path.to_path_buf()], names_encrypted: false, solid: false })
}

pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let (_, name, modified, _) = item_of(path)?;
    let mut report = Report::default();
    if !pick.wants(&name) {
        return Ok(report);
    }
    let Some(rel) = pick.rel(&name) else { return Ok(report) };
    let Some(target) = safe_join(dest, &rel, &mut report.renamed) else { return Ok(report) };
    let (_, mut r, counter) = open(path)?;
    let total = std::fs::metadata(path)?.len();
    let mut prog = Progress { done: 0, total, current: name.clone() };
    let tmp = target.with_file_name(format!("{}.{}.fmpart", file_name(&target), std::process::id()));
    let res = (|| -> AResult<()> {
        let mut out = File::create(&tmp)?;
        copy_counted(&mut r, &mut out, &counter, opts, &mut prog)?;
        out.flush()?;
        drop(out);
        std::fs::rename(&tmp, &target)?;
        Ok(())
    })();
    match res {
        Ok(()) => {
            set_modified(&target, modified);
            report.written = 1;
            Ok(report)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            match e {
                Error::Cancelled => Err(e),
                // a damaged stream: nothing usable was written
                e => Err(Error::Other(format!("{name}: {e}"))),
            }
        }
    }
}

/// Copy with cancel checks; progress is the compressed bytes read (`counter`) against `prog.total`.
pub fn copy_counted(from: &mut dyn Read, to: &mut dyn Write, counter: &AtomicU64, opts: &Opts, prog: &mut Progress) -> AResult<u64> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut all = 0u64;
    let mut last = std::time::Instant::now();
    loop {
        opts.check()?;
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Io(e.to_string())),
        };
        to.write_all(&buf[..n])?;
        all += n as u64;
        if last.elapsed().as_millis() >= 50 {
            prog.done = counter.load(Ordering::Relaxed).min(prog.total);
            opts.report(prog);
            last = std::time::Instant::now();
        }
    }
    prog.done = counter.load(Ordering::Relaxed).min(prog.total);
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fx(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/archives/single").join(name)
    }

    #[test]
    fn every_codec() {
        for f in ["note.txt.gz", "note.txt.bz2", "note.txt.xz", "note.txt.zst", "note.txt.lz4", "joined.txt.gz"] {
            let p = fx(f);
            assert_eq!(detect(&p), Some(Format::Single), "{f}");
            let l = super::super::list(&p, &Opts::default()).unwrap();
            let e = &l.entries[0];
            let want = if f.starts_with("joined") { "joined.txt" } else { "note.txt" };
            assert_eq!(e.path, want, "{f}");
            let d = std::env::temp_dir().join(format!("fm-single-{f}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let r = super::super::extract(&p, &d, None, "", &Opts::default()).unwrap();
            assert_eq!(r.written, 1);
            let text = std::fs::read_to_string(d.join(want)).unwrap();
            if f.starts_with("joined") {
                assert_eq!(text, "part one\npart two\n");
            } else {
                assert!(text.starts_with("A single compressed note."), "{f}");
                if e.size != 0 {
                    assert_eq!(e.size, text.len() as u64, "{f}");
                }
            }
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn gzip_header_name_and_time() {
        // the gzip header holds another name and a time: both are used
        let l = list(&fx("renamed.gz"), &Opts::default()).unwrap();
        assert_eq!(l.entries[0].path, "original name.txt");
        assert_eq!(l.entries[0].modified, filetime_from_unix(1_600_000_000));
    }

    #[test]
    fn damaged_stream() {
        let d = std::env::temp_dir().join(format!("fm-single-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert!(extract(&fx("cut.txt.gz"), &d, &Pick::all(), &Opts::default()).is_err());
        // no half file left under the real name or a temp name
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
