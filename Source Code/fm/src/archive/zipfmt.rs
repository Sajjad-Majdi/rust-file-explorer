//! ZIP read and write.
//!
//! Read: our own central-directory reader finds every item (UTF-8 names, old code-page names through
//! `names::decode_legacy`, the Info-ZIP Unicode path field 0x7075, Zip64, NTFS / Unix extra times), maps split and
//! spanned zips (`.z01`..`.zip`, where each item's offset is per disk, and `.zip.001` byte splits), and when the
//! central directory is missing or broken it rebuilds the list by scanning the local headers. It then hands the
//! `zip` crate a clean view (the data plus a rebuilt central directory with absolute offsets, UTF-8 names and no
//! duplicates), and the crate decrypts (ZipCrypto, AES-128/192/256) and decompresses
//! (Store/Deflate/Deflate64/BZip2/LZMA/Zstd/XZ). Write: the `zip` crate (Deflate at the level, AES-256, UTF-8 names,
//! Zip64 when needed, NTFS times).
use super::volumes::{self, Chain};
use super::*;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};

/// A Read + Seek source the zip crate can own.
trait Rs: Read + Seek + Send {}
impl<T: Read + Seek + Send> Rs for T {}

/// One item of the central directory, offsets made absolute, name decoded.
#[derive(Clone, Debug, Default)]
struct Rec {
    /// decoded, normalized inside path (no trailing `/`)
    name: String,
    is_dir: bool,
    made_by: u16,
    need: u16,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    csize: u64,
    usize: u64,
    int_attr: u16,
    ext_attr: u32,
    /// absolute offset of the local header in the stream
    off: u64,
    /// extra fields without Zip64 (0x0001) and Unicode path (0x7075): those are rebuilt
    extra: Vec<u8>,
    /// FILETIME
    modified: u64,
}

impl Rec {
    fn encrypted(&self) -> bool {
        self.flags & 1 != 0
    }

    fn entry(&self) -> Entry {
        Entry { path: self.name.clone(), is_dir: self.is_dir, size: self.usize, packed: self.csize, modified: self.modified, encrypted: self.encrypted() }
    }

    /// The central directory record the zip crate reads: UTF-8 name with the flag, absolute offset, disk 0.
    fn write_cd(&self, out: &mut Vec<u8>) {
        let mut name = self.name.clone();
        if self.is_dir {
            name.push('/');
        }
        let big = |v: u64| v >= 0xFFFF_FFFF;
        let mut z64 = vec![];
        if big(self.usize) {
            z64.extend_from_slice(&self.usize.to_le_bytes());
        }
        if big(self.csize) {
            z64.extend_from_slice(&self.csize.to_le_bytes());
        }
        if big(self.off) {
            z64.extend_from_slice(&self.off.to_le_bytes());
        }
        let mut extra = self.extra.clone();
        if !z64.is_empty() {
            extra.extend_from_slice(&1u16.to_le_bytes());
            extra.extend_from_slice(&(z64.len() as u16).to_le_bytes());
            extra.extend_from_slice(&z64);
        }
        let need = if z64.is_empty() { self.need } else { self.need.max(45) };
        let c32 = |v: u64| if big(v) { 0xFFFF_FFFFu32 } else { v as u32 };
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&self.made_by.to_le_bytes());
        out.extend_from_slice(&need.to_le_bytes());
        out.extend_from_slice(&(self.flags | 0x0800).to_le_bytes());
        out.extend_from_slice(&self.method.to_le_bytes());
        out.extend_from_slice(&self.time.to_le_bytes());
        out.extend_from_slice(&self.date.to_le_bytes());
        out.extend_from_slice(&self.crc.to_le_bytes());
        out.extend_from_slice(&c32(self.csize).to_le_bytes());
        out.extend_from_slice(&c32(self.usize).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len().min(0xFFFF) as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&self.int_attr.to_le_bytes());
        out.extend_from_slice(&self.ext_attr.to_le_bytes());
        out.extend_from_slice(&c32(self.off).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&extra[..extra.len().min(0xFFFF)]);
    }
}

