//! ISO 9660 + Joliet read.
//!
//! Names come from Rock Ridge (NM entries, long Unix names) when the disc has them, else Joliet (Unicode), else the
//! plain ISO 9660 names (`;1` version dropped). Multi-extent files (over 4 GB) are joined. UDF is not read: a
//! UDF-only image gives `Error::Unsupported` with that reason (UDF-bridge discs, which most are, read through
//! their ISO 9660 / Joliet tree).
use super::*;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

const SECTOR: u64 = 2048;

#[derive(Clone, Debug)]
struct Item {
    path: String,
    is_dir: bool,
    size: u64,
    modified: u64,
    /// (start byte, length) of each extent, in order
    extents: Vec<(u64, u64)>,
}

/// One directory record.
struct Rec {
    lba: u64,
    len: u64,
    is_dir: bool,
    more: bool,
    modified: u64,
    name: String,
}

fn both32(b: &[u8], i: usize) -> u64 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as u64
}

/// The 7-byte recording time (years since 1900 .. GMT offset in 15-minute steps) -> FILETIME.
fn rec_time(t: &[u8]) -> u64 {
    if t.len() < 7 || t[1] == 0 {
        return 0;
    }
    let days = days_from_civil(1900 + t[0] as i64, t[1] as i64, t[2] as i64);
    let secs = days * 86400 + t[3] as i64 * 3600 + t[4] as i64 * 60 + t[5] as i64 - (t[6] as i8 as i64) * 15 * 60;
    filetime_from_unix(secs)
}

/// Days since 1970-01-01 of a calendar date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The Rock Ridge name in a record's system use area (NM entries, joined), if any.
fn rr_name(su: &[u8]) -> Option<String> {
    let mut i = 0;
    let mut name: Vec<u8> = vec![];
    let mut found = false;
    while i + 4 <= su.len() {
        let len = su[i + 2] as usize;
        if len < 4 || i + len > su.len() {
            break;
        }
        if &su[i..i + 2] == b"NM" && len >= 5 {
            let flags = su[i + 4];
            // CURRENT (.) and PARENT (..) carry no name
            if flags & 6 == 0 {
                name.extend_from_slice(&su[i + 5..i + len]);
                found = true;
            }
        }
        if &su[i..i + 2] == b"ST" {
            break;
        }
        i += len;
    }
    if !found || name.is_empty() {
        return None;
    }
    Some(match String::from_utf8(name.clone()) {
        Ok(s) => s,
        Err(_) => names::decode_legacy(&name),
    })
}

/// Read the records of one directory.
fn read_dir(f: &mut File, lba: u64, len: u64, joliet: bool, rr: bool, skip: usize) -> io::Result<Vec<Rec>> {
    let len = len.min(64 << 20);
    let mut buf = vec![0u8; len as usize];
    f.seek(SeekFrom::Start(lba * SECTOR))?;
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    let mut out = vec![];
    let mut i = 0usize;
    while i < buf.len() {
        let rl = buf[i] as usize;
        if rl == 0 {
            // records never cross a sector: go to the next one
            i = (i / SECTOR as usize + 1) * SECTOR as usize;
            continue;
        }
        if rl < 34 || i + rl > buf.len() {
            break;
        }
        let r = &buf[i..i + rl];
        let nl = r[32] as usize;
        if 33 + nl > rl {
            break;
        }
        let raw = &r[33..33 + nl];
        i += rl;
        // "." and ".."
        if nl == 1 && (raw[0] == 0 || raw[0] == 1) {
            continue;
        }
        let flags = r[25];
        let su_at = 33 + nl + (1 - nl % 2) + skip;
        let mut name = None;
        if rr && su_at < rl {
            name = rr_name(&r[su_at..]);
        }
        let name = name.unwrap_or_else(|| {
            let mut s = if joliet {
                let u: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&u)
            } else {
                match std::str::from_utf8(raw) {
                    Ok(s) => s.to_string(),
                    Err(_) => names::decode_legacy(raw),
                }
            };
            if let Some(k) = s.rfind(';')
                && s[k + 1..].bytes().all(|b| b.is_ascii_digit())
            {
                s.truncate(k);
            }
            if !joliet && s.ends_with('.') && flags & 2 == 0 {
                s.pop();
            }
            s
        });
        out.push(Rec { lba: both32(r, 2), len: both32(r, 10), is_dir: flags & 2 != 0, more: flags & 0x80 != 0, modified: rec_time(&r[18..25]), name });
    }
    Ok(out)
}

