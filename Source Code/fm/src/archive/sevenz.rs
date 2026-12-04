//! 7z read and write with sevenz-rust2.
//! - Read: LZMA, LZMA2 (multi-threaded when the stream allows), PPMd, BZip2, Deflate, Zstd, COPY, filters BCJ x86 /
//!   BCJ2 / ARM / ARM64 / ARM-Thumb / PPC / IA64 / SPARC / RISC-V / Delta, AES-256 data and encrypted headers,
//!   solid blocks, empty files and folders, .7z.001 volumes. Only the blocks that hold picked items are decoded,
//!   and each block stops after its last picked item.
//! - Write: LZMA2 at the level (MT, 0 = store), solid blocks of up to 128 MiB, AES-256 (7-Zip's key strength,
//!   2^19 rounds) with a fresh IV per block, encrypted names on request, modified/created times.
use super::*;
use sevenz_rust2::encoder_options::{AesEncoderOptions, EncoderOptions, Lzma2Options};
use sevenz_rust2::{Archive, ArchiveEntry, ArchiveWriter, BlockDecoder, EncoderConfiguration, EncoderMethod, Password, SourceReader};
use std::cell::RefCell;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::time::Instant;

/* ── shared file helpers (also used by rar.rs) ─────────────────────────────────────────────────────────────── */

/// A temp name next to `out` for writing an item before it is known to be good (renamed to `out` at the end).
pub(super) fn temp_path(out: &Path) -> PathBuf {
    use std::sync::atomic::AtomicU64;
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let name = out.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    // keep the temp name short enough for any long item name
    let short: String = name.chars().take(120).collect();
    out.with_file_name(format!("~{short}.{:x}{n:x}.part", std::process::id()))
}

/// Set a folder's modified time (FILETIME ticks; 0 = leave it). `set_modified` cannot open folders.
pub(super) fn set_dir_modified(dir: &Path, filetime: u64) {
    use std::os::windows::fs::OpenOptionsExt;
    if filetime == 0 {
        return;
    }
    let unix_100ns = filetime.saturating_sub(116_444_736_000_000_000);
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(unix_100ns.saturating_mul(100));
    // FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS (needed to open a folder)
    if let Ok(f) = std::fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(dir) {
        let _ = f.set_times(std::fs::FileTimes::new().set_modified(t));
    }
}

/// A part of a multi-part set, not the last one, that is shorter than the longest of those parts (a set's parts
/// are all one size but the last): cut short or damaged. Gives its index and the size it should have.
pub(super) fn short_part(parts: &[PathBuf]) -> Option<(usize, u64)> {
    if parts.len() < 3 {
        return None;
    }
    let sizes: Vec<u64> = parts.iter().map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).collect();
    let body = &sizes[..sizes.len() - 1];
    let full = *body.iter().max()?;
    body.iter().position(|s| *s < full).map(|i| (i, full))
}

/// An I/O error in English words (Windows' own message text follows the system language).
pub(super) fn io_text(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    let Some(code) = e.raw_os_error() else { return e.to_string() };
    let what = match e.kind() {
        K::NotFound => "not found",
        K::PermissionDenied => "access denied",
        K::AlreadyExists => "already exists",
        K::StorageFull => "the disk is full",
        K::ReadOnlyFilesystem => "the disk is read-only",
        K::InvalidFilename => "the name is not valid on this disk",
        K::FileTooLarge => "the file is too large for this disk",
        K::ResourceBusy => "the file is in use by another program",
        K::UnexpectedEof => "the file ended early",
        _ => match code {
            32 | 33 => "the file is in use by another program",
            23 => "a read error on the disk (CRC)",
            _ => "a Windows error",
        },
    };
    format!("{what} (Windows error {code})")
}

/* ── volumes ───────────────────────────────────────────────────────────────────────────────────────────────── */

/// The name of the volume after the last one found (for a missing-volume message).
fn next_volume_name(vols: &[PathBuf]) -> Option<String> {
    let last = file_name(vols.last()?);
    let (stem, num) = last.rsplit_once('.')?;
    let n: u32 = num.parse().ok()?;
    Some(format!("{stem}.{:0w$}", n + 1, w = num.len()))
}

/// Several volume files read as one stream. Names and order come from `volumes`; this local chain adds one thing
/// `volumes::Chain` does not: a middle part that is shorter than the others is read as if padded with zeros to the
/// full size, so the parts after it keep their places (the header at the end is still found, and only the items in
/// the cut part fail their CRC).
struct Chain {
    parts: Vec<(File, u64, u64)>,
    pos: u64,
    len: u64,
}

impl Chain {
    fn open(paths: &[PathBuf], pad_to: Option<u64>) -> std::io::Result<Chain> {
        let mut parts = vec![];
        let mut start = 0;
        for (i, p) in paths.iter().enumerate() {
            let f = File::open(p)?;
            let real = f.metadata()?.len();
            let n = match pad_to {
                Some(full) if i + 1 < paths.len() => real.max(full),
                _ => real,
            };
            parts.push((f, start, n));
            start += n;
        }
        Ok(Chain { parts, pos: 0, len: start })
    }
}

impl Read for Chain {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let i = self.parts.partition_point(|(_, s, n)| s + n <= self.pos);
        let (f, s, n) = &mut self.parts[i];
        let off = self.pos - *s;
        let want = buf.len().min((*n - off) as usize);
        f.seek(SeekFrom::Start(off))?;
        let mut got = f.read(&mut buf[..want])?;
        if got == 0 {
            // the zero padding of a cut part
            buf[..want].fill(0);
            got = want;
        }
        self.pos += got as u64;
        Ok(got)
    }
}

impl Seek for Chain {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if p < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = p as u64;
        Ok(self.pos)
    }
}

/* ── read ──────────────────────────────────────────────────────────────────────────────────────────────────── */

struct Opened {
    /// a middle volume shorter than the others (its items fail; named in their reasons)
    cut: Option<String>,
    archive: Archive,
    src: Chain,
    names_encrypted: bool,
    volumes: Vec<PathBuf>,
    pw: Password,
}