fn le16(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn le32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn le64(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

/// Split extra data into its fields: (id, data).
fn fields(extra: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = vec![];
    let mut i = 0;
    while i + 4 <= extra.len() {
        let id = le16(extra, i);
        let n = le16(extra, i + 2) as usize;
        if i + 4 + n > extra.len() {
            break;
        }
        out.push((id, &extra[i + 4..i + 4 + n]));
        i += 4 + n;
    }
    out
}

/// Fill a record from the raw name and extra: the decoded name, Zip64 values, the best modified time.
/// `z64` lists which of usize/csize/offset/disk were 0xFFFF.. in the fixed part (they come from field 0x0001).
fn finish_rec(r: &mut Rec, raw_name: &[u8], extra: &[u8], z64: [bool; 4], disk: &mut u32) {
    let mut name: Option<String> = None;
    let mut ntfs = 0u64;
    let mut unix = 0u64;
    let mut kept = vec![];
    for (id, d) in fields(extra) {
        match id {
            0x0001 => {
                let mut at = 0;
                let mut take8 = |want: bool| -> Option<u64> {
                    if want && at + 8 <= d.len() {
                        let v = le64(d, at);
                        at += 8;
                        Some(v)
                    } else {
                        None
                    }
                };
                if let Some(v) = take8(z64[0]) {
                    r.usize = v;
                }
                if let Some(v) = take8(z64[1]) {
                    r.csize = v;
                }
                if let Some(v) = take8(z64[2]) {
                    r.off = v;
                }
                if z64[3] && at + 4 <= d.len() {
                    *disk = le32(d, at);
                }
                continue;
            }
            0x7075 => {
                // Info-ZIP Unicode path: version, CRC-32 of the raw name, UTF-8 name
                if d.len() > 5 && d[0] == 1 {
                    let mut crc = flate2::Crc::new();
                    crc.update(raw_name);
                    if crc.sum() == le32(d, 1)
                        && let Ok(s) = std::str::from_utf8(&d[5..])
                    {
                        name = Some(s.to_string());
                    }
                }
                continue;
            }
            0x000A => {
                // NTFS: reserved, then tags; tag 1 holds mtime, atime, ctime
                let mut i = 4;
                while i + 4 <= d.len() {
                    let tag = le16(d, i);
                    let n = le16(d, i + 2) as usize;
                    if tag == 1 && n >= 8 && i + 12 <= d.len() {
                        ntfs = le64(d, i + 4);
                    }
                    i += 4 + n;
                }
            }
            0x5455 => {
                if d.len() >= 5 && d[0] & 1 != 0 {
                    unix = filetime_from_unix(le32(d, 1) as i32 as i64);
                }
            }
            _ => {}
        }
        kept.extend_from_slice(&id.to_le_bytes());
        kept.extend_from_slice(&(d.len() as u16).to_le_bytes());
        kept.extend_from_slice(d);
    }
    r.extra = kept;
    let name = name.unwrap_or_else(|| if r.flags & 0x0800 != 0 { String::from_utf8_lossy(raw_name).into_owned() } else { names::decode_legacy(raw_name) });
    let ends_slash = name.ends_with('/') || name.ends_with('\\');
    r.name = norm(&name);
    r.is_dir = ends_slash || (r.ext_attr & 0x10 != 0 && r.usize == 0 && r.made_by >> 8 == 0);
    r.modified = if ntfs != 0 { ntfs } else if unix != 0 { unix } else { dos_to_filetime(r.date, r.time) };
}

/// DOS date and time (local time) -> FILETIME (UTC).
pub(crate) fn dos_to_filetime(date: u16, time: u16) -> u64 {
    if date == 0 {
        return 0;
    }
    let y = 1980 + (date >> 9) as u16;
    let mo = ((date >> 5) & 15).max(1);
    let d = (date & 31).max(1);
    local_to_filetime(y, mo, d, time >> 11, (time >> 5) & 63, (time & 31) * 2)
}

/// A local wall-clock time -> FILETIME (UTC), using the time zone rules of that date.
pub(crate) fn local_to_filetime(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16) -> u64 {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
    let local = SYSTEMTIME { wYear: y, wMonth: mo, wDayOfWeek: 0, wDay: d, wHour: h.min(23), wMinute: mi.min(59), wSecond: s.min(59), wMilliseconds: 0 };
    let mut utc = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    unsafe {
        if TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).is_err() || SystemTimeToFileTime(&utc, &mut ft).is_err() {
            return 0;
        }
    }
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// FILETIME (UTC) -> local (year, month, day, hour, minute, second).
pub(crate) fn filetime_to_local(t: u64) -> Option<(u16, u16, u16, u16, u16, u16)> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut loc = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).ok()?;
    }
    Some((loc.wYear, loc.wMonth, loc.wDay, loc.wHour, loc.wMinute, loc.wSecond))
}

/* ── finding the items ──────────────────────────────────────────────────────────────────────────────────── */

/// Why the central directory could not be used.
enum CdErr {
    /// a part of a spanned zip is missing: the disk number (0-based) the directory wants
    MissingDisk(u32),
    /// no usable directory: scan the local headers
    Broken,
    Io(io::Error),
}

impl From<io::Error> for CdErr {
    fn from(e: io::Error) -> Self {
        CdErr::Io(e)
    }
}

