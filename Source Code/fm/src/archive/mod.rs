//! Our own archive engine: list, extract (all or chosen items) and create archives with no installed tool.
//! - Read: ZIP (ZipCrypto, AES-128/256, Zip64, split .z01/.zip.001, Deflate64/BZip2/LZMA/Zstd/XZ, old non-UTF-8 names
//!   decoded by guess: UTF-8, CP1256 Persian/Arabic, CP437), 7z (LZMA/LZMA2/PPMd/BZip2/Deflate/BCJ/BCJ2/ARM, AES-256,
//!   encrypted headers, solid, .7z.001 volumes), RAR 4 and 5 (UnRAR source built in: encrypted data and names,
//!   .part1.rar / .r00 volumes, solid), tar (+ gz/bz2/xz/zst/lz4), plain .gz/.bz2/.xz/.zst/.lz4, ISO 9660/Joliet, CAB.
//! - Write: ZIP (optional AES-256), 7z (optional AES-256, optional encrypted names), tar.gz, tar.zst; level 0-9.
//!   RAR cannot be written (only WinRAR's own licence allows it).
//! - Every run: a cancel flag, progress, safe paths (nothing lands outside the target folder), names Windows refuses
//!   (CON, AUX, trailing dot or space, `<>:"|?*`) are changed instead of failing, modified times kept, and a damaged
//!   archive gives what can be read plus the list of what failed.
//!
//! Each format lives in its own file and fills the same three calls: `list`, `extract`, `create`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub mod cab;
pub mod iso;
pub mod names;
pub mod rar;
pub mod sevenz;
pub mod single;
pub mod tarfmt;
pub mod volumes;
pub mod zipfmt;

#[cfg(test)]
mod tests;

/// The archive kinds the engine knows. `Single` = one compressed file (.gz, .bz2, .xz, .zst, .lz4) with no tar inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Rar,
    /// tar, plain or inside a compressor (the compressor is found from the bytes)
    Tar,
    Single,
    Iso,
    Cab,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Zip => "ZIP",
            Format::SevenZ => "7z",
            Format::Rar => "RAR",
            Format::Tar => "TAR",
            Format::Single => "compressed file",
            Format::Iso => "ISO",
            Format::Cab => "CAB",
        }
    }
}

/// One item inside an archive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    /// Path inside the archive with `/` between parts, already decoded to Unicode, no leading `/` or `./`.
    pub path: String,
    pub is_dir: bool,
    /// Unpacked size in bytes (0 when unknown).
    pub size: u64,
    /// Packed size in bytes (0 when unknown or solid).
    pub packed: u64,
    /// Last modified, Windows FILETIME (100-ns ticks since 1601), 0 when unknown.
    pub modified: u64,
    pub encrypted: bool,
}

/// What `list` found.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub format: Option<Format>,
    pub entries: Vec<Entry>,
    /// Item names themselves are encrypted (7z / RAR with encrypted headers): nothing is listed without the password.
    pub names_encrypted: bool,
    /// Every volume file this archive spans (first one first); one item for a single-file archive.
    pub volumes: Vec<PathBuf>,
    /// Solid archive (one item cannot be read without the ones before it): extracting a few items still reads all.
    pub solid: bool,
}

/// Why a run stopped.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The archive (or its names) is encrypted and no password was given.
    NeedPassword,
    /// The password given does not open it.
    WrongPassword,
    Cancelled,
    /// Not an archive this engine reads (or the bytes are too damaged to tell).
    Unsupported(String),
    /// A volume of a multi-part archive is missing (its file name).
    MissingVolume(String),
    Io(String),
    /// Anything else, with the reason.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NeedPassword => write!(f, "this archive is protected with a password"),
            Error::WrongPassword => write!(f, "the password does not open this archive"),
            Error::Cancelled => write!(f, "cancelled"),
            Error::Unsupported(s) => write!(f, "not a supported archive: {s}"),
            Error::MissingVolume(s) => write!(f, "a part of this archive is missing: {s}"),
            Error::Io(s) => write!(f, "{s}"),
            Error::Other(s) => write!(f, "{s}"),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(sevenz::io_text(&e))
    }
}

pub type AResult<T> = Result<T, Error>;

/// Where a run is: bytes written so far of the total to write, and the item being written now.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub current: String,
}

/// Options of a run. Clone it freely: the cancel flag and the progress callback are shared.
#[derive(Clone, Default)]
pub struct Opts {
    pub password: Option<String>,
    /// Set to true from any thread to stop the run (it returns `Error::Cancelled`; files already written stay).
    pub cancel: Arc<AtomicBool>,
    /// Called now and then (at most ~20 times a second is fine) from the worker thread.
    pub progress: Option<Arc<dyn Fn(&Progress) + Send + Sync>>,
}