fn map_err(e: sevenz_rust2::Error) -> Error {
    use sevenz_rust2::Error as E;
    match e {
        E::PasswordRequired => Error::NeedPassword,
        E::MaybeBadPassword(_) => Error::WrongPassword,
        E::Io(e, _) | E::FileOpen(e, _) => Error::Io(io_text(&e)),
        E::BadSignature(_) => Error::Unsupported("not a 7z archive".into()),
        E::UnsupportedVersion { major, minor } => Error::Unsupported(format!("7z format version {major}.{minor}")),
        E::UnsupportedCompressionMethod(m) => Error::Other(format!("unsupported compression method {m}")),
        E::ChecksumVerificationFailed | E::NextHeaderCrcMismatch => Error::Other("the archive header is damaged".into()),
        E::MaxMemLimited { .. } => Error::Other("needs more memory than this PC has".into()),
        E::ExternalUnsupported => Error::Other("uses external streams, which are not supported".into()),
        E::Other(s) | E::Unsupported(s) => Error::Other(s.into_owned()),
        E::FileNotFound => Error::Other("an item is missing from the archive".into()),
        _ => Error::Other("the archive header is damaged".into()),
    }
}

fn open(path: &Path, opts: &Opts) -> AResult<Opened> {
    // any part of a .7z.001 set may be given
    let first = volumes::first_volume(path).unwrap_or_else(|| path.to_path_buf());
    if !first.exists() {
        return Err(Error::MissingVolume(file_name(&first)));
    }
    // `x.7z.010` with no `x.7z.001` beside it: volumes does not call that a set, but the name says it is one
    let name = file_name(&first);
    if let Some((stem, num)) = name.rsplit_once('.')
        && stem.to_ascii_lowercase().ends_with(".7z")
        && num.len() >= 3
        && num.bytes().all(|b| b.is_ascii_digit())
        && num.parse::<u32>() != Ok(1)
    {
        let one = format!("{stem}.{:0w$}", 1, w = num.len());
        if !first.with_file_name(&one).exists() {
            return Err(Error::MissingVolume(one));
        }
    }
    if let Some(g) = volumes::gap(&first) {
        return Err(Error::MissingVolume(g));
    }
    let volumes = volumes::all_volumes(&first);
    let short = short_part(&volumes);
    let cut = short.map(|(i, _)| file_name(&volumes[i]));
    let mut src = Chain::open(&volumes, short.map(|s| s.1))?;
    // the start header says how long the whole archive is: shorter means a missing volume (or a cut file)
    let mut sh = [0u8; 32];
    if src.read_exact(&mut sh).is_ok() && sh.starts_with(b"7z\xBC\xAF\x27\x1C") {
        let off = u64::from_le_bytes(sh[12..20].try_into().unwrap());
        let size = u64::from_le_bytes(sh[20..28].try_into().unwrap());
        let need = 32u64.saturating_add(off).saturating_add(size);
        if (off | size) != 0 && src.len < need {
            return Err(match next_volume_name(&volumes).filter(|_| volumes.len() > 1 || file_name(&first).ends_with(".001")) {
                Some(n) => Error::MissingVolume(n),
                None => Error::Other(format!("{} is cut short: {} of {} bytes", file_name(&first), src.len, need)),
            });
        }
    }
    let damaged = |e: Error| match (&cut, e) {
        (Some(c), Error::Other(r) | Error::Unsupported(r)) => Error::Other(format!("part {c} is damaged: {r}")),
        (_, e) => e,
    };
    let pw_text = opts.password.as_deref().filter(|p| !p.is_empty());
    match Archive::read(&mut src, &Password::empty()) {
        Ok(archive) => Ok(Opened { cut, archive, src, names_encrypted: false, volumes, pw: pw_text.map(Password::from).unwrap_or_else(Password::empty) }),
        Err(sevenz_rust2::Error::PasswordRequired) => {
            let Some(pw) = pw_text else { return Err(Error::NeedPassword) };
            let pw = Password::from(pw);
            match Archive::read(&mut src, &pw) {
                Ok(archive) => Ok(Opened { cut, archive, src, names_encrypted: true, volumes, pw }),
                Err(sevenz_rust2::Error::Io(e, _)) if e.kind() != std::io::ErrorKind::InvalidData && e.kind() != std::io::ErrorKind::UnexpectedEof && e.kind() != std::io::ErrorKind::Other => Err(Error::Io(io_text(&e))),
                // the header did not decode with this password
                Err(_) => Err(Error::WrongPassword),
            }
        }
        Err(e) => Err(damaged(map_err(e))),
    }
}

/// Is the block AES-encrypted?
fn block_encrypted(a: &Archive, b: usize) -> bool {
    a.blocks[b].coders.iter().any(|c| c.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
}

/// Packed bytes of a block (all its pack streams).
fn block_packed(a: &Archive, b: usize) -> u64 {
    let first = a.stream_map.block_first_pack_stream_index()[b];
    let next = a.stream_map.block_first_pack_stream_index().get(b + 1).copied().unwrap_or(a.pack_sizes().len());
    a.pack_sizes()[first..next].iter().sum()
}

fn entry_of(a: &Archive, i: usize, names_encrypted: bool, files_in_block: &[usize]) -> Entry {
    let f = &a.files[i];
    let block = a.stream_map.file_block_index[i];
    Entry {
        path: norm(&f.name),
        is_dir: f.is_directory,
        size: f.size,
        // a block of one file: its packed size; a solid block shares its bytes
        packed: block.filter(|&b| files_in_block[b] == 1).map(|b| block_packed(a, b)).unwrap_or(0),
        modified: if f.has_last_modified_date { u64::from(f.last_modified_date) } else { 0 },
        encrypted: names_encrypted || block.is_some_and(|b| block_encrypted(a, b)),
    }
}

fn files_per_block(a: &Archive) -> Vec<usize> {
    let mut n = vec![0usize; a.blocks.len()];
    for (i, b) in a.stream_map.file_block_index.iter().enumerate() {
        if let Some(b) = b
            && a.files[i].has_stream
        {
            n[*b] += 1;
        }
    }
    n
}

/// Everything inside the archive. Encrypted names need the password (NeedPassword without one).
pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let o = open(path, opts)?;
    let a = &o.archive;
    let per = files_per_block(a);
    let entries = (0..a.files.len()).filter(|&i| !a.files[i].is_anti_item).map(|i| entry_of(a, i, o.names_encrypted, &per)).filter(|e| !e.path.is_empty()).collect();
    Ok(Listing { format: None, entries, names_encrypted: o.names_encrypted, volumes: o.volumes, solid: a.is_solid })
}