/// The central directory: its records (absolute offsets) and where it starts (the data ends there).
fn read_cd(src: &mut dyn Rs, len: u64, starts: &[u64], opts: &Opts) -> Result<(Vec<Rec>, u64), CdErr> {
    if len < 22 {
        return Err(CdErr::Broken);
    }
    let tail_len = len.min(22 + 0xFFFF + 20 + 56);
    let tail_at = len - tail_len;
    let mut tail = vec![0u8; tail_len as usize];
    src.seek(SeekFrom::Start(tail_at))?;
    src.read_exact(&mut tail)?;
    // the end record: the last signature whose comment fits
    let mut e = None;
    let mut i = tail.len() - 22;
    loop {
        if tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] && i + 22 + le16(&tail, i + 20) as usize <= tail.len() {
            e = Some(i);
            break;
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    let e = e.ok_or(CdErr::Broken)?;
    let eocd_abs = tail_at + e as u64;
    let mut disk_this = le16(&tail, e + 4) as u32;
    let mut disk_cd = le16(&tail, e + 6) as u32;
    let mut n_total = le16(&tail, e + 10) as u64;
    let mut cd_size = le32(&tail, e + 12) as u64;
    let mut cd_off = le32(&tail, e + 16) as u64;
    let mut cd_end = eocd_abs;
    // Zip64 locator right before the end record
    if e >= 20 && tail[e - 20..e - 16] == [0x50, 0x4b, 0x06, 0x07] {
        let z_disk = le32(&tail, e - 16) as usize;
        let z_off = le64(&tail, e - 12);
        let base = if disk_this == 0xFFFF || le32(&tail, e - 4) <= 1 { 0 } else { starts.get(z_disk).copied().unwrap_or(0) };
        let mut z = [0u8; 56];
        let at = base + z_off;
        let real_at = eocd_abs.saturating_sub(20 + 56);
        // trust the locator; fall back to the record right before it (zips with data in front)
        for pos in [at, real_at] {
            if pos + 56 <= len {
                src.seek(SeekFrom::Start(pos))?;
                src.read_exact(&mut z)?;
                if z[0..4] == [0x50, 0x4b, 0x06, 0x06] {
                    disk_this = le32(&z, 16);
                    disk_cd = le32(&z, 20);
                    n_total = le64(&z, 32);
                    cd_size = le64(&z, 40);
                    cd_off = le64(&z, 48);
                    cd_end = pos;
                    break;
                }
            }
        }
    }
    // a spanned zip needs one part per disk
    let spanned = disk_this > 0;
    if spanned && (starts.len() as u64) < disk_this as u64 + 1 {
        let have = starts.len() as u32;
        return Err(CdErr::MissingDisk(if have <= 1 { 0 } else { have - 1 }));
    }
    let disk_start = |d: u32| -> Option<u64> { if spanned { starts.get(d as usize).copied() } else { Some(0) } };
    let cd_abs = disk_start(disk_cd).ok_or(CdErr::Broken)? + cd_off;
    // data in front of the zip (an SFX stub): the directory really sits right before its end record
    let shift = if !spanned && cd_abs + cd_size < cd_end { cd_end - cd_size - cd_abs } else { 0 };
    let cd_abs = cd_abs + shift;
    if cd_abs + cd_size > len || cd_size > 1 << 31 {
        return Err(CdErr::Broken);
    }
    let mut cd = vec![0u8; cd_size as usize];
    src.seek(SeekFrom::Start(cd_abs))?;
    src.read_exact(&mut cd)?;
    let mut recs = Vec::with_capacity(n_total.min(1 << 20) as usize);
    let mut p = 0usize;
    while p + 46 <= cd.len() {
        if le32(&cd, p) != 0x0201_4b50 {
            break;
        }
        if recs.len() % 4096 == 0 && opts.cancelled() {
            return Err(CdErr::Io(io::Error::other("cancelled")));
        }
        let nlen = le16(&cd, p + 28) as usize;
        let xlen = le16(&cd, p + 30) as usize;
        let clen = le16(&cd, p + 32) as usize;
        if p + 46 + nlen + xlen + clen > cd.len() {
            return Err(CdErr::Broken);
        }
        let mut r = Rec {
            made_by: le16(&cd, p + 4),
            need: le16(&cd, p + 6),
            flags: le16(&cd, p + 8),
            method: le16(&cd, p + 10),
            time: le16(&cd, p + 12),
            date: le16(&cd, p + 14),
            crc: le32(&cd, p + 16),
            csize: le32(&cd, p + 20) as u64,
            usize: le32(&cd, p + 24) as u64,
            int_attr: le16(&cd, p + 36),
            ext_attr: le32(&cd, p + 38),
            off: le32(&cd, p + 42) as u64,
            ..Default::default()
        };
        let mut disk = le16(&cd, p + 34) as u32;
        let z64 = [r.usize == 0xFFFF_FFFF, r.csize == 0xFFFF_FFFF, r.off == 0xFFFF_FFFF, disk == 0xFFFF];
        let raw_name = cd[p + 46..p + 46 + nlen].to_vec();
        let extra = cd[p + 46 + nlen..p + 46 + nlen + xlen].to_vec();
        finish_rec(&mut r, &raw_name, &extra, z64, &mut disk);
        r.off = disk_start(disk).ok_or(CdErr::MissingDisk(disk))? + r.off + shift;
        p += 46 + nlen + xlen + clen;
        if !r.name.is_empty() {
            recs.push(r);
        }
    }
    if recs.is_empty() && n_total > 0 {
        return Err(CdErr::Broken);
    }
    // every item must start with a local header; one that does not means the directory does not match the data
    if let Some(r) = recs.first() {
        let mut sig = [0u8; 4];
        src.seek(SeekFrom::Start(r.off))?;
        if src.read_exact(&mut sig).is_err() || sig != [0x50, 0x4b, 0x03, 0x04] {
            return Err(CdErr::Broken);
        }
    }
    Ok((recs, cd_abs))
}

/// Rebuild the item list from the local headers alone (no or broken central directory).
fn scan_local(src: &mut dyn Rs, len: u64, opts: &Opts) -> AResult<Vec<Rec>> {
    let mut recs = vec![];
    let mut pos = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    'outer: while pos + 30 <= len {
        opts.check()?;
        // find the next local header signature from pos
        src.seek(SeekFrom::Start(pos))?;
        let n = read_full(src, &mut buf)?;
        if n < 4 {
            break;
        }
        let Some(i) = find(&buf[..n], b"PK\x03\x04") else {
            pos += (n - 3) as u64;
            continue;
        };
        let hdr = pos + i as u64;
        let mut h = [0u8; 30];
        src.seek(SeekFrom::Start(hdr))?;
        if read_full(src, &mut h)? < 30 {
            break;
        }
        let nlen = le16(&h, 26) as usize;
        let xlen = le16(&h, 28) as usize;
        let mut nx = vec![0u8; nlen + xlen];
        if read_full(src, &mut nx)? < nlen + xlen || nlen == 0 {
            pos = hdr + 4;
            continue;
        }
        let data = hdr + 30 + (nlen + xlen) as u64;
        let mut r = Rec {
            made_by: 20,
            need: le16(&h, 4),
            flags: le16(&h, 6),
            method: le16(&h, 8),
            time: le16(&h, 10),
            date: le16(&h, 12),
            crc: le32(&h, 14),
            csize: le32(&h, 18) as u64,
            usize: le32(&h, 22) as u64,
            off: hdr,
            ..Default::default()
        };
        let z64 = [r.usize == 0xFFFF_FFFF, r.csize == 0xFFFF_FFFF, false, false];
        let mut disk = 0;
        let (raw_name, extra) = nx.split_at(nlen);
        finish_rec(&mut r, raw_name, extra, z64, &mut disk);
        r.off = hdr;
        if r.is_dir {
            r.ext_attr = 0x10;
        }
        // sizes after the data (bit 3): find the data descriptor
        if r.flags & 8 != 0 && r.csize == 0 {
            match find_descriptor(src, data, len, r.method)? {
                Some((crc, cs, us)) => {
                    r.crc = crc;
                    r.csize = cs;
                    r.usize = us;
                }
                None => {
                    pos = data;
                    continue 'outer;
                }
            }
        }
        pos = if data + r.csize <= len { data + r.csize } else { data };
        if !r.name.is_empty() {
            recs.push(r);
        }
    }
    Ok(recs)
}

