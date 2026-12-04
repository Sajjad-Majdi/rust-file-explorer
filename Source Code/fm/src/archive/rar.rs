//! RAR 4 and 5 read through the official UnRAR source (built into the program by `unrar_sys`, no unrar.dll).
//! We talk to the UnRAR DLL interface ourselves (the `unrar` crate hides the data callback, the modified time and
//! the wide password): the data of each item comes to our callback, so we write it to a temp file under our own
//! safe name, report progress, stop on cancel even inside one big item, and rename it only when its CRC is right.
//! Passwords go in as UTF-16 through the password callback (Persian passwords work). Volumes (.part1.rar,
//! .rar/.r00) are followed by UnRAR itself from the first volume; a missing one gives its name.
use super::*;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::sync::Mutex;
use std::time::Instant;

// UnRAR DLL constants (dll.hpp of UnRAR 7.1)
const ERAR_SUCCESS: i32 = 0;
const ERAR_END_ARCHIVE: i32 = 10;
const ERAR_NO_MEMORY: i32 = 11;
const ERAR_BAD_DATA: i32 = 12;
const ERAR_BAD_ARCHIVE: i32 = 13;
const ERAR_UNKNOWN_FORMAT: i32 = 14;
const ERAR_EOPEN: i32 = 15;
const ERAR_ECREATE: i32 = 16;
const ERAR_ECLOSE: i32 = 17;
const ERAR_EREAD: i32 = 18;
const ERAR_EWRITE: i32 = 19;
const ERAR_UNKNOWN: i32 = 21;
const ERAR_MISSING_PASSWORD: i32 = 22;
const ERAR_EREFERENCE: i32 = 23;
const ERAR_BAD_PASSWORD: i32 = 24;
const ERAR_LARGE_DICT: i32 = 25;

const RAR_OM_LIST: u32 = 0;
const RAR_OM_EXTRACT: u32 = 1;
const RAR_SKIP: i32 = 0;
const RAR_TEST: i32 = 1;

const UCM_CHANGEVOLUME: u32 = 0;
const UCM_PROCESSDATA: u32 = 1;
const UCM_CHANGEVOLUMEW: u32 = 3;
const UCM_NEEDPASSWORDW: u32 = 4;
const UCM_LARGEDICT: u32 = 5;
const RAR_VOL_ASK: isize = 0;

const ROADF_SOLID: u32 = 0x0008;
const ROADF_ENCHEADERS: u32 = 0x0080;

const RHDF_SPLITBEFORE: u32 = 0x01;
const RHDF_ENCRYPTED: u32 = 0x04;
const RHDF_DIRECTORY: u32 = 0x20;

// RedirType values (FSREDIR_*)
const REDIR_HARDLINK: u32 = 4;
const REDIR_FILECOPY: u32 = 5;

type Callback = extern "C" fn(u32, isize, isize, isize) -> i32;

/// RAROpenArchiveDataEx exactly as dll.hpp lays it out (`#pragma pack(1)`; unrar_sys's copy is not packed).
#[repr(C, packed)]
struct OpenData {
    arc_name: *const i8,
    arc_name_w: *const u16,
    open_mode: u32,
    open_result: u32,
    cmt_buf: *mut i8,
    cmt_buf_size: u32,
    cmt_size: u32,
    cmt_state: u32,
    flags: u32,
    callback: Option<Callback>,
    user_data: isize,
    op_flags: u32,
    cmt_buf_w: *mut u16,
    reserved: [u32; 25],
}

/// RARHeaderDataEx exactly as dll.hpp lays it out (packed; the times and the long-name fields sit after pointers).
#[repr(C, packed)]
struct Header {
    arc_name: [u8; 1024],
    arc_name_w: [u16; 1024],
    file_name: [u8; 1024],
    file_name_w: [u16; 1024],
    flags: u32,
    pack_size: u32,
    pack_size_high: u32,
    unp_size: u32,
    unp_size_high: u32,
    host_os: u32,
    file_crc: u32,
    file_time: u32,
    unp_ver: u32,
    method: u32,
    file_attr: u32,
    cmt_buf: *mut i8,
    cmt_buf_size: u32,
    cmt_size: u32,
    cmt_state: u32,
    dict_size: u32,
    hash_type: u32,
    hash: [u8; 32],
    redir_type: u32,
    redir_name: *mut u16,
    redir_name_size: u32,
    dir_target: u32,
    mtime_low: u32,
    mtime_high: u32,
    ctime_low: u32,
    ctime_high: u32,
    atime_low: u32,
    atime_high: u32,
    arc_name_ex: *mut u16,
    arc_name_ex_size: u32,
    file_name_ex: *mut u16,
    file_name_ex_size: u32,
    reserved: [u32; 982],
}

/// UnRAR keeps its error code in one global while it opens an archive: two opens at once could mix their codes.
static OPEN_LOCK: Mutex<()> = Mutex::new(());

/// What the UnRAR callback reads and fills while one call runs.
struct Cb<'a> {
    opts: &'a Opts,
    /// UTF-16 password, no NUL; None or empty = none given
    pw: Option<Vec<u16>>,
    /// the volume UnRAR asked for and could not find
    missing: Option<String>,
    /// volumes UnRAR moved to, after the first
    volumes: Vec<PathBuf>,
    /// where item data goes (None = thrown away, e.g. a solid item that is only decoded to reach the next one)
    out: Option<std::io::BufWriter<std::fs::File>>,
    write_err: Option<String>,
    cancelled: bool,
    /// count data into `prog` (false for items decoded only to reach a later one)
    count: bool,
    /// no data of the current item reported yet (its first chunk is reported at once)
    fresh: bool,
    prog: Progress,
    last: Instant,
}