/// The archive with every item that has no data (folders, empty files) moved in front of the ones that have data.
/// sevenz-rust2 walks a block's items as one run of the file list, so an empty item between two items of one block
/// (allowed by the format, made by some writers) would hide the block's last item. Returns the new archive and,
/// for each new index, the old one.
fn normalized(a: &Archive) -> (Archive, Vec<usize>) {
    let mut order: Vec<usize> = (0..a.files.len()).filter(|&i| !a.files[i].has_stream).collect();
    order.extend((0..a.files.len()).filter(|&i| a.files[i].has_stream));
    let mut b = a.clone();
    b.files = order.iter().map(|&i| a.files[i].clone()).collect();
    b.stream_map.file_block_index = order.iter().map(|&i| if a.files[i].has_stream { a.stream_map.file_block_index[i] } else { None }).collect();
    let mut first = vec![usize::MAX; a.blocks.len()];
    for (ni, bi) in b.stream_map.file_block_index.iter().enumerate() {
        if let Some(bi) = bi
            && first[*bi] == usize::MAX
        {
            first[*bi] = ni;
        }
    }
    // blocks with no files keep a harmless index
    b.stream_map.block_first_file_index = first.into_iter().map(|f| if f == usize::MAX { 0 } else { f }).collect();
    (b, order)
}

/// Why writing one item stopped.
enum Fail {
    /// reading the archive data (damage, wrong password)
    Read(String),
    /// writing the file on disk
    Write(String),
    Cancelled,
}

/// Copy one item to `w`, counting progress and checking cancel.
fn copy_item(r: &mut dyn Read, w: &mut dyn Write, opts: &Opts, prog: &mut Progress, last: &mut Instant) -> Result<(), Fail> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut first = true;
    loop {
        if opts.cancelled() {
            return Err(Fail::Cancelled);
        }
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Fail::Read(io_text(&e))),
        };
        w.write_all(&buf[..n]).map_err(|e| Fail::Write(io_text(&e)))?;
        prog.done += n as u64;
        // the first chunk of an item at once (the item name changed), then at most every 50 ms
        if first || last.elapsed().as_millis() >= 50 {
            first = false;
            opts.report(prog);
            *last = Instant::now();
        }
    }
}

/// Read an item to its end without keeping it (an unpicked item in front of a picked one in a solid block).
fn drain(r: &mut dyn Read, opts: &Opts) -> Result<(), Fail> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if opts.cancelled() {
            return Err(Fail::Cancelled);
        }
        match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Fail::Read(io_text(&e))),
        }
    }
}

/// Extract the picked items. Blocks without a picked item are not read at all; a block is decoded only up to its
/// last picked item. A damaged block fails its items and the others are still written.
pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let o = open(path, opts)?;
    let names_encrypted = o.names_encrypted;
    let (archive, _order) = normalized(&o.archive);
    let mut src = o.src;
    let pw = o.pw;
    let cut = o.cut;
    let why = |r: String| match &cut {
        Some(c) => format!("{r} (part {c} is shorter than the other parts: cut short or damaged)"),
        None => r,
    };
    let files = &archive.files;
    let mut report = Report::default();

    // what to write: (inside path, path on disk) per file index
    let mut target: Vec<Option<(String, PathBuf)>> = vec![None; files.len()];
    for (i, f) in files.iter().enumerate() {
        if f.is_anti_item {
            continue;
        }
        let p = norm(&f.name);
        if p.is_empty() || !pick.wants(&p) {
            continue;
        }
        let Some(rel) = pick.rel(&p) else { continue };
        if let Some(out) = safe_join(dest, &rel, &mut report.renamed) {
            target[i] = Some((p, out));
        }
    }
    let mut prog = Progress { total: files.iter().zip(&target).filter(|(f, t)| t.is_some() && !f.is_directory).map(|(f, _)| f.size).sum(), ..Default::default() };
    let mut last = Instant::now();
    let mut dirs: Vec<(PathBuf, u64)> = vec![];
    let mtime = |f: &ArchiveEntry| if f.has_last_modified_date { u64::from(f.last_modified_date) } else { 0 };

    // folders and empty files: no data to decode
    for (i, f) in files.iter().enumerate() {
        let Some((inside, out)) = &target[i] else { continue };
        if f.is_directory {
            match std::fs::create_dir_all(out) {
                Ok(()) => {
                    report.written += 1;
                    dirs.push((out.clone(), mtime(f)));
                }
                Err(e) => report.failed.push((inside.clone(), io_text(&e))),
            }
        } else if !f.has_stream {
            let r = out.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| File::create(out).map(|_| ()));
            match r {
                Ok(()) => {
                    set_modified(out, mtime(f));
                    report.written += 1;
                }
                Err(e) => report.failed.push((inside.clone(), io_text(&e))),
            }
        }
    }

    // picked items per block
    let mut wanted = vec![0usize; archive.blocks.len()];
    for (i, f) in files.iter().enumerate() {
        if let (Some(_), Some(b)) = (&target[i], archive.stream_map.file_block_index[i])
            && f.has_stream
            && !f.is_directory
        {
            wanted[b] += 1;
        }
    }
    let threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1);
    let mut any_encrypted_ok = false;

    for b in 0..archive.blocks.len() {
        if wanted[b] == 0 {
            continue;
        }
        opts.check()?;
        let encrypted = block_encrypted(&archive, b);
        let mut left = wanted[b];
        let mut idx = archive.stream_map.block_first_file_index[b];
        let mut stop: Option<Error> = None;
        let mut seen: Vec<usize> = vec![];
        let dec = BlockDecoder::new(threads, b, &archive, &pw, &mut src);
        let r = dec.for_each_entries(&mut |f: &ArchiveEntry, rd: &mut dyn Read| {
            let i = idx;
            idx += 1;
            let Some((inside, out)) = &target[i] else {
                return match drain(rd, opts) {
                    Ok(()) => Ok(true),
                    Err(Fail::Cancelled) => {
                        stop = Some(Error::Cancelled);
                        Err(sevenz_rust2::Error::Other("stop".into()))
                    }
                    // a damaged item nobody picked: the picked ones after it report their own state
                    Err(_) => Ok(true),
                };
            };
            seen.push(i);
            prog.current = inside.clone();
            let tmp = temp_path(out);
            let res = (|| -> Result<(), Fail> {
                if let Some(parent) = out.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| Fail::Write(io_text(&e)))?;
                }
                let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp).map_err(|e| Fail::Write(io_text(&e)))?);
                copy_item(rd, &mut w, opts, &mut prog, &mut last)?;
                w.flush().map_err(|e| Fail::Write(io_text(&e)))
            })();
            let res = res.and_then(|_| std::fs::rename(&tmp, out).map_err(|e| Fail::Write(io_text(&e))));
            match res {
                Ok(()) => {
                    set_modified(out, mtime(f));
                    report.written += 1;
                    any_encrypted_ok |= encrypted;
                }
                Err(fail) => {
                    let _ = std::fs::remove_file(&tmp);
                    match fail {
                        Fail::Cancelled => {
                            stop = Some(Error::Cancelled);
                            return Err(sevenz_rust2::Error::Other("stop".into()));
                        }
                        // AES has no password check: bad data in the first encrypted item means a wrong password
                        Fail::Read(_) if encrypted && !any_encrypted_ok => {
                            stop = Some(Error::WrongPassword);
                            return Err(sevenz_rust2::Error::Other("stop".into()));
                        }
                        Fail::Read(r) => report.failed.push((inside.clone(), why(r))),
                        Fail::Write(why) => {
                            report.failed.push((inside.clone(), why));
                            // keep the block in step for the next item
                            if let Err(Fail::Cancelled) = drain(rd, opts) {
                                stop = Some(Error::Cancelled);
                                return Err(sevenz_rust2::Error::Other("stop".into()));
                            }
                        }
                    }
                }
            }
            left -= 1;
            Ok(left > 0)
        });
        if let Some(e) = stop {
            return Err(e);
        }
        if let Err(e) = r {
            let e = map_err(e);
            if matches!(e, Error::NeedPassword | Error::WrongPassword) && !any_encrypted_ok {
                return Err(e);
            }
            // the block could not be decoded: its picked items not reached yet fail with the reason
            for (i, f) in files.iter().enumerate() {
                if archive.stream_map.file_block_index[i] == Some(b) && f.has_stream && !seen.contains(&i)
                    && let Some((inside, _)) = &target[i]
                {
                    report.failed.push((inside.clone(), why(e.to_string())));
                }
            }
        }
    }
    opts.report(&prog);
    for (d, t) in dirs.iter().rev() {
        set_dir_modified(d, *t);
    }
    let _ = names_encrypted;
    if report.written == 0
        && let Some((_, why)) = report.failed.first()
    {
        return Err(Error::Other(format!("nothing could be extracted: {why}")));
    }
    Ok(report)
}