/// Every item of the image, with the reason when it cannot be read.
fn scan(path: &Path, opts: &Opts) -> AResult<Vec<Item>> {
    let mut f = File::open(path)?;
    let mut pvd: Option<Vec<u8>> = None;
    let mut joliet: Option<Vec<u8>> = None;
    let mut udf = false;
    for s in 16..64u64 {
        let mut d = vec![0u8; SECTOR as usize];
        f.seek(SeekFrom::Start(s * SECTOR))?;
        if f.read_exact(&mut d).is_err() {
            break;
        }
        match &d[1..6] {
            b"CD001" => match d[0] {
                1 if pvd.is_none() => pvd = Some(d),
                2 if &d[88..90] == b"%/" && matches!(d[90], b'@' | b'C' | b'E') && joliet.is_none() => joliet = Some(d),
                255 => break,
                _ => {}
            },
            b"BEA01" | b"NSR02" | b"NSR03" | b"TEA01" => udf = true,
            _ => {}
        }
    }
    let Some(pvd) = pvd else {
        return Err(Error::Unsupported(if udf {
            format!("{}: a UDF-only disc image (it has no ISO 9660 part; UDF is not read here)", file_name(path))
        } else {
            format!("{}: no ISO 9660 volume found", file_name(path))
        }));
    };
    if u16::from_le_bytes([pvd[128], pvd[129]]) as u64 != SECTOR {
        return Err(Error::Unsupported(format!("{}: block size other than 2048", file_name(path))));
    }
    // Rock Ridge: the root's "." record carries an SP entry (then RR names are read from the plain tree)
    let root = &pvd[156..190];
    let (root_lba, root_len) = (both32(root, 2), both32(root, 10));
    let mut rr = false;
    let mut skip = 0usize;
    {
        let mut b = vec![0u8; SECTOR as usize];
        f.seek(SeekFrom::Start(root_lba * SECTOR))?;
        if f.read_exact(&mut b).is_ok() && b[0] >= 34 {
            let rl = b[0] as usize;
            let su = &b[34..rl];
            if su.len() >= 7 && &su[0..2] == b"SP" && su[4] == 0xBE && su[5] == 0xEF {
                rr = true;
                skip = su[6] as usize;
            }
        }
    }
    let (use_joliet, lba, len) = match (&joliet, rr) {
        (Some(j), false) => (true, both32(&j[156..190], 2), both32(&j[156..190], 10)),
        _ => (false, root_lba, root_len),
    };
    let mut items: Vec<Item> = vec![];
    let mut seen = HashSet::new();
    let mut stack = vec![(lba, len, String::new(), 0u32)];
    while let Some((lba, len, prefix, depth)) = stack.pop() {
        opts.check()?;
        if !seen.insert(lba) || depth > 64 {
            continue;
        }
        let recs = read_dir(&mut f, lba, len, use_joliet, rr, skip)?;
        let mut pending: Option<Item> = None;
        for r in recs {
            if r.name.is_empty() {
                continue;
            }
            let p = if prefix.is_empty() { r.name.clone() } else { format!("{prefix}/{}", r.name) };
            let p = norm(&p);
            if r.is_dir {
                items.push(Item { path: p.clone(), is_dir: true, size: 0, modified: r.modified, extents: vec![] });
                stack.push((r.lba, r.len, p, depth + 1));
                continue;
            }
            let ext = (r.lba * SECTOR, r.len);
            // the parts of a multi-extent file follow each other with the same name
            match pending.as_mut() {
                Some(it) if it.path == p => {
                    it.extents.push(ext);
                    it.size += r.len;
                }
                _ => {
                    if let Some(it) = pending.take() {
                        items.push(it);
                    }
                    pending = Some(Item { path: p, is_dir: false, size: r.len, modified: r.modified, extents: vec![ext] });
                }
            }
            if !r.more
                && let Some(it) = pending.take()
            {
                items.push(it);
            }
        }
        if let Some(it) = pending.take() {
            items.push(it);
        }
    }
    Ok(items)
}

pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let items = scan(path, opts)?;
    let entries = items.into_iter().map(|i| Entry { path: i.path, is_dir: i.is_dir, size: i.size, packed: i.size, modified: i.modified, encrypted: false }).collect();
    Ok(Listing { format: Some(Format::Iso), entries, names_encrypted: false, volumes: vec![path.to_path_buf()], solid: false })
}

pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let items = scan(path, opts)?;
    let mut f = File::open(path)?;
    let flen = f.metadata()?.len();
    let mut report = Report::default();
    let wanted: Vec<&Item> = items.iter().filter(|i| pick.wants(&i.path) && pick.rel(&i.path).is_some()).collect();
    let mut prog = Progress { done: 0, total: wanted.iter().map(|i| i.size).sum(), current: String::new() };
    for it in wanted {
        opts.check()?;
        let Some(rel) = pick.rel(&it.path) else { continue };
        let Some(target) = safe_join(dest, &rel, &mut report.renamed) else { continue };
        if it.is_dir {
            if let Err(e) = std::fs::create_dir_all(&target) {
                report.failed.push((it.path.clone(), e.to_string()));
            }
            continue;
        }
        if let Some(parent) = target.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            report.failed.push((it.path.clone(), e.to_string()));
            continue;
        }
        if it.extents.iter().any(|&(at, n)| at + n > flen) {
            report.failed.push((it.path.clone(), "the image is cut short: this file's data is missing".into()));
            prog.done += it.size;
            continue;
        }
        prog.current = it.path.clone();
        let tmp = target.with_file_name(format!("{}.{}.fmpart", file_name(&target), std::process::id()));
        let res = (|| -> AResult<()> {
            let mut out = io::BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
            for &(at, n) in &it.extents {
                f.seek(SeekFrom::Start(at))?;
                let mut part = (&mut f).take(n);
                copy_with_progress(&mut part, &mut out, opts, &mut prog)?;
            }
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
                report.failed.push((it.path.clone(), e.to_string()));
            }
        }
    }
    opts.report(&prog);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fx(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/archives/iso").join(name)
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fm-iso-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn joliet_from_windows() {
        // made by Windows' own IMAPI2 (ISO 9660 + Joliet)
        let p = fx("joliet.iso");
        assert_eq!(detect(&p), Some(Format::Iso));
        let l = super::super::list(&p, &Opts::default()).unwrap();
        let names: Vec<&str> = l.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(names.contains(&"پوشه/Long File Name with Case.txt"), "{names:?}");
        assert!(names.contains(&"hello.txt"), "{names:?}");
        let d = tmp("j");
        let r = super::super::extract(&p, &d, None, "", &Opts::default()).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        assert!(std::fs::read_to_string(d.join("hello.txt")).unwrap().starts_with("Hello iso"));
        assert!(d.join("پوشه/Long File Name with Case.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rock_ridge_and_multi_extent() {
        let p = fx("rockridge.iso");
        let l = list(&p, &Opts::default()).unwrap();
        let e = l.entries.iter().find(|e| e.path == "docs/a rather long Unix name.txt").unwrap_or_else(|| panic!("{:?}", l.entries));
        assert_eq!(e.size, 11);
        assert_eq!(e.modified, filetime_from_unix(1_500_000_000));
        let joined = l.entries.iter().find(|e| e.path == "joined.bin").unwrap();
        assert_eq!(joined.size, 3000);
        let d = tmp("rr");
        let r = extract(&p, &d, &Pick::all(), &Opts::default()).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        let b = std::fs::read(d.join("joined.bin")).unwrap();
        assert_eq!(b.len(), 3000);
        assert!(b[..2048].iter().all(|&x| x == b'A') && b[2048..].iter().all(|&x| x == b'B'));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn plain_iso9660_names() {
        let l = list(&fx("plain.iso"), &Opts::default()).unwrap();
        let names: Vec<&str> = l.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(names.contains(&"HELLO.TXT"), "{names:?}");
    }

    #[test]
    fn udf_only_is_refused_clearly() {
        match list(&fx("udf.iso"), &Opts::default()) {
            Err(Error::Unsupported(s)) => assert!(s.contains("UDF"), "{s}"),
            r => panic!("{r:?}"),
        }
    }
}