fn read_full(src: &mut dyn Rs, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match src.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The data descriptor after an item's data that starts at `data`: (crc, packed, unpacked).
/// Looks for the descriptor whose packed size matches its distance from `data`; a Deflate item is decoded to its end
/// when no signed descriptor is found.
fn find_descriptor(src: &mut dyn Rs, data: u64, len: u64, method: u16) -> AResult<Option<(u32, u64, u64)>> {
    let mut pos = data;
    let mut buf = vec![0u8; 1 << 20];
    while pos < len {
        src.seek(SeekFrom::Start(pos))?;
        let n = read_full(src, &mut buf)?;
        if n < 16 {
            break;
        }
        let mut k = 0;
        while k + 16 <= n {
            if buf[k..k + 4] == [0x50, 0x4b, 0x07, 0x08] {
                let at = pos + k as u64;
                let dist = at - data;
                if le32(&buf, k + 8) as u64 == dist {
                    return Ok(Some((le32(&buf, k + 4), dist, le32(&buf, k + 12) as u64)));
                }
                if k + 24 <= n && le64(&buf, k + 8) == dist {
                    return Ok(Some((le32(&buf, k + 4), dist, le64(&buf, k + 16))));
                }
            }
            k += 1;
        }
        pos += (n - 15) as u64;
    }
    // no signed descriptor: decode the Deflate stream to find where it ends, then read the descriptor after it
    if method == 8 {
        src.seek(SeekFrom::Start(data))?;
        let mut d = flate2::Decompress::new(false);
        let mut inb = vec![0u8; 64 * 1024];
        let mut outb = vec![0u8; 256 * 1024];
        let mut crc = flate2::Crc::new();
        loop {
            let n = read_full(src, &mut inb)?;
            if n == 0 {
                return Ok(None);
            }
            let mut used = 0;
            while used < n {
                let before_in = d.total_in();
                let before_out = d.total_out();
                let st = d.decompress(&inb[used..n], &mut outb, flate2::FlushDecompress::None).map_err(|e| Error::Other(e.to_string()));
                let st = match st {
                    Ok(s) => s,
                    Err(_) => return Ok(None),
                };
                crc.update(&outb[..(d.total_out() - before_out) as usize]);
                used += (d.total_in() - before_in) as usize;
                if st == flate2::Status::StreamEnd {
                    return Ok(Some((crc.sum(), d.total_in(), d.total_out())));
                }
                if d.total_in() == before_in && d.total_out() == before_out {
                    break;
                }
            }
        }
    }
    Ok(None)
}

/// A zip as the crate sees it: the item data followed by our rebuilt central directory.
struct Virt {
    data: Box<dyn Rs>,
    data_len: u64,
    tail: Vec<u8>,
    pos: u64,
}

impl Read for Virt {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.data_len {
            let n = ((self.data_len - self.pos) as usize).min(buf.len());
            self.data.seek(SeekFrom::Start(self.pos))?;
            let got = self.data.read(&mut buf[..n])?;
            self.pos += got as u64;
            return Ok(got);
        }
        let at = (self.pos - self.data_len) as usize;
        if at >= self.tail.len() {
            return Ok(0);
        }
        let n = (self.tail.len() - at).min(buf.len());
        buf[..n].copy_from_slice(&self.tail[at..at + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Virt {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let end = self.data_len + self.tail.len() as u64;
        let new = match to {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => end as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// A source that remembers where its reader is, so the `Virt` seeks before each read cost nothing.
struct Lazy<R: Read + Seek> {
    inner: BufReader<R>,
    pos: Option<u64>,
}

impl<R: Read + Seek> Read for Lazy<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf);
        match (&n, self.pos) {
            (Ok(k), Some(p)) => self.pos = Some(p + *k as u64),
            _ => self.pos = None,
        }
        n
    }
}

impl<R: Read + Seek> Seek for Lazy<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if let (SeekFrom::Start(n), Some(p)) = (to, self.pos)
            && n == p
        {
            return Ok(p);
        }
        let r = self.inner.seek(to);
        self.pos = r.as_ref().ok().copied();
        r
    }
}

fn lazy<R: Read + Seek + Send + 'static>(r: R) -> Box<dyn Rs> {
    Box::new(Lazy { inner: BufReader::with_capacity(256 * 1024, r), pos: None })
}

/// An opened zip: its items, its parts, and the clean view for the crate.
struct Opened {
    recs: Vec<Rec>,
    vols: Vec<PathBuf>,
    view: Virt,
}