impl Opts {
    pub fn with_password(pw: Option<&str>) -> Opts {
        Opts { password: pw.map(str::to_string), ..Default::default() }
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    /// `Err(Cancelled)` once the flag is set: call it between items and inside long copies.
    pub fn check(&self) -> AResult<()> {
        if self.cancelled() { Err(Error::Cancelled) } else { Ok(()) }
    }
    pub fn report(&self, p: &Progress) {
        if let Some(cb) = &self.progress {
            cb(p);
        }
    }
}

/// The result of an extract: how many items were written and which ones failed (path inside the archive, reason).
/// A damaged archive gives `Ok` with `failed` filled; only a run that wrote nothing at all for a password, a missing
/// volume or an unreadable archive returns `Err`.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub written: usize,
    pub failed: Vec<(String, String)>,
    /// Item names that had to change on disk (inside path -> name used), e.g. `CON.txt` -> `CON_.txt`.
    pub renamed: Vec<(String, String)>,
}

/// What to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateFormat {
    Zip,
    SevenZ,
    TarGz,
    TarZst,
}

impl CreateFormat {
    pub fn ext(self) -> &'static str {
        match self {
            CreateFormat::Zip => "zip",
            CreateFormat::SevenZ => "7z",
            CreateFormat::TarGz => "tar.gz",
            CreateFormat::TarZst => "tar.zst",
        }
    }
}

/// Options of `create`.
#[derive(Clone, Debug)]
pub struct CreateOpts {
    pub format: CreateFormat,
    /// 0 = store, 1 = fastest .. 9 = smallest (each format maps it to its own scale).
    pub level: u8,
    /// AES-256 (ZIP and 7z only; tar formats refuse a password).
    pub password: Option<String>,
    /// 7z only: encrypt the item names too (the archive shows nothing without the password).
    pub encrypt_names: bool,
}

/// The kind of archive from its first bytes (and, for ISO, bytes at 32 KB); the name is only a hint for tar/single.
pub fn detect(path: &Path) -> Option<Format> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = [0u8; 512];
    let n = f.read(&mut h).ok()?;
    let h = &h[..n];
    if h.starts_with(b"PK\x03\x04") || h.starts_with(b"PK\x05\x06") || h.starts_with(b"PK\x07\x08") {
        return Some(Format::Zip);
    }
    if h.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some(Format::SevenZ);
    }
    if h.starts_with(b"Rar!\x1A\x07") {
        return Some(Format::Rar);
    }
    if h.starts_with(b"MSCF") {
        return Some(Format::Cab);
    }
    if n >= 262 && &h[257..262] == b"ustar" {
        return Some(Format::Tar);
    }
    if h.starts_with(&[0x1F, 0x8B]) || h.starts_with(b"BZh") || h.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) || h.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) || h.starts_with(&[0x04, 0x22, 0x4D, 0x18]) {
        // a compressor: tar inside it, or one plain file
        return Some(if single::holds_tar(path) { Format::Tar } else { Format::Single });
    }
    let mut iso = [0u8; 6];
    if f.seek(SeekFrom::Start(0x8000)).is_ok() && f.read_exact(&mut iso).is_ok() && &iso[1..6] == b"CD001" {
        return Some(Format::Iso);
    }
    // a later volume or a split zip's .zip.001 / .z01: the first volume decides
    if let Some(first) = volumes::first_volume(path)
        && first != path
    {
        return detect(&first);
    }
    None
}

/// Everything inside the archive (all volumes are found from any one of them).
pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let path = volumes::first_volume(path).unwrap_or_else(|| path.to_path_buf());
    let fmt = detect(&path).ok_or_else(|| Error::Unsupported(file_name(&path)))?;
    let mut l = match fmt {
        Format::Zip => zipfmt::list(&path, opts),
        Format::SevenZ => sevenz::list(&path, opts),
        Format::Rar => rar::list(&path, opts),
        Format::Tar => tarfmt::list(&path, opts),
        Format::Single => single::list(&path, opts),
        Format::Iso => iso::list(&path, opts),
        Format::Cab => cab::list(&path, opts),
    }?;
    l.format = Some(fmt);
    if l.volumes.is_empty() {
        l.volumes = vec![path];
    }
    Ok(l)
}