/* ── write ─────────────────────────────────────────────────────────────────────────────────────────────────── */

/// Largest amount of data packed into one solid block: picking one item then decodes at most this much.
const SOLID_BLOCK: u64 = 128 << 20;

/// Progress and cancel shared by the readers of one create run.
struct Shared<'a> {
    opts: &'a Opts,
    prog: RefCell<Progress>,
    last: RefCell<Instant>,
}

/// A source file opened on its first read (a solid block holds many files: they are not all opened at once).
struct LazyFile<'a> {
    path: PathBuf,
    name: String,
    f: Option<File>,
    sh: &'a Shared<'a>,
}

impl Read for LazyFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.sh.opts.cancelled() {
            return Err(std::io::Error::other("cancelled"));
        }
        if self.f.is_none() {
            self.f = Some(File::open(&self.path).map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", self.path.display())))?);
            self.sh.prog.borrow_mut().current = self.name.clone();
        }
        let n = self.f.as_mut().unwrap().read(buf)?;
        if n == 0 {
            // done with it: close the handle now
            self.f = None;
        }
        let mut p = self.sh.prog.borrow_mut();
        p.done += n as u64;
        let mut last = self.sh.last.borrow_mut();
        if last.elapsed().as_millis() >= 50 {
            self.sh.opts.report(&p);
            *last = Instant::now();
        }
        Ok(n)
    }
}

/// The coder chain for one block: [AES (fresh IV), LZMA2 or COPY].
fn methods(co: &CreateOpts) -> Vec<EncoderConfiguration> {
    let mut m = vec![];
    if let Some(pw) = co.password.as_deref().filter(|p| !p.is_empty()) {
        let mut aes = AesEncoderOptions::new(Password::from(pw));
        // 7-Zip's own key strength (the crate's default is 2^8 rounds)
        aes.num_cycles_power = 19;
        m.push(aes.into());
    }
    if co.level == 0 {
        m.push(EncoderMethod::COPY.into());
    } else {
        let level = co.level.min(9) as u32;
        let cores = std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(1);
        let (threads, dict) = lzma2_plan(level, cores);
        let opt = if threads > 1 { Lzma2Options::from_level_mt(level, threads, dict.max(1 << 20)) } else { Lzma2Options::from_level(level) };
        m.push(opt.into());
    }
    m
}

/// Memory cap of one 7z compress run (all encoder threads together).
const COMPRESS_MEM: u64 = 1 << 30;

/// LZMA2 threads and dictionary for a level (1-9): each encoder thread needs about 11x its dictionary, and all of
/// them together stay under `COMPRESS_MEM`; each thread works on chunks of one dictionary size.
fn lzma2_plan(level: u32, cores: u64) -> (u32, u64) {
    let dict = EncoderOptions::Lzma2(Lzma2Options::from_level(level)).get_lzma_dict_size() as u64;
    let threads = cores.min(COMPRESS_MEM / (dict * 11).max(1)).max(1) as u32;
    (threads, dict)
}