impl<'a> Cb<'a> {
    fn new(opts: &'a Opts) -> Box<Cb<'a>> {
        let pw = opts.password.as_deref().filter(|p| !p.is_empty()).map(|p| p.encode_utf16().collect());
        Box::new(Cb { opts, pw, missing: None, volumes: vec![], out: None, write_err: None, cancelled: false, count: false, fresh: false, prog: Progress::default(), last: Instant::now() })
    }
}

extern "C" fn callback(msg: u32, user: isize, p1: isize, p2: isize) -> i32 {
    if user == 0 {
        return -1;
    }
    // SAFETY: `user` is the `Cb` set right before the UnRAR call that runs this callback (see `set_cb`).
    let cb = unsafe { &mut *(user as *mut Cb) };
    match msg {
        UCM_PROCESSDATA => {
            if cb.opts.cancelled() {
                cb.cancelled = true;
                return -1;
            }
            if p2 <= 0 {
                return 1;
            }
            // SAFETY: UnRAR passes a buffer of p2 bytes.
            let data = unsafe { std::slice::from_raw_parts(p1 as *const u8, p2 as usize) };
            if let Some(w) = cb.out.as_mut()
                && let Err(e) = w.write_all(data)
            {
                cb.write_err = Some(super::sevenz::io_text(&e));
                return -1;
            }
            if cb.count {
                cb.prog.done += data.len() as u64;
                if cb.fresh || cb.last.elapsed().as_millis() >= 50 {
                    cb.fresh = false;
                    cb.opts.report(&cb.prog);
                    cb.last = Instant::now();
                }
            }
            1
        }
        // the ANSI twin of the volume message: UnRAR sends it after the wide one
        UCM_CHANGEVOLUME => {
            if p2 == RAR_VOL_ASK || cb.opts.cancelled() { -1 } else { 1 }
        }
        UCM_CHANGEVOLUMEW => {
            let name = wide_cstr(p1 as *const u16, 2048);
            if p2 == RAR_VOL_ASK {
                // the next volume is not there
                cb.missing = Some(name);
                return -1;
            }
            cb.volumes.push(PathBuf::from(name));
            if cb.opts.cancelled() {
                cb.cancelled = true;
                return -1;
            }
            1
        }
        UCM_NEEDPASSWORDW => match &cb.pw {
            Some(pw) if p2 > 1 => {
                let n = pw.len().min(p2 as usize - 1);
                // SAFETY: UnRAR gives a buffer of p2 UTF-16 units.
                unsafe {
                    std::ptr::copy_nonoverlapping(pw.as_ptr(), p1 as *mut u16, n);
                    *(p1 as *mut u16).add(n) = 0;
                }
                1
            }
            _ => -1,
        },
        // a dictionary bigger than UnRAR's default limit (4 GB): refuse rather than take that much memory
        UCM_LARGEDICT => 0,
        // UCM_NEEDPASSWORD (ANSI): the wide form above already answered
        _ => -1,
    }
}

fn wide_cstr(p: *const u16, max: usize) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    // SAFETY: a NUL-terminated buffer of at most `max` units from UnRAR.
    unsafe {
        while n < max && *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

/// One open archive handle (closed on drop).
struct Handle(*const unrar_sys::Handle);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle RAROpenArchiveEx returned, closed once.
        unsafe { unrar_sys::RARCloseArchive(self.0) };
    }
}

impl Handle {
    /// Point UnRAR's callback at `cb` for the next call (a fresh pointer each time, so Rust's own uses in between
    /// stay valid).
    fn set_cb(&self, cb: &mut Cb) {
        // SAFETY: live handle; `cb` outlives the call that follows.
        unsafe { unrar_sys::RARSetCallback(self.0, Some(callback), cb as *mut Cb as isize) };
    }
    fn read_header(&self, cb: &mut Cb, hd: &mut HeaderBuf) -> i32 {
        self.set_cb(cb);
        hd.prepare();
        // SAFETY: `hd.h` has the packed dll.hpp layout and its name buffers live in `hd`.
        unsafe { unrar_sys::RARReadHeaderEx(self.0, &mut *hd.h as *mut Header as *const unrar_sys::HeaderDataEx) }
    }
    fn process(&self, cb: &mut Cb, op: i32) -> i32 {
        self.set_cb(cb);
        // SAFETY: live handle; no destination: the data goes to the callback (test mode) or is skipped.
        unsafe { unrar_sys::RARProcessFileW(self.0, op, std::ptr::null(), std::ptr::null()) }
    }
}

/// A header with room for long names and link targets.
struct HeaderBuf {
    h: Box<Header>,
    name: Vec<u16>,
    redir: Vec<u16>,
}

impl HeaderBuf {
    fn new() -> HeaderBuf {
        // SAFETY: all-zero is a valid Header (null pointers, zero numbers), as dll.hpp asks.
        let h: Box<Header> = unsafe { Box::new(std::mem::zeroed()) };
        HeaderBuf { h, name: vec![0; 32768], redir: vec![0; 32768] }
    }
    fn prepare(&mut self) {
        self.name[0] = 0;
        self.redir[0] = 0;
        self.h.file_name_ex = self.name.as_mut_ptr();
        self.h.file_name_ex_size = self.name.len() as u32;
        self.h.redir_name = self.redir.as_mut_ptr();
        self.h.redir_name_size = self.redir.len() as u32;
    }
    fn entry(&self) -> Entry {
        let h = &self.h;
        let (flags, ul, uh, pl, ph, ml, mh, dos) = (h.flags, h.unp_size, h.unp_size_high, h.pack_size, h.pack_size_high, h.mtime_low, h.mtime_high, h.file_time);
        let mut name = wide_cstr(self.name.as_ptr(), self.name.len());
        if name.is_empty() {
            let w = h.file_name_w;
            name = wide_cstr(w.as_ptr(), w.len());
        }
        let mtime = ((mh as u64) << 32) | ml as u64;
        Entry {
            path: norm(&name),
            is_dir: flags & RHDF_DIRECTORY != 0,
            size: ((uh as u64) << 32) | ul as u64,
            packed: ((ph as u64) << 32) | pl as u64,
            modified: if mtime != 0 { mtime } else { dos_to_filetime(dos) },
            encrypted: flags & RHDF_ENCRYPTED != 0,
        }
    }
    fn flags(&self) -> u32 {
        self.h.flags
    }
    fn redir(&self) -> (u32, String) {
        let t = self.h.redir_type;
        (t, norm(&wide_cstr(self.redir.as_ptr(), self.redir.len())))
    }
}

/// DOS date/time (local time) -> FILETIME, used only when UnRAR gives no exact time.
fn dos_to_filetime(dos: u32) -> u64 {
    if dos == 0 {
        return 0;
    }
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Storage::FileSystem::LocalFileTimeToFileTime;
    let (y, m, d) = ((dos >> 25) as i64 + 1980, ((dos >> 21) & 15) as i64, ((dos >> 16) & 31) as i64);
    let (hh, mm, ss) = (((dos >> 11) & 31) as i64, ((dos >> 5) & 63) as i64, ((dos & 31) * 2) as i64);
    // days since 1970-01-01 (civil calendar)
    let (yy, mo) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mo + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let local = filetime_from_unix(days * 86_400 + hh * 3600 + mm * 60 + ss);
    let l = FILETIME { dwLowDateTime: local as u32, dwHighDateTime: (local >> 32) as u32 };
    let mut utc = FILETIME::default();
    // SAFETY: plain value conversion.
    if unsafe { LocalFileTimeToFileTime(&l, &mut utc) }.is_err() {
        return local;
    }
    ((utc.dwHighDateTime as u64) << 32) | utc.dwLowDateTime as u64
}