/// Extract into `dest` (made when missing). `select` = inside paths to extract (a folder brings everything under it);
/// `None` = everything. Items keep their folders below `dest`, except that `strip` leading inside folders are
/// dropped (Extract of a selection inside a browsed subfolder writes from that folder down).
pub fn extract(path: &Path, dest: &Path, select: Option<&[String]>, strip: &str, opts: &Opts) -> AResult<Report> {
    let path = volumes::first_volume(path).unwrap_or_else(|| path.to_path_buf());
    let fmt = detect(&path).ok_or_else(|| Error::Unsupported(file_name(&path)))?;
    std::fs::create_dir_all(dest)?;
    let pick = Pick::new(select, strip);
    let r = extract_fmt(fmt, &path, dest, &pick, opts);
    // a multi-part set whose middle part is shorter than the others: that part is cut or damaged, say which
    let parts = volumes::all_volumes(&path);
    let short = short_part(&parts);
    match (r, short) {
        (Err(e @ (Error::NeedPassword | Error::WrongPassword | Error::Cancelled | Error::MissingVolume(_))), _) => Err(e),
        // one plain sentence instead of the decoder's own words (and no second note when the format added one)
        (Err(_), Some(part)) => Err(Error::Other(format!("Part {part} is cut short or damaged: nothing could be extracted"))),
        (Ok(mut rep), Some(part)) if !rep.failed.is_empty() => {
            for f in &mut rep.failed {
                f.1 = format!("part {part} is cut short or damaged");
            }
            Ok(rep)
        }
        (r, _) => r,
    }
}

/// The first volume (not the last one) whose size differs from the first volume's: every part of a set is the same
/// size but the last, so that one was cut or damaged. Its file name.
pub fn short_part(parts: &[PathBuf]) -> Option<String> {
    if parts.len() < 3 {
        return None;
    }
    let size = |p: &PathBuf| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let first = size(&parts[0]);
    parts[1..parts.len() - 1].iter().find(|p| size(p) != first).map(|p| file_name(p))
}

fn extract_fmt(fmt: Format, path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let path = path.to_path_buf();
    let pick = pick.clone();
    match fmt {
        Format::Zip => zipfmt::extract(&path, dest, &pick, opts),
        Format::SevenZ => sevenz::extract(&path, dest, &pick, opts),
        Format::Rar => rar::extract(&path, dest, &pick, opts),
        Format::Tar => tarfmt::extract(&path, dest, &pick, opts),
        Format::Single => single::extract(&path, dest, &pick, opts),
        Format::Iso => iso::extract(&path, dest, &pick, opts),
        Format::Cab => cab::extract(&path, dest, &pick, opts),
    }
}

/// Make a new archive at `out` from files and folders (each source lands at the top of the archive under its own
/// name). Refuses to overwrite `out`. Returns `out`.
pub fn create(sources: &[PathBuf], out: &Path, co: &CreateOpts, opts: &Opts) -> AResult<PathBuf> {
    if out.exists() {
        return Err(Error::Other(format!("{} already exists", out.display())));
    }
    if co.password.is_some() && matches!(co.format, CreateFormat::TarGz | CreateFormat::TarZst) {
        return Err(Error::Other("tar archives cannot have a password: use ZIP or 7z".into()));
    }
    let r = match co.format {
        CreateFormat::Zip => zipfmt::create(sources, out, co, opts),
        CreateFormat::SevenZ => sevenz::create(sources, out, co, opts),
        CreateFormat::TarGz | CreateFormat::TarZst => tarfmt::create(sources, out, co, opts),
    };
    if r.is_err() {
        // a cancelled or failed run leaves no half archive behind
        let _ = std::fs::remove_file(out);
    }
    r.map(|_| out.to_path_buf())
}

/* ── shared helpers for the format files ─────────────────────────────────────────────────────────────────── */

/// Which items an extract writes, and the inside folder to drop from their paths.
#[derive(Clone, Debug, Default)]
pub struct Pick {
    /// normalized inside paths (no trailing `/`); empty = everything
    pub only: Vec<String>,
    /// normalized inside folder to drop from the front of every written path ("" = none)
    pub strip: String,
}

impl Pick {
    pub fn new(select: Option<&[String]>, strip: &str) -> Pick {
        Pick { only: select.map(|s| s.iter().map(|p| norm(p)).filter(|p| !p.is_empty()).collect()).unwrap_or_default(), strip: norm(strip) }
    }
    pub fn all() -> Pick {
        Pick::default()
    }
    /// Is this inside path (file or folder) part of the extract?
    pub fn wants(&self, inside: &str) -> bool {
        let p = norm(inside);
        if !self.strip.is_empty() && !under(&p, &self.strip) {
            return false;
        }
        self.only.is_empty() || self.only.iter().any(|s| p == *s || under(&p, s))
    }
    /// The inside path with `strip` dropped (what is joined under the target folder); None for the strip folder itself.
    pub fn rel(&self, inside: &str) -> Option<String> {
        let p = norm(inside);
        if self.strip.is_empty() {
            return (!p.is_empty()).then_some(p);
        }
        p.strip_prefix(&self.strip).and_then(|r| r.strip_prefix('/')).filter(|r| !r.is_empty()).map(str::to_string)
    }
}