/// Make a 7z archive: folders and empty files first (as 7-Zip does), then the files in solid blocks.
pub fn create(sources: &[PathBuf], out: &Path, co: &CreateOpts, opts: &Opts) -> AResult<()> {
    let items = walk_sources(sources)?;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(out)?;
    let mut w = ArchiveWriter::new(BufWriter::with_capacity(1 << 20, file)).map_err(map_err)?;
    let encrypted = co.password.as_deref().is_some_and(|p| !p.is_empty());
    w.set_encrypt_header(encrypted && co.encrypt_names);

    let mut data: Vec<(PathBuf, String, u64)> = vec![];
    for (disk, inside, is_dir) in &items {
        opts.check()?;
        let len = if *is_dir { 0 } else { std::fs::metadata(disk)?.len() };
        if *is_dir || len == 0 {
            let mut e = ArchiveEntry::from_path(disk, inside.clone());
            // sevenz-rust2 0.20 writes the anti-item flag inverted (every normal empty item would be marked as a
            // deletion and 7-Zip would skip it); flagged here, the writer writes no anti flags at all
            e.is_anti_item = true;
            w.push_archive_entry::<File>(e, None).map_err(map_err)?;
        } else {
            data.push((disk.clone(), inside.clone(), len));
        }
    }
    let sh = Shared { opts, prog: RefCell::new(Progress { total: data.iter().map(|d| d.2).sum(), ..Default::default() }), last: RefCell::new(Instant::now()) };
    let mut i = 0;
    while i < data.len() {
        opts.check()?;
        let mut j = i;
        let mut size = 0;
        while j < data.len() && (j == i || size + data[j].2 <= SOLID_BLOCK) {
            size += data[j].2;
            j += 1;
        }
        let entries: Vec<ArchiveEntry> = data[i..j].iter().map(|(d, n, _)| ArchiveEntry::from_path(d, n.clone())).collect();
        let readers: Vec<SourceReader<LazyFile>> = data[i..j].iter().map(|(d, n, _)| SourceReader::new(LazyFile { path: d.clone(), name: n.clone(), f: None, sh: &sh })).collect();
        w.set_content_methods(methods(co));
        if let Err(e) = w.push_archive_entries(entries, readers) {
            return Err(if opts.cancelled() { Error::Cancelled } else { map_err(e) });
        }
        i = j;
    }
    // the header gets its own IV too
    w.set_content_methods(methods(co));
    let mut f = w.finish().map_err(|e| Error::Io(io_text(&e)))?;
    f.flush()?;
    opts.report(&sh.prog.borrow());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fx(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/archives/7z").join(name)
    }
    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fm-7z-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn pw(p: &str) -> Opts {
        Opts::with_password(Some(p))
    }
    fn files(d: &Path) -> Vec<String> {
        let mut out = vec![];
        fn walk(base: &Path, d: &Path, out: &mut Vec<String>) {
            for e in fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                if p.is_dir() {
                    out.push(format!("{rel}/"));
                    walk(base, &p, out);
                } else {
                    out.push(rel);
                }
            }
        }
        walk(d, d, &mut out);
        out.sort();
        out
    }
    fn mtime(p: &Path) -> u64 {
        let t = fs::metadata(p).unwrap().modified().unwrap();
        filetime_from_unix(t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64)
    }
    fn t0() -> u64 {
        filetime_from_unix(1_614_834_368)
    }
    /// the text the Python fixture writer used
    fn text(tag: &str, n: usize) -> Vec<u8> {
        (0..n).map(|i| format!("{tag} line {i} with some words\n")).collect::<String>().into_bytes()
    }
    fn code() -> Vec<u8> {
        let mut v = vec![];
        for i in 0..800u32 {
            v.extend_from_slice(&[0x55, 0x48, 0x89, 0xe5, 0xe8]);
            v.extend_from_slice(&(i * 37).to_le_bytes());
            v.extend_from_slice(&[0x90, 0xc3]);
        }
        v
    }
    fn noise(n: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }
    fn sel(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    /// a source tree: text, a Persian-named folder, binary noise in a deep folder, an empty folder and an empty file
    fn tree(root: &Path) -> PathBuf {
        let src = root.join("src");
        fs::create_dir_all(src.join("پوشه")).unwrap();
        fs::create_dir_all(src.join("sub/deep")).unwrap();
        fs::create_dir_all(src.join("empty")).unwrap();
        fs::write(src.join("a.txt"), text("a", 2000)).unwrap();
        fs::write(src.join("پوشه/گزارش مالی.txt"), "سلام دنیا ".repeat(300)).unwrap();
        fs::write(src.join("sub/deep/c.bin"), noise(100_000, 9)).unwrap();
        fs::write(src.join("zero.txt"), b"").unwrap();
        for f in ["a.txt", "پوشه/گزارش مالی.txt", "sub/deep/c.bin", "zero.txt"] {
            set_modified(&src.join(f), t0());
        }
        src
    }
    fn check_tree(out: &Path) {
        assert_eq!(files(out), vec!["src/", "src/a.txt", "src/empty/", "src/sub/", "src/sub/deep/", "src/sub/deep/c.bin", "src/zero.txt", "src/پوشه/", "src/پوشه/گزارش مالی.txt"]);
        assert_eq!(fs::read(out.join("src/a.txt")).unwrap(), text("a", 2000));
        assert_eq!(fs::read_to_string(out.join("src/پوشه/گزارش مالی.txt")).unwrap(), "سلام دنیا ".repeat(300));
        assert_eq!(fs::read(out.join("src/sub/deep/c.bin")).unwrap(), noise(100_000, 9));
        assert_eq!(fs::metadata(out.join("src/zero.txt")).unwrap().len(), 0);
        assert_eq!(mtime(&out.join("src/a.txt")), t0());
        assert_eq!(mtime(&out.join("src/zero.txt")), t0());
    }
    fn co(level: u8, password: Option<&str>, names: bool) -> CreateOpts {
        CreateOpts { format: CreateFormat::SevenZ, level, password: password.map(str::to_string), encrypt_names: names }
    }

    /* ── archives from another writer (Python liblzma / bz2 / zlib, see the fixture notes) ── */

    #[test]
    fn other_writer_lzma_solid_list_and_extract() {
        let l = list(&fx("py_lzma_solid.7z"), &Opts::default()).unwrap();
        assert!(l.solid && !l.names_encrypted);
        let mut e: Vec<_> = l.entries.iter().map(|e| (e.path.as_str(), e.is_dir, e.size)).collect();
        e.sort();
        let fa = "سلام دنیا ".repeat(100);
        assert_eq!(e, vec![("a.txt", false, text("a", 200).len() as u64), ("dir", true, 0), ("dir/b.txt", false, text("b", 300).len() as u64), ("empty", true, 0), ("zero.txt", false, 0), ("پوشه", true, 0), ("پوشه/گزارش مالی.txt", false, fa.len() as u64)]);
        assert!(l.entries.iter().all(|e| e.modified == t0() && !e.encrypted));
        let d = tmp("pysolid");
        let r = extract(&fx("py_lzma_solid.7z"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!((r.written, r.failed.len()), (7, 0));
        assert_eq!(fs::read(d.join("dir/b.txt")).unwrap(), text("b", 300));
        assert_eq!(fs::read_to_string(d.join("پوشه/گزارش مالی.txt")).unwrap(), fa);
        assert_eq!(mtime(&d.join("a.txt")), t0());
        assert_eq!(mtime(&d.join("empty")), t0());
        // one item of the solid block
        let d2 = tmp("pysolid1");
        let r = extract(&fx("py_lzma_solid.7z"), &d2, &Pick::new(Some(&sel(&["dir/b.txt"])), "dir"), &Opts::default()).unwrap();
        assert_eq!(r.written, 1);
        assert_eq!(files(&d2), vec!["b.txt"]);
        fs::remove_dir_all(&d).unwrap();
        fs::remove_dir_all(&d2).unwrap();
    }

    #[test]
    fn other_writer_every_coder_and_filter() {
        let x = |c: &str| text(c, 150);
        let cases: Vec<(&str, Vec<(&str, Vec<u8>)>)> = vec![
            ("py_copy.7z", vec![("x.txt", x("copy")), ("y.bin", code()[..3000].to_vec())]),
            ("py_bzip2.7z", vec![("x.txt", x("bzip2")), ("y.bin", code()[..3000].to_vec())]),
            ("py_deflate.7z", vec![("x.txt", x("deflate")), ("y.bin", code()[..3000].to_vec())]),
            ("py_delta_lzma.7z", vec![("x.txt", x("delta_lzma")), ("y.bin", code()[..3000].to_vec())]),
            ("py_sparc_lzma.7z", vec![("x.txt", x("sparc_lzma")), ("y.bin", code()[..3000].to_vec())]),
            ("py_ppc_lzma.7z", vec![("x.txt", x("ppc_lzma")), ("y.bin", code()[..3000].to_vec())]),
            ("py_armt_lzma2.7z", vec![("x.txt", x("armt_lzma2")), ("y.bin", code()[..3000].to_vec())]),
            ("py_bcj_lzma.7z", vec![("prog.bin", code())]),
            ("py_arm_lzma2.7z", vec![("arm.bin", [0u8, 0, 0, 0xeb].repeat(1000).into_iter().chain(code()[..2000].iter().copied()).collect())]),
            ("py_lzma2_nonsolid.7z", vec![("one.txt", text("one", 100)), ("two.txt", text("two", 120)), ("three.txt", text("three", 140))]),
        ];
        for (name, want) in cases {
            let d = tmp(&format!("codec-{name}"));
            let r = extract(&fx(name), &d, &Pick::all(), &Opts::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!((r.written, r.failed.len()), (want.len(), 0), "{name}: {r:?}");
            for (f, data) in want {
                assert_eq!(fs::read(d.join(f)).unwrap(), data, "{name}/{f}");
            }
            fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn empty_item_between_items_of_one_block() {
        let d = tmp("interleaved");
        let r = extract(&fx("py_interleaved.7z"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.written, 3);
        assert_eq!(files(&d), vec!["mid.txt", "p.txt", "q.txt"]);
        assert_eq!(fs::read(d.join("q.txt")).unwrap(), text("q", 60));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn damaged_block_fails_its_items_only() {
        let d = tmp("dmgblocks");
        let r = extract(&fx("py_damaged_blocks.7z"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.written, 2, "{r:?}");
        assert_eq!(r.failed.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), vec!["two.txt"]);
        assert_eq!(files(&d), vec!["one.txt", "three.txt"]);
        assert_eq!(fs::read(d.join("three.txt")).unwrap(), text("three", 140));
        // a block with no picked item is never read: picking only the good ones gives no failure at all
        let d2 = tmp("dmgblocks2");
        let r = extract(&fx("py_damaged_blocks.7z"), &d2, &Pick::new(Some(&sel(&["one.txt", "three.txt"])), ""), &Opts::default()).unwrap();
        assert_eq!((r.written, r.failed.len()), (2, 0));
        // a CRC error inside a solid block fails that item only
        let d3 = tmp("dmgcrc");
        let r = extract(&fx("py_damaged_crc.7z"), &d3, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.failed.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), vec!["second.txt"]);
        assert_eq!(files(&d3), vec!["first.txt", "third.txt"]);
        assert_eq!(fs::read(d3.join("third.txt")).unwrap(), text("third", 40));
        for x in [d, d2, d3] {
            fs::remove_dir_all(&x).unwrap();
        }
    }

    /* ── our own writer: round trips ── */

    #[test]
    fn create_levels_round_trip() {
        let root = tmp("levels");
        let src = tree(&root);
        for level in [0u8, 1, 5, 9] {
            let a = root.join(format!("l{level}.7z"));
            create(std::slice::from_ref(&src), &a, &co(level, None, false), &Opts::default()).unwrap();
            let l = list(&a, &Opts::default()).unwrap();
            assert_eq!(l.entries.len(), 9, "level {level}");
            assert!(l.solid, "level {level}");
            assert!(l.entries.iter().find(|e| e.path == "src/a.txt").unwrap().modified == t0());
            let out = root.join(format!("out{level}"));
            let r = extract(&a, &out, &Pick::all(), &Opts::default()).unwrap();
            assert_eq!((r.written, r.failed.len()), (9, 0));
            check_tree(&out);
        }
        // level 0 stores, level 9 packs the text
        let l0 = fs::metadata(root.join("l0.7z")).unwrap().len();
        let l9 = fs::metadata(root.join("l9.7z")).unwrap().len();
        assert!(l0 > 150_000 && l9 < l0 - 40_000, "{l0} {l9}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn create_aes_data_need_wrong_right() {
        let root = tmp("aes");
        let src = tree(&root);
        let a = root.join("aes.7z");
        create(std::slice::from_ref(&src), &a, &co(5, Some("secret"), false), &Opts::default()).unwrap();
        let l = list(&a, &Opts::default()).unwrap();
        assert!(!l.names_encrypted);
        assert!(l.entries.iter().find(|e| e.path == "src/a.txt").unwrap().encrypted);
        let out = root.join("out");
        assert_eq!(extract(&a, &out, &Pick::all(), &Opts::default()).unwrap_err(), Error::NeedPassword);
        assert_eq!(extract(&a, &out, &Pick::all(), &pw("wrong")).unwrap_err(), Error::WrongPassword);
        assert!(files(&out).iter().all(|f| f.ends_with('/') || f.ends_with("zero.txt")), "no half file: {:?}", files(&out));
        let r = extract(&a, &out, &Pick::all(), &pw("secret")).unwrap();
        assert_eq!(r.failed.len(), 0);
        check_tree(&out);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn create_encrypted_names_persian_password() {
        let root = tmp("hdr");
        let src = tree(&root);
        let a = root.join("hdr.7z");
        create(std::slice::from_ref(&src), &a, &co(3, Some("رمز ۱۲۳"), true), &Opts::default()).unwrap();
        assert_eq!(list(&a, &Opts::default()).unwrap_err(), Error::NeedPassword);
        assert_eq!(list(&a, &pw("رمز 123")).unwrap_err(), Error::WrongPassword);
        let out = root.join("out");
        assert_eq!(extract(&a, &out, &Pick::all(), &pw("bad")).unwrap_err(), Error::WrongPassword);
        assert!(!out.exists() || files(&out).is_empty());
        let l = list(&a, &pw("رمز ۱۲۳")).unwrap();
        assert!(l.names_encrypted && l.entries.iter().all(|e| e.encrypted));
        extract(&a, &out, &Pick::all(), &pw("رمز ۱۲۳")).unwrap();
        check_tree(&out);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn solid_pick_decodes_only_what_is_needed() {
        let root = tmp("solidpick");
        let src = tree(&root);
        let a = root.join("s.7z");
        create(std::slice::from_ref(&src), &a, &co(5, None, false), &Opts::default()).unwrap();
        let last = Arc::new(std::sync::Mutex::new(Progress::default()));
        let l2 = last.clone();
        let opts = Opts { progress: Some(Arc::new(move |p: &Progress| *l2.lock().unwrap() = p.clone())), ..Default::default() };
        let out = root.join("out");
        let r = extract(&a, &out, &Pick::new(Some(&sel(&["src/a.txt"])), "src"), &opts).unwrap();
        assert_eq!(r.written, 1);
        assert_eq!(files(&out), vec!["a.txt"]);
        let p = last.lock().unwrap().clone();
        assert_eq!((p.done, p.total), (text("a", 2000).len() as u64, text("a", 2000).len() as u64));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn coders_written_by_sevenz_rust2() {
        use sevenz_rust2::encoder_options::{Bzip2Options, DeflateOptions, PpmdOptions};
        let root = tmp("coders");
        let data = [text("ppmd", 3000), code(), noise(5000, 3)].concat();
        let chains: Vec<(&str, Vec<EncoderConfiguration>)> = vec![
            ("ppmd", vec![PpmdOptions::default().into()]),
            ("bzip2", vec![Bzip2Options::default().into()]),
            ("deflate", vec![DeflateOptions::default().into()]),
            ("lzma", vec![EncoderMethod::LZMA.into()]),
            ("bcj_lzma2", vec![EncoderMethod::LZMA2.into(), EncoderMethod::BCJ_X86_FILTER.into()]),
            ("arm64_lzma2", vec![EncoderMethod::LZMA2.into(), EncoderMethod::BCJ_ARM64_FILTER.into()]),
            ("arm_lzma2", vec![EncoderMethod::LZMA2.into(), EncoderMethod::BCJ_ARM_FILTER.into()]),
        ];
        for (name, m) in chains {
            let a = root.join(format!("{name}.7z"));
            let mut w = ArchiveWriter::create(&a).unwrap();
            w.set_content_methods(m);
            let e = ArchiveEntry::new_file("d.bin");
            w.push_archive_entry(e, Some(&data[..])).unwrap();
            w.finish().unwrap();
            let out = root.join(name);
            let r = extract(&a, &out, &Pick::all(), &Opts::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(r.written, 1, "{name}");
            assert_eq!(fs::read(out.join("d.bin")).unwrap(), data, "{name}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn volumes_split_and_missing() {
        let root = tmp("vols");
        let src = tree(&root);
        let a = root.join("whole.7z");
        create(std::slice::from_ref(&src), &a, &co(0, None, false), &Opts::default()).unwrap();
        let bytes = fs::read(&a).unwrap();
        let part = bytes.len() / 3 + 1;
        for (i, c) in bytes.chunks(part).enumerate() {
            fs::write(root.join(format!("v.7z.{:03}", i + 1)), c).unwrap();
        }
        let first = root.join("v.7z.001");
        let l = list(&first, &Opts::default()).unwrap();
        assert_eq!(l.volumes.len(), 3);
        let out = root.join("out");
        extract(&first, &out, &Pick::all(), &Opts::default()).unwrap();
        check_tree(&out);
        fs::remove_file(root.join("v.7z.002")).unwrap();
        assert_eq!(list(&first, &Opts::default()).unwrap_err(), Error::MissingVolume("v.7z.002".into()));
        fs::remove_file(root.join("v.7z.003")).unwrap();
        assert_eq!(list(&first, &Opts::default()).unwrap_err(), Error::MissingVolume("v.7z.002".into()));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cancel_create_and_extract() {
        let root = tmp("cancel");
        let src = root.join("big");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("big.txt"), text("big", 400_000)).unwrap();
        let a = root.join("big.7z");
        create(std::slice::from_ref(&src), &a, &co(1, None, false), &Opts::default()).unwrap();
        // extract: cancel once data flows; the half file is removed
        let mut opts = Opts::default();
        let flag = opts.cancel.clone();
        opts.progress = Some(Arc::new(move |p: &Progress| {
            if p.done > 0 {
                flag.store(true, Ordering::Relaxed);
            }
        }));
        let out = root.join("out");
        assert_eq!(extract(&a, &out, &Pick::all(), &opts).unwrap_err(), Error::Cancelled);
        assert!(files(&out).iter().all(|f| f.ends_with('/')), "{:?}", files(&out));
        // create: cancel stops it
        let b = root.join("c.7z");
        assert_eq!(create(std::slice::from_ref(&src), &b, &co(5, None, false), &opts).unwrap_err(), Error::Cancelled);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn not_a_7z_and_cut_short() {
        let root = tmp("bad");
        let a = root.join("x.7z");
        fs::write(&a, b"7z\xBC\xAF\x27\x1C\x00\x04garbage").unwrap();
        assert!(list(&a, &Opts::default()).is_err());
        let src = tree(&root);
        let b = root.join("y.7z");
        create(std::slice::from_ref(&src), &b, &co(5, None, false), &Opts::default()).unwrap();
        let bytes = fs::read(&b).unwrap();
        fs::write(&b, &bytes[..bytes.len() / 2]).unwrap();
        assert!(matches!(list(&b, &Opts::default()).unwrap_err(), Error::Other(s) if s.contains("cut short")));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn compress_memory_plan_stays_under_cap() {
        for cores in [1u64, 4, 16, 64] {
            for level in 1..=9u32 {
                let (threads, dict) = lzma2_plan(level, cores);
                assert!(threads as u64 * dict * 11 <= COMPRESS_MEM, "level {level}, {cores} cores: {threads} x {dict}");
                assert!(threads >= 1);
            }
        }
        // level 0 stores: no encoder memory
        assert!(matches!(methods(&co(0, None, false)).last().map(|m| m.method), Some(EncoderMethod::COPY)));
    }

    /* ── 50-part sets (x.7z.001 .. x.7z.050), started from any part ── */

    /// ten 9000-byte noise files (one in a Persian folder) packed at `level` and cut into 50 parts
    fn set50(tag: &str, level: u8) -> (PathBuf, Vec<(String, Vec<u8>)>) {
        let root = tmp(tag);
        let src = root.join("set");
        fs::create_dir_all(src.join("پوشه")).unwrap();
        let mut want = vec![];
        for i in 0..10u64 {
            let n = if i == 3 { format!("پوشه/بخش {i}.bin") } else { format!("f{i:02}.bin") };
            let data = noise(9000, 100 + i);
            fs::write(src.join(&n), &data).unwrap();
            want.push((format!("set/{n}"), data));
        }
        let whole = root.join("whole.7z");
        create(std::slice::from_ref(&src), &whole, &co(level, None, false), &Opts::default()).unwrap();
        let bytes = fs::read(&whole).unwrap();
        let chunk = bytes.len() / 50 + 1;
        let n = bytes.chunks(chunk).enumerate().map(|(i, c)| fs::write(root.join(format!("x.7z.{:03}", i + 1)), c).unwrap()).count();
        assert_eq!(n, 50);
        fs::remove_file(&whole).unwrap();
        fs::remove_dir_all(&src).unwrap();
        (root, want)
    }

    #[test]
    fn set50_7z_from_any_part_one_progress() {
        for level in [0u8, 5] {
            let (root, want) = set50(&format!("s50any{level}"), level);
            let l = list(&root.join("x.7z.027"), &Opts::default()).unwrap();
            assert_eq!(l.volumes.len(), 50);
            assert_eq!(l.volumes[0], root.join("x.7z.001"));
            let last = Arc::new(std::sync::Mutex::new(Progress::default()));
            let l2 = last.clone();
            let opts = Opts { progress: Some(Arc::new(move |p: &Progress| *l2.lock().unwrap() = p.clone())), ..Default::default() };
            let out = root.join("out");
            let r = extract(&root.join("x.7z.050"), &out, &Pick::all(), &opts).unwrap();
            assert!(r.failed.is_empty());
            for (n, d) in &want {
                assert_eq!(&fs::read(out.join(n)).unwrap(), d, "{n}");
            }
            let p = last.lock().unwrap().clone();
            assert_eq!((p.done, p.total), (90_000, 90_000));
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn set50_7z_missing_part_named() {
        let (root, _) = set50("s50miss", 0);
        fs::remove_file(root.join("x.7z.025")).unwrap();
        assert_eq!(list(&root.join("x.7z.040"), &Opts::default()).unwrap_err(), Error::MissingVolume("x.7z.025".into()));
        assert_eq!(extract(&root.join("x.7z.002"), &root.join("out"), &Pick::all(), &Opts::default()).unwrap_err(), Error::MissingVolume("x.7z.025".into()));
        fs::write(root.join("x.7z.025"), b"").unwrap();
        fs::remove_file(root.join("x.7z.025")).unwrap();
        let (root2, _) = set50("s50miss2", 0);
        fs::remove_file(root2.join("x.7z.050")).unwrap();
        assert_eq!(list(&root2.join("x.7z.010"), &Opts::default()).unwrap_err(), Error::MissingVolume("x.7z.050".into()));
        fs::remove_file(root2.join("x.7z.001")).unwrap();
        assert_eq!(list(&root2.join("x.7z.010"), &Opts::default()).unwrap_err(), Error::MissingVolume("x.7z.001".into()));
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&root2).unwrap();
    }

    #[test]
    fn set50_7z_cut_part_named_others_written() {
        let (root, want) = set50("s50cut", 0);
        let p = root.join("x.7z.025");
        let b = fs::read(&p).unwrap();
        fs::write(&p, &b[..b.len() / 2]).unwrap();
        let out = root.join("out");
        let r = extract(&root.join("x.7z.030"), &out, &Pick::all(), &Opts::default()).unwrap();
        // the cut part holds data of one or two items: only those fail, each naming the part
        assert!(!r.failed.is_empty() && r.failed.len() <= 2, "{r:?}");
        assert!(r.failed.iter().all(|f| f.1.contains("x.7z.025")), "{r:?}");
        assert_eq!(r.written + r.failed.len(), 12, "{r:?}");
        for (n, d) in &want {
            if !r.failed.iter().any(|f| &f.0 == n) {
                assert_eq!(&fs::read(out.join(n)).unwrap(), d, "{n}");
            }
        }
        fs::remove_dir_all(&root).unwrap();
    }

    /// Speed check on ~50 MB (run by hand: FM_SPEED_DIR holds src/ and speed5.rar; `--ignored --nocapture`).
    #[test]
    #[ignore]
    fn speed_check() {
        let Ok(dir) = std::env::var("FM_SPEED_DIR") else { return };
        let dir = PathBuf::from(dir);
        let a = dir.join("speed.7z");
        let _ = fs::remove_file(&a);
        let t = Instant::now();
        create(&[dir.join("src")], &a, &co(5, None, false), &Opts::default()).unwrap();
        println!("7z create level 5: {:?}, {} bytes", t.elapsed(), fs::metadata(&a).unwrap().len());
        for (name, arc) in [("7z extract", a.clone()), ("RAR5 extract", dir.join("speed5.rar"))] {
            let out = dir.join("out");
            let _ = fs::remove_dir_all(&out);
            let t = Instant::now();
            let r = if name.starts_with("7z") { extract(&arc, &out, &Pick::all(), &Opts::default()) } else { super::super::rar::extract(&arc, &out, &Pick::all(), &Opts::default()) }.unwrap();
            println!("{name}: {:?} ({} items)", t.elapsed(), r.written);
            assert_eq!(fs::read(out.join("src/text.log")).map(|v| v.len()).or_else(|_| fs::read(out.join("text.log")).map(|v| v.len())).unwrap(), fs::metadata(dir.join("src/text.log")).unwrap().len() as usize);
        }
    }
}