/// Open `path` in `mode`; Err holds the UnRAR code.
fn open(path: &Path, mode: u32, cb: &mut Cb) -> Result<(Handle, u32), i32> {
    let wpath: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut od = OpenData {
        arc_name: std::ptr::null(),
        arc_name_w: wpath.as_ptr(),
        open_mode: mode,
        open_result: 0,
        cmt_buf: std::ptr::null_mut(),
        cmt_buf_size: 0,
        cmt_size: 0,
        cmt_state: 0,
        flags: 0,
        callback: Some(callback),
        user_data: cb as *mut Cb as isize,
        op_flags: 0,
        cmt_buf_w: std::ptr::null_mut(),
        reserved: [0; 25],
    };
    let h = {
        let _g = OPEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `od` has the packed dll.hpp layout; `wpath` and `cb` live through the call.
        unsafe { unrar_sys::RAROpenArchiveEx(&mut od as *mut OpenData as *const unrar_sys::OpenArchiveDataEx) }
    };
    if h.is_null() {
        let r = od.open_result as i32;
        return Err(if r == 0 { ERAR_EOPEN } else { r });
    }
    let h = Handle(h);
    let r = od.open_result as i32;
    if r != ERAR_SUCCESS {
        return Err(r);
    }
    Ok((h, od.flags))
}

/// RAR 4 (true) or RAR 5 (false) from the signature; RAR 4 has no password check, so a wrong password shows only
/// as bad data.
fn is_rar4(path: &Path) -> bool {
    use std::io::Read;
    let mut sig = [0u8; 8];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut sig)).is_ok() && sig.starts_with(b"Rar!\x1A\x07\x00")
}

/// Are the names encrypted (`-hp`)? An open with no password then asks for one.
fn headers_need_password(path: &Path, opts: &Opts) -> bool {
    let bare = Opts { password: None, cancel: opts.cancel.clone(), progress: None };
    let mut cb = Cb::new(&bare);
    matches!(open(path, RAR_OM_LIST, &mut cb), Err(ERAR_MISSING_PASSWORD))
}

/// Turn an UnRAR code into our error.
fn err_of(code: i32, cb: &Cb, path: &Path, opts: &Opts) -> Error {
    if cb.cancelled || opts.cancelled() {
        return Error::Cancelled;
    }
    if let Some(w) = &cb.write_err {
        return Error::Io(w.clone());
    }
    match code {
        ERAR_MISSING_PASSWORD => Error::NeedPassword,
        ERAR_BAD_PASSWORD => Error::WrongPassword,
        ERAR_EOPEN => match &cb.missing {
            Some(m) => Error::MissingVolume(file_name(Path::new(m))),
            None => Error::Io(format!("cannot open {}", path.display())),
        },
        ERAR_BAD_DATA | ERAR_BAD_ARCHIVE | ERAR_UNKNOWN | ERAR_UNKNOWN_FORMAT if cb.pw.is_some() && headers_need_password(path, opts) => Error::WrongPassword,
        ERAR_BAD_ARCHIVE => Error::Unsupported(format!("{} is not a RAR archive or is badly damaged", file_name(path))),
        _ => Error::Other(reason(code)),
    }
}

/// Words for a failed item.
fn reason(code: i32) -> String {
    match code {
        ERAR_NO_MEMORY => "not enough memory".into(),
        ERAR_BAD_DATA => "damaged data (CRC error)".into(),
        ERAR_BAD_ARCHIVE => "damaged archive".into(),
        ERAR_UNKNOWN_FORMAT => "made by a newer RAR version or an unknown method".into(),
        ERAR_EOPEN => "a volume could not be opened".into(),
        ERAR_ECREATE | ERAR_EWRITE | ERAR_ECLOSE => "cannot write the file".into(),
        ERAR_EREAD => "read error".into(),
        ERAR_EREFERENCE => "the file it refers to is missing".into(),
        ERAR_LARGE_DICT => "needs a dictionary over 4 GB (refused)".into(),
        ERAR_BAD_PASSWORD => "wrong password".into(),
        ERAR_MISSING_PASSWORD => "needs a password".into(),
        c => format!("UnRAR error {c}"),
    }
}

/// The first volume of the set `path` belongs to (any part may be given); MissingVolume when that file is gone.
fn first_part(path: &Path) -> AResult<PathBuf> {
    let first = volumes::first_volume(path).unwrap_or_else(|| path.to_path_buf());
    if !first.exists() {
        return Err(Error::MissingVolume(file_name(&first)));
    }
    Ok(first)
}

/// Everything inside the archive. With encrypted names (`-hp`) nothing is readable without the password:
/// NeedPassword then. A damaged archive lists what is readable before the damage.
pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let first = first_part(path)?;
    let path = first.as_path();
    let parts = volumes::all_volumes(path);
    let mut entries: Vec<Entry> = vec![];
    let mut volumes = vec![path.to_path_buf()];
    let mut flags0 = 0;
    let mut start = 0usize;
    // one pass normally; a damaged volume ends a pass early and the next pass starts at the volume after it
    loop {
        let at = &parts[start];
        let mut cb = Cb::new(opts);
        let (h, flags) = match open(at, RAR_OM_LIST, &mut cb) {
            Ok(x) => x,
            Err(c) if start == 0 => return Err(err_of(c, &cb, path, opts)),
            Err(_) => break,
        };
        if start == 0 {
            flags0 = flags;
        }
        let mut hd = HeaderBuf::new();
        loop {
            opts.check()?;
            match h.read_header(&mut cb, &mut hd) {
                ERAR_SUCCESS => {}
                ERAR_END_ARCHIVE => break,
                c => {
                    let e = err_of(c, &cb, at, opts);
                    // keep what was read before damage; a password, cancel or missing part is a real stop
                    if matches!(e, Error::Other(_) | Error::Unsupported(_)) && (!entries.is_empty() || parts.len() > 1) {
                        break;
                    }
                    return Err(e);
                }
            }
            let e = hd.entry();
            // a pass started mid-set meets the tail of an item listed already
            if !e.path.is_empty() && hd.flags() & RHDF_SPLITBEFORE == 0 && !(start > 0 && entries.iter().any(|x| x.path == e.path)) {
                entries.push(e);
            }
            let c = h.process(&mut cb, RAR_SKIP);
            if c != ERAR_SUCCESS {
                let e = err_of(c, &cb, at, opts);
                if matches!(e, Error::Other(_) | Error::Unsupported(_)) {
                    break;
                }
                return Err(e);
            }
        }
        for v in cb.volumes.drain(..) {
            if !volumes.contains(&v) {
                volumes.push(v);
            }
        }
        // stopped before the last part: go on after the volume it reached
        let reached = volumes.last().and_then(|v| parts.iter().position(|p| p == v)).unwrap_or(start);
        if reached + 1 >= parts.len() {
            break;
        }
        start = reached.max(start) + 1;
        if !volumes.contains(&parts[start]) {
            volumes.push(parts[start].clone());
        }
    }
    Ok(Listing { format: None, entries, names_encrypted: flags0 & ROADF_ENCHEADERS != 0, volumes, solid: flags0 & ROADF_SOLID != 0 })
}