/// `a/b` is under `a` (a real folder boundary, not just a common prefix).
fn under(p: &str, dir: &str) -> bool {
    p.len() > dir.len() && p.starts_with(dir) && p.as_bytes()[dir.len()] == b'/'
}

/// Inside path in one form: `/` separators, no leading `/` or `./`, no empty or `.` parts, no trailing `/`.
pub fn norm(p: &str) -> String {
    p.replace('\\', "/").split('/').filter(|s| !s.is_empty() && *s != ".").collect::<Vec<_>>().join("/")
}

/// The file to write for an inside path, always below `dest`: `..` parts and drive letters are dropped, names Windows
/// refuses are changed (`renamed` gets the change). None when nothing is left of the path.
pub fn safe_join(dest: &Path, rel: &str, renamed: &mut Vec<(String, String)>) -> Option<PathBuf> {
    let mut out = dest.to_path_buf();
    let mut any = false;
    let mut changed = false;
    for part in rel.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." || part == ".." {
            changed |= part == "..";
            continue;
        }
        // "C:" at the start of an absolute path inside a broken archive
        let part = if part.len() == 2 && part.ends_with(':') { changed = true; continue } else { part };
        let fixed = names::windows_safe(part);
        changed |= fixed != part;
        out.push(&fixed);
        any = true;
    }
    if !any {
        return None;
    }
    if changed {
        renamed.push((rel.to_string(), out.strip_prefix(dest).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()));
    }
    Some(out)
}

/// Copy `from` to `to` in chunks, checking the cancel flag and adding to `done` (reports progress now and then).
pub fn copy_with_progress(from: &mut dyn std::io::Read, to: &mut dyn std::io::Write, opts: &Opts, prog: &mut Progress) -> AResult<u64> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut n_all = 0u64;
    let mut last = std::time::Instant::now();
    loop {
        opts.check()?;
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Io(e.to_string())),
        };
        to.write_all(&buf[..n])?;
        n_all += n as u64;
        prog.done += n as u64;
        if last.elapsed().as_millis() >= 50 {
            opts.report(prog);
            last = std::time::Instant::now();
        }
    }
    Ok(n_all)
}

/// Set a written file's modified time (FILETIME ticks; 0 = leave it).
pub fn set_modified(path: &Path, filetime: u64) {
    if filetime == 0 {
        return;
    }
    // FILETIME -> unix time
    let unix_100ns = filetime.saturating_sub(116_444_736_000_000_000);
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(unix_100ns.saturating_mul(100));
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = f.set_modified(t);
    }
}

/// Unix seconds -> FILETIME ticks.
pub fn filetime_from_unix(secs: i64) -> u64 {
    if secs <= -11_644_473_600 { 0 } else { ((secs + 11_644_473_600) as u64).saturating_mul(10_000_000) }
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Safe sibling temp path for atomic extraction (caps stem at 120 chars so 240–255 char filenames never exceed
/// Windows' 255-char component limit, and includes PID + counter so concurrent extractions never collide).
pub(crate) fn temp_path(target: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let short: String = file_name(target).chars().take(120).collect();
    target.with_file_name(format!("~{short}.{:x}{n:x}.fmpart", std::process::id()))
}

/// Walk the sources for `create`: (path on disk, inside path with `/`, is_dir), folders before their contents.
/// Reparse points (directory symlinks and NTFS junctions) are skipped so archiving never fails with Access Denied
/// or loops infinitely on cyclic junctions.
pub fn walk_sources(sources: &[PathBuf]) -> AResult<Vec<(PathBuf, String, bool)>> {
    use std::os::windows::fs::MetadataExt;
    let mut out = vec![];
    fn walk(disk: &Path, inside: String, out: &mut Vec<(PathBuf, String, bool)>) -> AResult<()> {
        let md = std::fs::symlink_metadata(disk)?;
        let attrs = md.file_attributes();
        if attrs & crate::util::ATTR_REPARSE != 0 {
            return Ok(());
        }
        if attrs & crate::util::ATTR_DIRECTORY != 0 {
            out.push((disk.to_path_buf(), inside.clone(), true));
            let mut kids: Vec<_> = std::fs::read_dir(disk)?.filter_map(|e| e.ok()).collect();
            kids.sort_by_key(|e| e.file_name());
            for k in kids {
                walk(&k.path(), format!("{inside}/{}", k.file_name().to_string_lossy()), out)?;
            }
        } else {
            out.push((disk.to_path_buf(), inside, false));
        }
        Ok(())
    }
    for s in sources {
        walk(s, file_name(s), &mut out)?;
    }
    Ok(out)
}