fn open(path: &Path, opts: &Opts) -> AResult<Opened> {
    if let Some(m) = volumes::gap(path) {
        return Err(Error::MissingVolume(m));
    }
    let vols = volumes::all_volumes(path);
    let (mut src, len, starts): (Box<dyn Rs>, u64, Vec<u64>) = if vols.len() > 1 {
        let c = Chain::open(&vols)?;
        let len = c.len();
        let starts = c.part_starts().to_vec();
        (lazy(c), len, starts)
    } else {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        (lazy(f), len, vec![0])
    };
    let (mut recs, data_len) = match read_cd(&mut *src, len, &starts, opts) {
        Ok(x) => x,
        Err(CdErr::MissingDisk(d)) => {
            // name the missing part: disk d of x.z01.. x.zip
            let zip = vols.last().cloned().unwrap_or_else(|| path.to_path_buf());
            let stem = zip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let missing = if vols.len() <= 1 { format!("{stem}.z01") } else { format!("{stem}.z{:02}", d + 1) };
            return Err(Error::MissingVolume(missing));
        }
        Err(CdErr::Io(e)) if e.kind() == io::ErrorKind::Other && opts.cancelled() => return Err(Error::Cancelled),
        Err(_) => {
            let recs = scan_local(&mut *src, len, opts)?;
            if recs.is_empty() {
                return Err(Error::Unsupported(format!("{}: no readable zip items (the file is damaged)", file_name(path))));
            }
            (recs, len)
        }
    };
    // unique names: the crate keys items by name, and two items with one name would hide one
    let mut seen = std::collections::HashMap::<String, u32>::new();
    for r in recs.iter_mut() {
        let key = r.name.to_lowercase();
        let n = seen.entry(key).or_insert(0);
        *n += 1;
        if *n > 1 {
            let (stem, ext) = match r.name.rfind('.') {
                Some(i) if i > r.name.rfind('/').map_or(0, |j| j + 1) => (r.name[..i].to_string(), r.name[i..].to_string()),
                _ => (r.name.clone(), String::new()),
            };
            r.name = format!("{stem} ({}){ext}", *n);
        }
    }
    let mut tail = vec![];
    for r in &recs {
        r.write_cd(&mut tail);
    }
    let cd_size = tail.len() as u64;
    write_end(&mut tail, recs.len() as u64, data_len, cd_size);
    Ok(Opened { recs, vols, view: Virt { data: src, data_len, tail, pos: 0 } })
}

/// The end of central directory record (Zip64 records too when needed) after a directory of `n` items.
fn write_end(out: &mut Vec<u8>, n: u64, cd_off: u64, cd_size: u64) {
    let z64 = n >= 0xFFFF || cd_off >= 0xFFFF_FFFF || cd_size >= 0xFFFF_FFFF;
    if z64 {
        let z_at = cd_off + cd_size;
        out.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
        out.extend_from_slice(&44u64.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&z_at.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
    }
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let n16 = if z64 { 0xFFFF } else { n as u16 };
    out.extend_from_slice(&n16.to_le_bytes());
    out.extend_from_slice(&n16.to_le_bytes());
    out.extend_from_slice(&(if z64 { 0xFFFF_FFFF } else { cd_size as u32 }).to_le_bytes());
    out.extend_from_slice(&(if z64 { 0xFFFF_FFFF } else { cd_off as u32 }).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
}

/* ── list / extract / create ─────────────────────────────────────────────────────────────────────────────── */

pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let o = open(path, opts)?;
    Ok(Listing { format: Some(Format::Zip), entries: o.recs.iter().map(Rec::entry).collect(), names_encrypted: false, volumes: o.vols, solid: false })
}

type Za = zip::ZipArchive<Box<dyn Rs>>;

fn zerr(e: zip::result::ZipError) -> Error {
    match e {
        zip::result::ZipError::InvalidPassword => Error::WrongPassword,
        zip::result::ZipError::UnsupportedArchive(zip::result::ZipError::PASSWORD_REQUIRED) => Error::NeedPassword,
        zip::result::ZipError::Io(e) => Error::Io(e.to_string()),
        e => Error::Other(e.to_string()),
    }
}

/// The reason text for one item that could not be read.
fn method_name(m: u16) -> String {
    match m {
        0 => "Store".into(),
        8 => "Deflate".into(),
        9 => "Deflate64".into(),
        12 => "BZip2".into(),
        14 => "LZMA".into(),
        93 => "Zstandard".into(),
        95 => "XZ".into(),
        98 => "PPMd".into(),
        99 => "AES".into(),
        m => format!("method {m}"),
    }
}

fn open_item<'a>(za: &'a mut Za, i: usize, pw: Option<&str>) -> Result<zip::read::ZipFile<'a, Box<dyn Rs>>, zip::result::ZipError> {
    match pw {
        Some(p) => za.by_index_decrypt(i, p.as_bytes()),
        None => za.by_index(i),
    }
}

/// Check the password on the smallest encrypted items before writing anything: a header check that fails is a
/// wrong password for sure; one that passes (ZipCrypto passes 1 in 256 wrong passwords) is read to the end and its
/// CRC checked. Returns false when the password is wrong.
fn password_ok(za: &mut Za, recs: &[Rec], wanted: &[usize], pw: &str, opts: &Opts) -> AResult<bool> {
    let mut enc: Vec<usize> = wanted.iter().copied().filter(|&i| recs[i].encrypted() && !recs[i].is_dir).collect();
    enc.sort_by_key(|&i| recs[i].csize);
    let mut tried = 0;
    for &i in enc.iter().take(3) {
        opts.check()?;
        match open_item(za, i, Some(pw)) {
            Err(zip::result::ZipError::InvalidPassword) => return Ok(false),
            Err(_) => continue,
            Ok(mut f) => {
                // a big item: the header check is all we do here (the read below would take long)
                if recs[i].usize > 8 << 20 {
                    return Ok(true);
                }
                tried += 1;
                if io::copy(&mut f, &mut io::sink()).is_ok() {
                    return Ok(true);
                }
            }
        }
    }
    Ok(tried == 0)
}

pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let o = open(path, opts)?;
    let recs = o.recs;
    let mut za: Za = zip::ZipArchive::with_config(zip::read::Config { archive_offset: zip::read::ArchiveOffset::Known(0) }, Box::new(o.view) as Box<dyn Rs>).map_err(zerr)?;
    if za.len() != recs.len() {
        return Err(Error::Other("the zip directory could not be read in full".into()));
    }
    let wanted: Vec<usize> = (0..recs.len()).filter(|&i| pick.wants(&recs[i].name) && pick.rel(&recs[i].name).is_some()).collect();
    let pw = opts.password.as_deref();
    if wanted.iter().any(|&i| recs[i].encrypted() && !recs[i].is_dir) {
        match pw {
            None => return Err(Error::NeedPassword),
            Some(p) => {
                if !password_ok(&mut za, &recs, &wanted, p, opts)? {
                    return Err(Error::WrongPassword);
                }
            }
        }
    }
    let mut report = Report::default();
    let mut prog = Progress { done: 0, total: wanted.iter().map(|&i| recs[i].usize).sum(), current: String::new() };
    let mut enc_ok = 0usize;
    for &i in &wanted {
        opts.check()?;
        let r = &recs[i];
        let Some(rel) = pick.rel(&r.name) else { continue };
        let Some(target) = safe_join(dest, &rel, &mut report.renamed) else { continue };
        if r.is_dir {
            if let Err(e) = std::fs::create_dir_all(&target) {
                report.failed.push((r.name.clone(), e.to_string()));
            }
            continue;
        }
        if let Some(parent) = target.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            report.failed.push((r.name.clone(), e.to_string()));
            continue;
        }
        prog.current = r.name.clone();
        opts.report(&prog);
        let before = prog.done;
        match write_item(&mut za, i, r, &target, pw, opts, &mut prog) {
            Ok(()) => {
                report.written += 1;
                enc_ok += r.encrypted() as usize;
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => {
                // a passing ZipCrypto header with no good item yet is a wrong password, not a damaged item
                if r.encrypted() && enc_ok == 0 && report.written == 0 && matches!(e, Error::WrongPassword) {
                    return Err(Error::WrongPassword);
                }
                prog.done = before + r.usize;
                let why = match e {
                    Error::WrongPassword => "the password does not open this item".to_string(),
                    Error::Other(s) if s.contains("ompression method not supported") || s.contains("nsupported") => {
                        format!("{} compression is not supported", method_name(r.method))
                    }
                    e => e.to_string(),
                };
                report.failed.push((r.name.clone(), why));
            }
        }
    }
    opts.report(&prog);
    if report.written == 0 && !report.failed.is_empty() && report.failed.len() == wanted.iter().filter(|&&i| !recs[i].is_dir).count() {
        let (n, why) = &report.failed[0];
        return Err(Error::Other(format!("nothing could be read ({n}: {why})")));
    }
    Ok(report)
}

/// The temp name an item is written under until it is complete.
fn temp_for(target: &Path) -> PathBuf {
    let n = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    target.with_file_name(format!("{n}.{}.fmpart", std::process::id()))
}