/// Extract the picked items. UnRAR reads items in order: unpicked ones are skipped (seeked over) in a normal archive
/// and decoded without writing in a solid one (they are needed to reach the later ones); the run stops after the
/// last picked item. Each item is written to a temp name and renamed when its CRC is right.
/// A damaged volume in a set (cut short, broken bytes) stops UnRAR; the run then opens the set again at the volume
/// where it stopped (or the next one) and goes on, so the items in the other volumes are still written.
pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let first = first_part(path)?;
    let path = first.as_path();
    let parts = volumes::all_volumes(path);
    // a middle volume shorter than the others: named in every failure it explains
    let cut = super::sevenz::short_part(&parts).map(|(i, _)| file_name(&parts[i]));
    let why = |r: String| match &cut {
        Some(c) => format!("{r} (part {c} is shorter than the other parts: cut short or damaged)"),
        None => r,
    };
    // headers first: finds a missing volume or a password problem before anything is written, and gives the total
    let listing = list(path, opts).map_err(|e| match (&cut, e) {
        (Some(c), Error::Other(r) | Error::Unsupported(r)) => Error::Other(format!("part {c} is damaged: {r}")),
        (_, e) => e,
    })?;
    let wanted: Vec<&Entry> = listing.entries.iter().filter(|e| pick.wants(&e.path) && pick.rel(&e.path).is_some()).collect();
    let total: u64 = wanted.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
    let rar4 = is_rar4(path);

    let mut st = Run { report: Report::default(), dirs: vec![], done: Default::default(), handled: Default::default(), any_encrypted_ok: false, prog: Progress { total, ..Default::default() } };
    let mut start = 0usize;
    loop {
        let before = st.handled.len();
        let stop_at = pass(&parts[start], start == 0, dest, pick, opts, rar4, wanted.len(), &mut st, &why)?;
        if st.handled.len() >= wanted.len() {
            break;
        }
        // UnRAR stopped early: go on from the volume where it stopped (one later when that gave nothing new)
        let reached = stop_at.and_then(|v| parts.iter().position(|p| *p == v)).unwrap_or(start);
        let next = if st.handled.len() > before && reached > start { reached } else { reached.max(start) + 1 };
        if next >= parts.len() {
            break;
        }
        start = next;
    }
    for e in &wanted {
        if !st.handled.contains(&e.path) {
            st.report.failed.push((e.path.clone(), why("not found in the readable parts of the archive".into())));
        }
    }
    opts.report(&st.prog);
    for (d, t) in st.dirs.iter().rev() {
        super::sevenz::set_dir_modified(d, *t);
    }
    let report = st.report;
    if report.written == 0
        && let Some((_, why)) = report.failed.first()
    {
        return Err(Error::Other(format!("nothing could be extracted: {why}")));
    }
    Ok(report)
}

/// What an extract has done so far (kept over the passes of a damaged set).
struct Run {
    report: Report,
    dirs: Vec<(PathBuf, u64)>,
    /// inside path -> written file, for hard links and file copies that point at an earlier item
    done: std::collections::HashMap<String, PathBuf>,
    /// picked items already written or failed
    handled: std::collections::HashSet<String>,
    any_encrypted_ok: bool,
    prog: Progress,
}

/// One pass of UnRAR from volume `start`; returns the volume it was in when it stopped.
#[allow(clippy::too_many_arguments)]
fn pass(start: &Path, from_first: bool, dest: &Path, pick: &Pick, opts: &Opts, rar4: bool, wanted: usize, st: &mut Run, why: &dyn Fn(String) -> String) -> AResult<Option<PathBuf>> {
    let mut cb = Cb::new(opts);
    cb.prog = std::mem::take(&mut st.prog);
    let r = pass_inner(start, from_first, dest, pick, opts, rar4, wanted, st, why, &mut cb);
    st.prog = std::mem::take(&mut cb.prog);
    r.map(|_| Some(cb.volumes.last().cloned().unwrap_or_else(|| start.to_path_buf())))
}

#[allow(clippy::too_many_arguments)]
fn pass_inner(start: &Path, from_first: bool, dest: &Path, pick: &Pick, opts: &Opts, rar4: bool, wanted: usize, st: &mut Run, why: &dyn Fn(String) -> String, cb: &mut Cb) -> AResult<()> {
    let path = start;
    let (h, flags) = match open(path, RAR_OM_EXTRACT, cb) {
        Ok(x) => x,
        Err(c) => {
            let e = err_of(c, cb, path, opts);
            // a later volume that does not open as a start: the caller lists what is left as failed
            return if from_first || matches!(e, Error::Cancelled | Error::NeedPassword | Error::WrongPassword) { Err(e) } else { Ok(()) };
        }
    };
    let solid = flags & ROADF_SOLID != 0;
    let mut hd = HeaderBuf::new();

    // stop after the last picked item: nothing after it is read
    while st.handled.len() < wanted {
        opts.check()?;
        match h.read_header(cb, &mut hd) {
            ERAR_SUCCESS => {}
            ERAR_END_ARCHIVE => break,
            c => match err_of(c, cb, path, opts) {
                e @ (Error::Cancelled | Error::NeedPassword | Error::WrongPassword) => return Err(e),
                // damage: the caller goes on from a later volume
                _ => break,
            },
        }
        // the tail of an item split over volumes, met after skipping its start or when starting mid-set
        if hd.flags() & RHDF_SPLITBEFORE != 0 {
            if h.process(cb, RAR_SKIP) != ERAR_SUCCESS {
                break;
            }
            continue;
        }
        let e = hd.entry();
        let rel = if pick.wants(&e.path) && !st.handled.contains(&e.path) { pick.rel(&e.path) } else { None };
        let Some(rel) = rel else {
            // a solid archive must decode it to reach the next items: test mode, data thrown away (cancel works)
            cb.out = None;
            cb.count = false;
            let c = h.process(cb, if solid { RAR_TEST } else { RAR_SKIP });
            if c != ERAR_SUCCESS {
                match err_of(c, cb, path, opts) {
                    e @ (Error::Cancelled | Error::NeedPassword | Error::WrongPassword | Error::MissingVolume(_)) => return Err(e),
                    // a damaged item nobody asked for: the picked ones report their own state
                    _ => {}
                }
            }
            continue;
        };
        st.handled.insert(e.path.clone());
        let report = &mut st.report;
        let Some(out) = safe_join(dest, &rel, &mut report.renamed) else {
            h.process(cb, if solid { RAR_TEST } else { RAR_SKIP });
            continue;
        };

        if e.is_dir {
            let c = h.process(cb, RAR_SKIP);
            if c == ERAR_MISSING_PASSWORD || c == ERAR_BAD_PASSWORD || cb.cancelled {
                return Err(err_of(c, cb, path, opts));
            }
            match std::fs::create_dir_all(&out) {
                Ok(()) => {
                    report.written += 1;
                    st.dirs.push((out, e.modified));
                }
                Err(err) => report.failed.push((e.path.clone(), super::sevenz::io_text(&err))),
            }
            continue;
        }

        // links: symlinks and junctions are not written (they could point outside dest); hard links and file
        // copies become a copy of the item they name when that item was written in this run
        let (redir, target) = hd.redir();
        if redir != 0 {
            h.process(cb, if solid { RAR_TEST } else { RAR_SKIP });
            if cb.cancelled {
                return Err(Error::Cancelled);
            }
            if redir == REDIR_HARDLINK || redir == REDIR_FILECOPY {
                match st.done.get(&target) {
                    Some(src) => match std::fs::copy(src, &out) {
                        Ok(_) => {
                            set_modified(&out, e.modified);
                            report.written += 1;
                        }
                        Err(err) => report.failed.push((e.path.clone(), super::sevenz::io_text(&err))),
                    },
                    None => report.failed.push((e.path.clone(), format!("link to {target}, which was not extracted"))),
                }
            }
            continue;
        }

        if let Some(parent) = out.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            report.failed.push((e.path.clone(), super::sevenz::io_text(&err)));
            h.process(cb, if solid { RAR_TEST } else { RAR_SKIP });
            continue;
        }
        let tmp = super::sevenz::temp_path(&out);
        let file = match std::fs::File::create(&tmp) {
            Ok(f) => f,
            Err(err) => {
                report.failed.push((e.path.clone(), super::sevenz::io_text(&err)));
                h.process(cb, if solid { RAR_TEST } else { RAR_SKIP });
                continue;
            }
        };
        cb.out = Some(std::io::BufWriter::with_capacity(1 << 20, file));
        cb.write_err = None;
        cb.count = true;
        cb.fresh = true;
        cb.prog.current = e.path.clone();
        let done_before = cb.prog.done;
        opts.report(&cb.prog);
        let c = h.process(cb, RAR_TEST);
        let flushed = cb.out.take().map(|mut w| w.flush().map_err(|x| super::sevenz::io_text(&x))).unwrap_or(Ok(()));
        let ok = c == ERAR_SUCCESS && cb.write_err.is_none() && flushed.is_ok();
        if ok && std::fs::rename(&tmp, &out).is_ok() {
            set_modified(&out, e.modified);
            report.written += 1;
            st.any_encrypted_ok |= e.encrypted;
            st.done.insert(e.path.clone(), out);
            continue;
        }
        let _ = std::fs::remove_file(&tmp);
        // a failed item still counts as done in the progress (the bar must reach the end)
        cb.prog.done = done_before + e.size;
        if ok {
            report.failed.push((e.path.clone(), format!("cannot write {}", out.display())));
            continue;
        }
        let err = match (&cb.write_err, flushed) {
            (Some(w), _) => Error::Io(w.clone()),
            (None, Err(w)) => Error::Io(w),
            _ => err_of(c, cb, path, opts),
        };
        match err {
            Error::Cancelled | Error::NeedPassword | Error::WrongPassword => return Err(err),
            // RAR 4 keeps no password check: a wrong password shows as bad data in the first encrypted item
            _ if rar4 && e.encrypted && !st.any_encrypted_ok && matches!(c, ERAR_BAD_DATA | ERAR_UNKNOWN | ERAR_BAD_ARCHIVE) => return Err(Error::WrongPassword),
            Error::MissingVolume(_) => {
                report.failed.push((e.path.clone(), err.to_string()));
                if report.written == 0 {
                    return Err(err);
                }
                break;
            }
            _ => report.failed.push((e.path.clone(), why(if c != ERAR_SUCCESS { reason(c) } else { err.to_string() }))),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicUsize;

    fn fx(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/archives/rar").join(name)
    }
    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fm-rar-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn pw(p: &str) -> Opts {
        Opts::with_password(Some(p))
    }
    fn text(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }
    /// every file under `d` (relative, `/`), to check nothing extra or half-written was left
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
    /// 2021-03-04 05:06:08 UTC, the time every fixture file got
    fn t0() -> u64 {
        filetime_from_unix(1_614_834_368)
    }
    fn hello() -> String {
        "Hello RAR line\n".repeat(50)
    }
    fn report_fa() -> String {
        "سلام دنیا، این یک فایل آزمایشی است.".repeat(20)
    }

    #[test]
    fn rar5_list() {
        let l = list(&fx("rar5.rar"), &Opts::default()).unwrap();
        let mut names: Vec<_> = l.entries.iter().map(|e| (e.path.as_str(), e.is_dir, e.size)).collect();
        names.sort();
        assert_eq!(names, vec![("docs", true, 0), ("docs/readme.md", false, 570), ("empty", true, 0), ("hello.txt", false, 750), ("zero.txt", false, 0), ("پوشه", true, 0), ("پوشه/گزارش مالی.txt", false, report_fa().len() as u64)]);
        assert!(l.entries.iter().all(|e| !e.encrypted));
        // files and the empty folder carry the time set on them (the other folders got files written into them)
        assert!(l.entries.iter().filter(|e| !e.is_dir || e.path == "empty").all(|e| e.modified == t0()));
        assert!(!l.solid && !l.names_encrypted);
        assert_eq!(l.volumes, vec![fx("rar5.rar")]);
    }

    #[test]
    fn rar5_extract_all_keeps_names_times_empty_items() {
        let d = tmp("all5");
        let r = extract(&fx("rar5.rar"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.written, 7);
        assert!(r.failed.is_empty());
        assert_eq!(files(&d), vec!["docs/", "docs/readme.md", "empty/", "hello.txt", "zero.txt", "پوشه/", "پوشه/گزارش مالی.txt"]);
        assert_eq!(text(&d.join("hello.txt")), hello());
        assert_eq!(text(&d.join("پوشه/گزارش مالی.txt")), report_fa());
        assert_eq!(text(&d.join("docs/readme.md")), "# readme\ntext text\n".repeat(30));
        assert_eq!(fs::metadata(d.join("zero.txt")).unwrap().len(), 0);
        assert_eq!(mtime(&d.join("hello.txt")), t0());
        assert_eq!(mtime(&d.join("empty")), t0());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rar5_extract_picked_and_stripped() {
        let d = tmp("pick5");
        let sel = vec!["پوشه".to_string()];
        let r = extract(&fx("rar5.rar"), &d, &Pick::new(Some(&sel), ""), &Opts::default()).unwrap();
        assert_eq!(r.written, 2);
        assert_eq!(files(&d), vec!["پوشه/", "پوشه/گزارش مالی.txt"]);
        let d2 = tmp("strip5");
        let sel = vec!["پوشه/گزارش مالی.txt".to_string()];
        extract(&fx("rar5.rar"), &d2, &Pick::new(Some(&sel), "پوشه"), &Opts::default()).unwrap();
        assert_eq!(files(&d2), vec!["گزارش مالی.txt"]);
        fs::remove_dir_all(&d).unwrap();
        fs::remove_dir_all(&d2).unwrap();
    }

    #[test]
    fn solid_pick_one_item_progress_total() {
        let l = list(&fx("solid5.rar"), &Opts::default()).unwrap();
        assert!(l.solid);
        assert_eq!(l.entries.len(), 6);
        let d = tmp("solid5");
        let sel = vec!["f5.txt".to_string()];
        let last = Arc::new(std::sync::Mutex::new(Progress::default()));
        let l2 = last.clone();
        let opts = Opts { progress: Some(Arc::new(move |p: &Progress| *l2.lock().unwrap() = p.clone())), ..Default::default() };
        let r = extract(&fx("solid5.rar"), &d, &Pick::new(Some(&sel), ""), &opts).unwrap();
        assert_eq!(r.written, 1);
        assert_eq!(files(&d), vec!["f5.txt"]);
        let want = format!("{}\n", "file 5 ".repeat(40)).repeat(20);
        assert_eq!(text(&d.join("f5.txt")), want);
        let p = last.lock().unwrap().clone();
        assert_eq!((p.done, p.total), (want.len() as u64, want.len() as u64));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn encrypted_data_rar5_need_wrong_right() {
        let a = fx("enc5.rar");
        let l = list(&a, &Opts::default()).unwrap();
        assert!(!l.names_encrypted);
        assert!(l.entries.iter().filter(|e| !e.is_dir && e.size > 0).all(|e| e.encrypted));
        let d = tmp("enc5");
        assert_eq!(extract(&a, &d, &Pick::all(), &Opts::default()).unwrap_err(), Error::NeedPassword);
        assert_eq!(extract(&a, &d, &Pick::all(), &pw("nope")).unwrap_err(), Error::WrongPassword);
        // nothing half-written by the failed runs (folders made before the first file are fine)
        assert!(files(&d).iter().all(|f| f.ends_with('/')));
        let r = extract(&a, &d, &Pick::all(), &pw("secret")).unwrap();
        assert_eq!(r.written, 7);
        assert_eq!(text(&d.join("hello.txt")), hello());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn encrypted_names_rar5_list_needs_password() {
        let a = fx("hp5.rar");
        assert_eq!(list(&a, &Opts::default()).unwrap_err(), Error::NeedPassword);
        assert_eq!(list(&a, &pw("nope")).unwrap_err(), Error::WrongPassword);
        let l = list(&a, &pw("secret")).unwrap();
        assert!(l.names_encrypted);
        assert_eq!(l.entries.len(), 7);
        let d = tmp("hp5");
        assert_eq!(extract(&a, &d, &Pick::all(), &Opts::default()).unwrap_err(), Error::NeedPassword);
        assert_eq!(extract(&a, &d, &Pick::all(), &pw("bad")).unwrap_err(), Error::WrongPassword);
        assert!(files(&d).is_empty());
        extract(&a, &d, &Pick::all(), &pw("secret")).unwrap();
        assert_eq!(text(&d.join("پوشه/گزارش مالی.txt")), report_fa());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn persian_password_solid_encrypted_names() {
        let a = fx("hpfa5.rar");
        let l = list(&a, &pw("رمز۱۲۳")).unwrap();
        assert!(l.names_encrypted && l.solid);
        let d = tmp("hpfa5");
        let sel = vec!["f3.txt".to_string()];
        let r = extract(&a, &d, &Pick::new(Some(&sel), ""), &pw("رمز۱۲۳")).unwrap();
        assert_eq!(r.written, 1);
        assert_eq!(text(&d.join("f3.txt")), format!("{}\n", "file 3 ".repeat(40)).repeat(20));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn volumes_rar5_new_naming() {
        let l = list(&fx("vol5.part1.rar"), &Opts::default()).unwrap();
        assert_eq!(l.volumes, vec![fx("vol5.part1.rar"), fx("vol5.part2.rar"), fx("vol5.part3.rar")]);
        let mut e: Vec<_> = l.entries.iter().map(|e| (e.path.clone(), e.size)).collect();
        e.sort();
        assert_eq!(e, vec![("blob.bin".to_string(), 30000), ("small.txt".to_string(), 25)]);
        let d = tmp("vol5");
        let r = extract(&fx("vol5.part1.rar"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.written, 2);
        assert_eq!(fs::metadata(d.join("blob.bin")).unwrap().len(), 30000);
        // only the item at the end: the split blob before it is skipped across the volumes
        let d2 = tmp("vol5b");
        let sel = vec!["small.txt".to_string()];
        extract(&fx("vol5.part1.rar"), &d2, &Pick::new(Some(&sel), ""), &Opts::default()).unwrap();
        assert_eq!(text(&d2.join("small.txt")), "small file after the blob");
        assert_eq!(files(&d2), vec!["small.txt"]);
        fs::remove_dir_all(&d).unwrap();
        fs::remove_dir_all(&d2).unwrap();
    }

    #[test]
    fn missing_volume_named() {
        let d = tmp("miss5");
        fs::copy(fx("vol5.part1.rar"), d.join("vol5.part1.rar")).unwrap();
        fs::copy(fx("vol5.part3.rar"), d.join("vol5.part3.rar")).unwrap();
        assert_eq!(list(&d.join("vol5.part1.rar"), &Opts::default()).unwrap_err(), Error::MissingVolume("vol5.part2.rar".into()));
        let out = d.join("out");
        assert_eq!(extract(&d.join("vol5.part1.rar"), &out, &Pick::all(), &Opts::default()).unwrap_err(), Error::MissingVolume("vol5.part2.rar".into()));
        // RAR 4, new naming
        assert_eq!(list(&fx("rar4_novol2.part1.rar"), &Opts::default()).unwrap_err(), Error::MissingVolume("rar4_novol2.part2.rar".into()));
        // RAR 4, old naming (.rar, .r00, .r01)
        fs::copy(fx("rar4_oldvol.rar"), d.join("old.rar")).unwrap();
        fs::copy(fx("rar4_oldvol.r01"), d.join("old.r01")).unwrap();
        assert_eq!(list(&d.join("old.rar"), &Opts::default()).unwrap_err(), Error::MissingVolume("old.r00".into()));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn volumes_rar4_old_naming() {
        let l = list(&fx("rar4_oldvol.rar"), &Opts::default()).unwrap();
        assert_eq!(l.volumes, vec![fx("rar4_oldvol.rar"), fx("rar4_oldvol.r00"), fx("rar4_oldvol.r01")]);
        let d = tmp("old4");
        let r = extract(&fx("rar4_oldvol.rar"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.written, 2, "{r:?}");
        assert_eq!(fs::metadata(d.join("blob.bin")).unwrap().len(), 30000);
        assert_eq!(text(&d.join("small.txt")), "small file after the blob");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn damaged_item_fails_others_written() {
        for name in ["damaged5.rar", "rar4_damaged.rar"] {
            let d = tmp(&format!("dmg-{name}"));
            let r = extract(&fx(name), &d, &Pick::all(), &Opts::default()).unwrap();
            assert_eq!(r.written, 2, "{name}: {r:?}");
            assert_eq!(r.failed.len(), 1, "{name}");
            assert_eq!(r.failed[0].0, "two.txt");
            assert!(r.failed[0].1.contains("CRC"), "{}", r.failed[0].1);
            assert_eq!(files(&d), vec!["one.txt", "three.txt"], "{name}: no broken or temp file left");
            assert_eq!(text(&d.join("three.txt")), "THREE-".repeat(500));
            fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn rar4_store_names_and_time() {
        let l = list(&fx("rar4_store.rar"), &Opts::default()).unwrap();
        let mut names: Vec<_> = l.entries.iter().map(|e| (e.path.as_str(), e.is_dir)).collect();
        names.sort();
        assert_eq!(names, vec![("empty", true), ("hello.txt", false), ("zero.txt", false), ("پوشه", true), ("پوشه/گزارش.txt", false)]);
        // RAR 4 keeps a local DOS time: 2021-03-04 05:06:08 on this PC's clock
        let e = l.entries.iter().find(|e| e.path == "hello.txt").unwrap();
        assert_eq!(e.modified, dos_to_filetime((41 << 25) | (3 << 21) | (4 << 16) | (5 << 11) | (6 << 5) | 4));
        let d = tmp("store4");
        let r = extract(&fx("rar4_store.rar"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.written, 5);
        assert_eq!(text(&d.join("پوشه/گزارش.txt")), "سلام دنیا".repeat(30));
        assert_eq!(mtime(&d.join("hello.txt")), e.modified);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rar4_encrypted_need_wrong_right() {
        let a = fx("rar4_crypted_unrar.rar");
        let l = list(&a, &Opts::default()).unwrap();
        assert!(l.entries.iter().any(|e| e.encrypted));
        let d = tmp("crypt4");
        assert_eq!(extract(&a, &d, &Pick::all(), &Opts::default()).unwrap_err(), Error::NeedPassword);
        // RAR 4 has no password check: the wrong one is found from the bad data, and nothing is left
        assert_eq!(extract(&a, &d, &Pick::all(), &pw("wrong")).unwrap_err(), Error::WrongPassword);
        assert!(files(&d).iter().all(|f| f.ends_with('/')));
        let r = extract(&a, &d, &Pick::all(), &pw("unrar")).unwrap();
        assert!(r.written >= 1 && r.failed.is_empty());
        let v = list(&fx("rar4_version.rar"), &Opts::default()).unwrap();
        assert_eq!(v.entries[0].path, "VERSION");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn cancel_before_and_inside_one_item() {
        let d = tmp("cancel");
        let opts = Opts::default();
        opts.cancel.store(true, Ordering::Relaxed);
        assert_eq!(extract(&fx("big5.rar"), &d, &Pick::all(), &opts).unwrap_err(), Error::Cancelled);
        // cancel from the progress callback while the 16 MiB item is being written
        let calls = Arc::new(AtomicUsize::new(0));
        let c2 = calls.clone();
        let mut opts = Opts::default();
        let flag = opts.cancel.clone();
        opts.progress = Some(Arc::new(move |p: &Progress| {
            if p.done > 0 {
                c2.fetch_add(1, Ordering::Relaxed);
                flag.store(true, Ordering::Relaxed);
            }
        }));
        assert_eq!(extract(&fx("big5.rar"), &d, &Pick::all(), &opts).unwrap_err(), Error::Cancelled);
        assert!(files(&d).is_empty(), "the half item is removed: {:?}", files(&d));
        // and the whole thing works when not cancelled
        let r = extract(&fx("big5.rar"), &d, &Pick::all(), &Opts::default()).unwrap();
        assert_eq!(r.written, 1);
        assert_eq!(fs::metadata(d.join("big.txt")).unwrap().len(), 16 << 20);
        fs::remove_dir_all(&d).unwrap();
    }

    /* ── 50-part sets, started from any part ── */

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
    /// what the RAR 5 set holds (made by Rar.exe -m0 -v1970b from these files)
    fn set5_files() -> Vec<(String, Vec<u8>)> {
        (0..10).map(|i| (if i == 3 { format!("پوشه/بخش {i}.bin") } else { format!("f{i:02}.bin") }, noise(9000, 100 + i as u64))).collect()
    }
    /// copy the RAR 5 50-part set to a temp folder
    fn set5(tag: &str) -> PathBuf {
        let d = tmp(tag);
        for e in fs::read_dir(fx("set50")).unwrap().flatten() {
            fs::copy(e.path(), d.join(e.file_name())).unwrap();
        }
        d
    }
    fn crc32(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
        }
        !c
    }
    /// A RAR 4 store-method set with old naming (`x.rar`, `x.r00`, ...): ten 5000-byte files cut into 50 parts of
    /// 1000 data bytes (WinRAR 7 no longer writes RAR 4).
    fn rar4_set(d: &Path) -> Vec<(String, Vec<u8>)> {
        let files: Vec<(String, Vec<u8>)> = (0..10).map(|i| (format!("g{i:02}.bin"), noise(5000, 300 + i as u64))).collect();
        fn head(t: u8, flags: u16, body: &[u8]) -> Vec<u8> {
            let mut h = vec![t];
            h.extend_from_slice(&flags.to_le_bytes());
            h.extend_from_slice(&((7 + body.len()) as u16).to_le_bytes());
            h.extend_from_slice(body);
            let mut out = (crc32(&h) as u16).to_le_bytes().to_vec();
            out.extend(h);
            out
        }
        let all: Vec<(usize, usize)> = files.iter().enumerate().flat_map(|(fi, f)| (0..f.1.len()).step_by(1000).map(move |o| (fi, o))).collect();
        assert_eq!(all.len(), 50);
        for (v, &(fi, off)) in all.iter().enumerate() {
            let (name, data) = &files[fi];
            let chunk = &data[off..off + 1000];
            let mut out = b"Rar!\x1a\x07\x00".to_vec();
            out.extend(head(0x73, 0x0001 | if v == 0 { 0x0100 } else { 0 }, &[0; 6]));
            let before = off > 0;
            let after = off + 1000 < data.len();
            let crc = if after { crc32(chunk) } else { crc32(data) };
            let mut body = vec![];
            body.extend_from_slice(&1000u32.to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.push(2);
            body.extend_from_slice(&crc.to_le_bytes());
            body.extend_from_slice(&0x5264_28A4u32.to_le_bytes());
            body.extend_from_slice(&[29, 0x30]);
            body.extend_from_slice(&(name.len() as u16).to_le_bytes());
            body.extend_from_slice(&0x20u32.to_le_bytes());
            body.extend_from_slice(name.as_bytes());
            out.extend(head(0x74, 0x8000 | before as u16 | (after as u16) << 1, &body));
            out.extend_from_slice(chunk);
            out.extend(head(0x7B, 0x4000 | (v < 49) as u16, &[]));
            let vn = if v == 0 { "x.rar".to_string() } else { format!("x.r{:02}", v - 1) };
            fs::write(d.join(vn), out).unwrap();
        }
        files
    }
    fn check_set(out: &Path, want: &[(String, Vec<u8>)]) {
        for (n, data) in want {
            assert_eq!(&fs::read(out.join(n)).unwrap(), data, "{n}");
        }
    }
    /// extract from a middle part with one progress for the whole set
    fn whole_set_from(part: &Path, want: &[(String, Vec<u8>)], parts: usize) {
        let out = part.parent().unwrap().join("out");
        let last = Arc::new(std::sync::Mutex::new(Progress::default()));
        let l2 = last.clone();
        let opts = Opts { progress: Some(Arc::new(move |p: &Progress| *l2.lock().unwrap() = p.clone())), ..Default::default() };
        let l = list(part, &Opts::default()).unwrap();
        assert_eq!(l.volumes.len(), parts);
        let r = extract(part, &out, &Pick::all(), &opts).unwrap();
        assert!(r.failed.is_empty(), "{r:?}");
        check_set(&out, want);
        let total: u64 = want.iter().map(|w| w.1.len() as u64).sum();
        let p = last.lock().unwrap().clone();
        assert_eq!((p.done, p.total), (total, total));
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn set50_rar5_new_naming_from_any_part() {
        let d = set5("s5any");
        whole_set_from(&d.join("x.part27.rar"), &set5_files(), 50);
        whole_set_from(&d.join("x.part50.rar"), &set5_files(), 50);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn set50_rar5_missing_part_named() {
        let d = set5("s5miss");
        fs::remove_file(d.join("x.part25.rar")).unwrap();
        assert_eq!(list(&d.join("x.part40.rar"), &Opts::default()).unwrap_err(), Error::MissingVolume("x.part25.rar".into()));
        assert_eq!(extract(&d.join("x.part03.rar"), &d.join("out"), &Pick::all(), &Opts::default()).unwrap_err(), Error::MissingVolume("x.part25.rar".into()));
        fs::remove_file(d.join("x.part01.rar")).unwrap();
        assert_eq!(list(&d.join("x.part40.rar"), &Opts::default()).unwrap_err(), Error::MissingVolume("x.part01.rar".into()));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn set50_rar5_cut_part_named() {
        let d = set5("s5cut");
        let p = d.join("x.part25.rar");
        let b = fs::read(&p).unwrap();
        fs::write(&p, &b[..b.len() / 2]).unwrap();
        let r = extract(&d.join("x.part10.rar"), &d.join("out"), &Pick::all(), &Opts::default());
        let text = format!("{r:?}");
        assert!(text.contains("x.part25.rar"), "{text}");
        // only the item running through the cut part fails; UnRAR is started again after it for the rest
        let r = r.unwrap();
        assert_eq!((r.written, r.failed.len()), (9, 1), "{r:?}");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn set50_rar4_old_naming_from_any_part_missing_and_cut() {
        let d = tmp("s4");
        let want = rar4_set(&d);
        whole_set_from(&d.join("x.r30"), &want, 50);
        fs::rename(d.join("x.r20"), d.join("away")).unwrap();
        assert_eq!(list(&d.join("x.r40"), &Opts::default()).unwrap_err(), Error::MissingVolume("x.r20".into()));
        fs::rename(d.join("away"), d.join("x.r20")).unwrap();
        let b = fs::read(d.join("x.r20")).unwrap();
        fs::write(d.join("x.r20"), &b[..b.len() / 2]).unwrap();
        let r = extract(&d.join("x.r05"), &d.join("out"), &Pick::all(), &Opts::default());
        let text = format!("{r:?}");
        assert!(text.contains("x.r20"), "{text}");
        let r = r.unwrap();
        assert_eq!((r.written, r.failed.len()), (9, 1), "{r:?}");
        assert_eq!(r.failed[0].0, "g04.bin");
        fs::remove_dir_all(&d).unwrap();
    }
}