fn write_item(za: &mut Za, i: usize, r: &Rec, target: &Path, pw: Option<&str>, opts: &Opts, prog: &mut Progress) -> AResult<()> {
    let mut f = open_item(za, i, pw).map_err(zerr)?;
    let tmp = temp_for(target);
    let res = (|| -> AResult<()> {
        let mut out = File::create(&tmp)?;
        copy_with_progress(&mut f, &mut out, opts, prog)?;
        out.flush()?;
        drop(out);
        std::fs::rename(&tmp, target)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return res;
    }
    set_modified(target, r.modified);
    Ok(())
}

pub fn create(sources: &[PathBuf], out: &Path, co: &CreateOpts, opts: &Opts) -> AResult<()> {
    use zip::write::{ExtendedFileOptions, FileOptions};
    let items = walk_sources(sources)?;
    let mut sizes = Vec::with_capacity(items.len());
    for (disk, _, is_dir) in &items {
        sizes.push(if *is_dir { 0 } else { std::fs::metadata(disk).map(|m| m.len()).unwrap_or(0) });
    }
    let mut prog = Progress { done: 0, total: sizes.iter().sum(), current: String::new() };
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(out)?;
    let mut zw = zip::ZipWriter::new(BufWriter::with_capacity(1 << 20, file));
    for ((disk, inside, is_dir), size) in items.iter().zip(sizes) {
        opts.check()?;
        let md = std::fs::metadata(disk)?;
        let mtime = md.modified().ok().map(filetime_of).unwrap_or(0);
        let mut o: FileOptions<'_, ExtendedFileOptions> = FileOptions::default();
        o = o.compression_method(if co.level == 0 || *is_dir { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated });
        if co.level > 0 && !*is_dir {
            o = o.compression_level(Some(co.level.min(9) as i64));
        }
        if let Some((y, mo, d, h, mi, s)) = filetime_to_local(mtime)
            && let Ok(dt) = zip::DateTime::from_date_and_time(y.clamp(1980, 2107), mo as u8, d as u8, h as u8, mi as u8, s as u8)
        {
            o = o.last_modified_time(dt);
        }
        if mtime >= 116_444_736_000_000_000 {
            // Unix extended timestamp (UTC, to the second; DOS time alone is local and rounds to 2 s). The NTFS field
            // 0x000A would be finer, but the zip crate refuses to write it without its "unreserved" feature.
            let secs = ((mtime - 116_444_736_000_000_000) / 10_000_000).min(i32::MAX as u64) as i32;
            let mut x = vec![1u8];
            x.extend_from_slice(&secs.to_le_bytes());
            o.add_extra_data(0x5455, x.into_boxed_slice(), false).map_err(|e| Error::Other(e.to_string()))?;
        }
        if *is_dir {
            zw.add_directory(format!("{inside}/"), o).map_err(zerr)?;
            continue;
        }
        o = o.large_file(size >= 0xFFFF_0000);
        let o = match &co.password {
            Some(p) => o.with_aes_encryption(zip::AesMode::Aes256, p),
            None => o,
        };
        zw.start_file(inside.as_str(), o).map_err(zerr)?;
        prog.current = inside.clone();
        let mut src = File::open(disk)?;
        copy_with_progress(&mut src, &mut zw, opts, &mut prog)?;
    }
    let mut w = zw.finish().map_err(zerr)?;
    w.flush()?;
    opts.report(&prog);
    Ok(())
}

/// SystemTime -> FILETIME ticks.
pub(crate) fn filetime_of(t: std::time::SystemTime) -> u64 {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => 116_444_736_000_000_000 + (d.as_nanos() / 100) as u64,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn fx(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/archives/zip").join(name)
    }

    fn out_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fm-zip-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn all(path: &Path, pw: Option<&str>, tag: &str) -> (AResult<Report>, PathBuf) {
        let d = out_dir(tag);
        let r = extract(path, &d, &Pick::all(), &Opts::with_password(pw));
        (r, d)
    }

    fn read(d: &Path, rel: &str) -> String {
        std::fs::read_to_string(d.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    #[test]
    fn methods() {
        for (f, n) in [("store.zip", 0), ("deflate.zip", 8), ("bzip2.zip", 12), ("lzma.zip", 14), ("zstd.zip", 93), ("xz.zip", 95), ("deflate64.zip", 9)] {
            let l = list(&fx(f), &Opts::default()).unwrap();
            assert!(!l.entries.is_empty(), "{f}");
            let (r, d) = all(&fx(f), None, &format!("m{n}"));
            let r = r.unwrap_or_else(|e| panic!("{f}: {e}"));
            assert!(r.failed.is_empty(), "{f}: {:?}", r.failed);
            assert!(read(&d, "hello.txt").starts_with("Hello zip"), "{f}");
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn passwords() {
        for f in ["zipcrypto.zip", "aes128.zip", "aes192.zip", "aes256.zip", "winrar_aes.zip"] {
            let l = list(&fx(f), &Opts::default()).unwrap();
            assert!(l.entries.iter().any(|e| e.encrypted), "{f}");
            assert_eq!(all(&fx(f), None, "nopw").0.unwrap_err(), Error::NeedPassword, "{f}");
            assert_eq!(all(&fx(f), Some("wrong-pass"), "badpw").0.unwrap_err(), Error::WrongPassword, "{f}");
            let (r, d) = all(&fx(f), Some("secret"), "okpw");
            let r = r.unwrap_or_else(|e| panic!("{f}: {e}"));
            assert!(r.failed.is_empty() && r.written >= 1, "{f}: {r:?}");
            assert!(read(&d, "hello.txt").starts_with("Hello zip"), "{f}");
            // nothing half-written stays behind
            assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".fmpart")));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn zip64() {
        let l = list(&fx("zip64.zip"), &Opts::default()).unwrap();
        assert_eq!(l.entries.len(), 2);
        let (r, d) = all(&fx("zip64.zip"), None, "z64");
        assert_eq!(r.unwrap().written, 2);
        assert!(read(&d, "hello.txt").starts_with("Hello zip"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn legacy_names() {
        let l = list(&fx("persian_cp1256.zip"), &Opts::default()).unwrap();
        let names: Vec<_> = l.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(names.contains(&"گزارش مالی.txt"), "{names:?}");
        assert!(names.contains(&"پوشه جدید/عکس.txt"), "{names:?}");
        let l = list(&fx("cp437.zip"), &Opts::default()).unwrap();
        assert!(l.entries.iter().any(|e| e.path == "Café Über.txt"), "{:?}", l.entries);
        let l = list(&fx("unicode_extra.zip"), &Opts::default()).unwrap();
        assert!(l.entries.iter().any(|e| e.path == "سلام.txt"), "{:?}", l.entries);
        let (r, d) = all(&fx("persian_cp1256.zip"), None, "fa");
        assert_eq!(r.unwrap().written, 2);
        assert!(read(&d, "پوشه جدید/عکس.txt").starts_with("Hello zip"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn split_spanned() {
        // spanned zips: x.z01, x.z02 .. x.zip with per-disk offsets (WinRAR's, and a 4-part one); open from any part
        for (set, parts) in [("span", 2), ("span3", 4)] {
            for start in [format!("{set}.zip"), format!("{set}.z01")] {
                let l = super::super::list(&fx(&start), &Opts::default()).unwrap_or_else(|e| panic!("{start}: {e}"));
                assert_eq!(l.volumes.len(), parts, "{start}: {:?}", l.volumes);
                assert_eq!(l.entries.len(), 2);
            }
            let (r, d) = all(&fx(&format!("{set}.zip")), None, set);
            let r = r.unwrap();
            assert!(r.failed.is_empty(), "{:?}", r.failed);
            assert_eq!(std::fs::read(d.join("big.bin")).unwrap().len(), 30_000);
            assert!(read(&d, "hello.txt").starts_with("Hello zip"));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn split_bytes_and_missing() {
        let l = super::super::list(&fx("bytes.zip.002"), &Opts::default()).unwrap();
        assert_eq!(l.volumes.len(), 3);
        let (r, d) = all(&fx("bytes.zip.001"), None, "bytes");
        assert!(r.unwrap().failed.is_empty());
        assert_eq!(std::fs::read(d.join("big.bin")).unwrap().len(), 30_000);
        let _ = std::fs::remove_dir_all(&d);
        // a spanned set with its middle part gone
        assert!(matches!(list(&fx("gap.zip"), &Opts::default()), Err(Error::MissingVolume(m)) if m == "gap.z02"));
    }

    #[test]
    fn damaged() {
        // one item with a bad CRC: the others still come out
        let (r, d) = all(&fx("badcrc.zip"), None, "crc");
        let r = r.unwrap();
        assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
        assert_eq!(r.failed[0].0, "b.txt");
        assert_eq!(r.written, 2);
        assert!(!d.join("b.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
        // no central directory at all (cut off), and items with data descriptors
        for f in ["nocd.zip", "nocd_descriptor.zip"] {
            let l = list(&fx(f), &Opts::default()).unwrap_or_else(|e| panic!("{f}: {e}"));
            assert_eq!(l.entries.len(), 3, "{f}: {:?}", l.entries);
            let (r, d) = all(&fx(f), None, "nocd");
            let r = r.unwrap();
            assert!(r.failed.is_empty() && r.written == 3, "{f}: {r:?}");
            assert!(read(&d, "c.txt").starts_with("third"));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn create_roundtrip() {
        let src = out_dir("csrc");
        std::fs::create_dir_all(src.join("دفتر/sub")).unwrap();
        std::fs::write(src.join("دفتر/نامه.txt"), "سلام ".repeat(1000)).unwrap();
        std::fs::write(src.join("دفتر/sub/b.bin"), vec![7u8; 5000]).unwrap();
        let old = filetime_from_unix(1_500_000_000);
        set_modified(&src.join("دفتر/نامه.txt"), old);
        for (level, pw) in [(0u8, None), (6, None), (9, Some("p@ss"))] {
            let out = src.parent().unwrap().join(format!("fm-zip-out-{level}-{}.zip", std::process::id()));
            let _ = std::fs::remove_file(&out);
            let co = CreateOpts { format: CreateFormat::Zip, level, password: pw.map(str::to_string), encrypt_names: false };
            create(&[src.join("دفتر")], &out, &co, &Opts::default()).unwrap();
            let l = list(&out, &Opts::default()).unwrap();
            let e = l.entries.iter().find(|e| e.path == "دفتر/نامه.txt").unwrap();
            assert_eq!(e.modified, old, "time kept exactly");
            assert_eq!(e.encrypted, pw.is_some());
            if level == 0 {
                assert_eq!(e.packed, e.size);
            } else {
                assert!(e.packed < e.size / 4);
            }
            let (r, d) = all(&out, pw, "cdst");
            assert_eq!(r.unwrap().written, 2);
            assert_eq!(read(&d, "دفتر/نامه.txt"), "سلام ".repeat(1000));
            let md = std::fs::metadata(d.join("دفتر/نامه.txt")).unwrap();
            assert_eq!(filetime_of(md.modified().unwrap()), old);
            // the UTF-8 flag is set on the names (other tools read them right)
            let raw = std::fs::read(&out).unwrap();
            assert_eq!(le16(&raw, 6) & 0x0800, 0x0800);
            if pw.is_some() {
                // the file items use AES (method 99); the folder items carry no data
                let methods: Vec<u16> = raw.windows(4).enumerate().filter(|(_, w)| *w == b"PK").map(|(i, _)| le16(&raw, i + 8)).collect();
                assert!(methods.contains(&99), "AES: {methods:?}");
            }
            let _ = std::fs::remove_file(&out);
            let _ = std::fs::remove_dir_all(&d);
        }
        let _ = std::fs::remove_dir_all(&src);
    }

    /// Writes the AES fixtures with the zip crate's own writer (run once: `cargo test make_aes_fixtures -- --ignored`).
    #[test]
    #[ignore]
    fn make_aes_fixtures() {
        use zip::write::SimpleFileOptions;
        let text = format!("Hello zip! {}", "some text that repeats. ".repeat(40));
        for (name, mode) in [("aes128.zip", zip::AesMode::Aes128), ("aes192.zip", zip::AesMode::Aes192), ("aes256.zip", zip::AesMode::Aes256)] {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let o = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).with_aes_encryption(mode, "secret");
            w.start_file("hello.txt", o).unwrap();
            w.write_all(text.as_bytes()).unwrap();
            let bytes = w.finish().unwrap().into_inner();
            std::fs::write(fx(name), bytes).unwrap();
        }
    }

    /// Speed check (release build): `cargo test --release --lib speed_50mb -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn speed_50mb() {
        let src = out_dir("speed-src");
        // 25 MB random (does not compress) + 25 MB text, in 10 files
        let mut seed = 0x1234_5678_9abc_def0u64;
        for i in 0..5 {
            let mut v = vec![0u8; 5 << 20];
            for c in v.chunks_mut(8) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                c.copy_from_slice(&seed.to_le_bytes()[..c.len()]);
            }
            std::fs::write(src.join(format!("random{i}.bin")), v).unwrap();
            let line = format!("line {i}: the quick brown fox jumps over the lazy dog, {seed}
");
            std::fs::write(src.join(format!("text{i}.txt")), line.repeat((5 << 20) / line.len())).unwrap();
        }
        let out = src.parent().unwrap().join(format!("fm-speed-{}.zip", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let co = CreateOpts { format: CreateFormat::Zip, level: 6, password: None, encrypt_names: false };
        let t = std::time::Instant::now();
        create(&[src.clone()], &out, &co, &Opts::default()).unwrap();
        let t_create = t.elapsed();
        let zsize = std::fs::metadata(&out).unwrap().len();
        let t = std::time::Instant::now();
        let l = list(&out, &Opts::default()).unwrap();
        let t_list = t.elapsed();
        let d = out_dir("speed-dst");
        let t = std::time::Instant::now();
        let r = extract(&out, &d, &Pick::all(), &Opts::default()).unwrap();
        let t_extract = t.elapsed();
        assert_eq!(r.written, 10);
        println!("SPEED zip {:.1} MB ({} items, 50 MB unpacked): create {:?}, list {:?}, extract {:?}", zsize as f64 / 1048576.0, l.entries.len(), t_create, t_list, t_extract);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pick_and_cancel() {
        let d = out_dir("pick");
        let r = extract(&fx("deflate.zip"), &d, &Pick::new(Some(&["dir".to_string()]), "dir"), &Opts::default()).unwrap();
        assert_eq!(r.written, 1);
        assert!(d.join("inner.txt").exists() && !d.join("hello.txt").exists());
        let o = Opts::default();
        o.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(extract(&fx("deflate.zip"), &d, &Pick::all(), &o).unwrap_err(), Error::Cancelled);
        let _ = std::fs::remove_dir_all(&d);
    }
}
