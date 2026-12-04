//! Multi-part archives: find the first volume from any part, list all parts, and read them as one stream.
//!
//! Naming schemes: RAR new (`x.part1.rar`, `x.part01.rar`, `x.part001.rar`; part 1 may be an `.exe` SFX), RAR old
//! (`x.rar`, `x.r00`..`x.r99`, `x.s00`..), 7z and generic byte splits (`x.7z.001`, `x.zip.001`, any `x.ext.001`),
//! ZIP split (`x.z01`, `x.z02`.. then `x.zip` last; `x.z01` is the first disk and starts with the zip signature).
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How a volume set names its parts.
#[derive(Clone, Debug, PartialEq)]
enum Scheme {
    /// `{stem}.part{N}.rar`, N padded to `width` digits
    RarNew { stem: String, width: usize },
    /// `{stem}.rar`, then `{stem}.r00`, `.r01`, ... `.r99`, `.s00` ...
    RarOld { stem: String },
    /// `{stem}.{N}`, N padded to `width` (3 or more) digits, from 1
    Numbered { stem: String, width: usize },
    /// `{stem}.z01`, `.z02`, ... then `{stem}.zip` last
    ZipSplit { stem: String },
}

fn name_of(p: &Path) -> Option<String> {
    p.file_name().map(|n| n.to_string_lossy().into_owned())
}

fn dir_of(p: &Path) -> PathBuf {
    p.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Split `name` at its last dot: (stem, ext without the dot).
fn split_ext(name: &str) -> Option<(&str, &str)> {
    let i = name.rfind('.')?;
    (i > 0).then(|| (&name[..i], &name[i + 1..]))
}

/// The scheme and the 0-based index of this part within it.
fn parse(path: &Path) -> Option<(Scheme, usize)> {
    let name = name_of(path)?;
    let dir = dir_of(path);
    let (stem, ext) = split_ext(&name)?;
    let lext = ext.to_ascii_lowercase();
    // x.partN.rar / x.partN.exe
    if lext == "rar" || lext == "exe" {
        if let Some((s2, part)) = split_ext(stem) {
            let lp = part.to_ascii_lowercase();
            if let Some(num) = lp.strip_prefix("part")
                && !num.is_empty()
                && num.len() <= 4
                && num.bytes().all(|b| b.is_ascii_digit())
            {
                let n: usize = num.parse().ok()?;
                // an .exe only counts as a volume when it is part 1 (the SFX)
                if n >= 1 && (lext == "rar" || n == 1) {
                    return Some((Scheme::RarNew { stem: s2.to_string(), width: num.len() }, n - 1));
                }
            }
        }
        if lext == "rar" && dir.join(format!("{stem}.r00")).exists() {
            return Some((Scheme::RarOld { stem: stem.to_string() }, 0));
        }
        return None;
    }
    if lext == "zip" {
        return dir.join(format!("{stem}.z01")).exists().then(|| (Scheme::ZipSplit { stem: stem.to_string() }, usize::MAX));
    }
    let b = lext.as_bytes();
    // .zNN: a zip split, unless only a .rar sits next to it (RAR old names run .r00 .. .z99 in theory)
    if b.len() >= 3 && b[0] == b'z' && b[1..].iter().all(u8::is_ascii_digit) {
        let n: usize = lext[1..].parse().ok()?;
        if n == 0 {
            return None;
        }
        if !dir.join(format!("{stem}.zip")).exists() && dir.join(format!("{stem}.rar")).exists() {
            return Some((Scheme::RarOld { stem: stem.to_string() }, 1 + 8 * 100 + n));
        }
        return Some((Scheme::ZipSplit { stem: stem.to_string() }, n - 1));
    }
    // .r00 .. .y99: RAR old
    if b.len() == 3 && (b'r'..=b'y').contains(&b[0]) && b[1].is_ascii_digit() && b[2].is_ascii_digit() {
        let n = (b[0] - b'r') as usize * 100 + lext[1..].parse::<usize>().ok()?;
        return Some((Scheme::RarOld { stem: stem.to_string() }, n + 1));
    }
    // .001, .002 ...: byte splits
    if b.len() >= 3 && b.iter().all(u8::is_ascii_digit) {
        let n: usize = lext.parse().ok()?;
        if n == 0 {
            return None;
        }
        return Some((Scheme::Numbered { stem: stem.to_string(), width: b.len() }, n - 1));
    }
    None
}

/// The file name of part `i` (0-based) of a scheme; for a zip split `usize::MAX` is the final `.zip`.
fn part_name(s: &Scheme, i: usize) -> String {
    match s {
        Scheme::RarNew { stem, width } => format!("{stem}.part{:0width$}.rar", i + 1),
        Scheme::RarOld { stem } => {
            if i == 0 {
                format!("{stem}.rar")
            } else {
                let k = i - 1;
                format!("{stem}.{}{:02}", (b'r' + (k / 100) as u8) as char, k % 100)
            }
        }
        Scheme::Numbered { stem, width } => format!("{stem}.{:0width$}", i + 1),
        Scheme::ZipSplit { stem } => {
            if i == usize::MAX {
                format!("{stem}.zip")
            } else {
                format!("{stem}.z{:02}", i + 1)
            }
        }
    }
}

/// The first volume of a multi-part archive given any part (`x.part3.rar` -> `x.part1.rar`, `x.r02` -> `x.rar`,
/// `x.7z.003` -> `x.7z.001`, `x.z02` or `x.zip` -> `x.z01` (the first disk of a split zip)... ). None when `path` is not a volume name; Some(path) for a first one.
/// The first volume is named even when that file is missing (the reader then reports it).
pub fn first_volume(path: &Path) -> Option<PathBuf> {
    let (scheme, idx) = parse(path)?;
    let dir = dir_of(path);
    // `report.2024` is not part 2024 of a byte split unless `report.0001` is really there
    if matches!(scheme, Scheme::Numbered { .. }) && idx != 0 && !dir.join(part_name(&scheme, 0)).exists() {
        return None;
    }
    let first = match &scheme {
        Scheme::RarNew { stem, width } => {
            let rar = dir.join(part_name(&scheme, 0));
            let exe = dir.join(format!("{stem}.part{:0width$}.exe", 1));
            if !rar.exists() && exe.exists() { exe } else { rar }
        }
        _ => dir.join(part_name(&scheme, 0)),
    };
    // keep the caller's own spelling when it is the first one
    if same_file_name(&first, path) { Some(path.to_path_buf()) } else { Some(first) }
}

fn same_file_name(a: &Path, b: &Path) -> bool {
    a.parent() == b.parent() && name_of(a).map(|s| s.to_lowercase()) == name_of(b).map(|s| s.to_lowercase())
}

/// Every part of the set that starts at `first`, in reading order, stopping at the first missing one.
/// A zip split lists `.z01`, `.z02`.. and then the `.zip` (the disk order). A plain archive gives `[first]`.
pub fn all_volumes(first: &Path) -> Vec<PathBuf> {
    let Some((scheme, _)) = parse(first) else { return vec![first.to_path_buf()] };
    let dir = dir_of(first);
    let mut out = vec![];
    match &scheme {
        Scheme::ZipSplit { .. } => {
            for i in 0.. {
                let p = dir.join(part_name(&scheme, i));
                if !p.exists() {
                    break;
                }
                out.push(p);
            }
            let z = dir.join(part_name(&scheme, usize::MAX));
            if z.exists() {
                out.push(z);
            }
        }
        _ => {
            out.push(first.to_path_buf());
            for i in 1.. {
                let p = dir.join(part_name(&scheme, i));
                if !p.exists() {
                    break;
                }
                out.push(p);
            }
        }
    }
    if out.is_empty() {
        out.push(first.to_path_buf());
    }
    out
}

/// The name of a missing middle part (a later part exists but this one does not), or of a missing first part;
/// None when the set has no gap that names can show (a missing last part is found by the format reader).
pub fn gap(first: &Path) -> Option<String> {
    let (scheme, _) = parse(first)?;
    let dir = dir_of(first);
    let is_zip = matches!(scheme, Scheme::ZipSplit { .. });
    if !is_zip && !first.exists() {
        return name_of(first);
    }
    let found = all_volumes(first).len();
    // zip: .z files found = found - 1 (the .zip); the next .zNN is the candidate gap
    let next = if is_zip { found.saturating_sub(1) } else { found };
    for later in next + 1..next + 4 {
        if dir.join(part_name(&scheme, later)).exists() {
            return Some(part_name(&scheme, next));
        }
    }
    if is_zip && !dir.join(part_name(&scheme, usize::MAX)).exists() {
        return Some(part_name(&scheme, usize::MAX));
    }
    None
}

/// Several files read as one stream (volume parts in order). Read + Seek over the whole; one part is open at a time.
pub struct Chain {
    parts: Vec<PathBuf>,
    /// start offset of each part in the whole stream, plus the total length at the end
    starts: Vec<u64>,
    cur: Option<(usize, File, u64)>,
    pos: u64,
}

impl Chain {
    /// Open the parts (their sizes are read now; the files are opened when reached).
    pub fn open(parts: &[PathBuf]) -> io::Result<Chain> {
        let mut starts = Vec::with_capacity(parts.len() + 1);
        let mut at = 0u64;
        for p in parts {
            starts.push(at);
            at += std::fs::metadata(p)?.len();
        }
        starts.push(at);
        Ok(Chain { parts: parts.to_vec(), starts, cur: None, pos: 0 })
    }

    /// Total length of all parts.
    pub fn len(&self) -> u64 {
        *self.starts.last().unwrap_or(&0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Where each part starts in the whole stream (one item per part).
    pub fn part_starts(&self) -> &[u64] {
        &self.starts[..self.starts.len() - 1]
    }

    /// The parts, in order.
    pub fn parts(&self) -> &[PathBuf] {
        &self.parts
    }

    /// Index of the part holding byte `pos`.
    pub fn part_at(&self, pos: u64) -> usize {
        match self.starts.binary_search(&pos) {
            Ok(i) => i.min(self.parts.len().saturating_sub(1)),
            Err(i) => i.saturating_sub(1),
        }
    }
}

impl Read for Chain {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if buf.is_empty() || self.pos >= self.len() {
                return Ok(0);
            }
            let i = self.part_at(self.pos);
            let end = self.starts[i + 1];
            if end <= self.pos {
                // an empty part
                self.pos = end;
                continue;
            }
            let want_off = self.pos - self.starts[i];
            let reopen = !matches!(&self.cur, Some((j, _, _)) if *j == i);
            if reopen {
                self.cur = Some((i, File::open(&self.parts[i])?, 0));
            }
            let (_, f, off) = self.cur.as_mut().unwrap();
            if *off != want_off {
                f.seek(SeekFrom::Start(want_off))?;
                *off = want_off;
            }
            let n = ((end - self.pos) as usize).min(buf.len());
            let got = f.read(&mut buf[..n])?;
            if got == 0 {
                // the part is shorter than when it was opened
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("{} ended early", self.parts[i].display())));
            }
            *off += got as u64;
            self.pos += got as u64;
            return Ok(got);
        }
    }
}

impl Seek for Chain {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.len() as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fm-vol-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(d: &Path, names: &[&str]) {
        for n in names {
            std::fs::write(d.join(n), n.as_bytes()).unwrap();
        }
    }

    #[test]
    fn rar_new_names() {
        let d = tmp("rarnew");
        touch(&d, &["a.part1.rar", "a.part2.rar", "a.part3.rar", "b.part01.rar", "b.part02.rar", "c.part001.rar", "c.part002.rar"]);
        assert_eq!(first_volume(&d.join("a.part3.rar")), Some(d.join("a.part1.rar")));
        assert_eq!(first_volume(&d.join("a.part1.rar")), Some(d.join("a.part1.rar")));
        assert_eq!(first_volume(&d.join("b.part02.rar")), Some(d.join("b.part01.rar")));
        assert_eq!(first_volume(&d.join("c.part002.rar")), Some(d.join("c.part001.rar")));
        assert_eq!(all_volumes(&d.join("a.part1.rar")).len(), 3);
        assert_eq!(all_volumes(&d.join("b.part01.rar")).len(), 2);
        assert_eq!(all_volumes(&d.join("c.part001.rar")), vec![d.join("c.part001.rar"), d.join("c.part002.rar")]);
        assert_eq!(gap(&d.join("a.part1.rar")), None);
        // a plain .rar with no .r00 is not a volume
        touch(&d, &["plain.rar"]);
        assert_eq!(first_volume(&d.join("plain.rar")), None);
        // a gap in the middle
        touch(&d, &["g.part1.rar", "g.part3.rar"]);
        assert_eq!(gap(&d.join("g.part1.rar")), Some("g.part2.rar".into()));
        // the SFX first part
        touch(&d, &["s.part1.exe", "s.part2.rar"]);
        assert_eq!(first_volume(&d.join("s.part2.rar")), Some(d.join("s.part1.exe")));
        assert_eq!(all_volumes(&d.join("s.part1.exe")).len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rar_old_names() {
        let d = tmp("rarold");
        touch(&d, &["x.rar", "x.r00", "x.r01", "x.r02"]);
        assert_eq!(first_volume(&d.join("x.r02")), Some(d.join("x.rar")));
        assert_eq!(first_volume(&d.join("x.r00")), Some(d.join("x.rar")));
        assert_eq!(first_volume(&d.join("x.rar")), Some(d.join("x.rar")));
        assert_eq!(all_volumes(&d.join("x.rar")), vec![d.join("x.rar"), d.join("x.r00"), d.join("x.r01"), d.join("x.r02")]);
        assert_eq!(part_name(&Scheme::RarOld { stem: "x".into() }, 101), "x.s00");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn numbered_and_zip_split_names() {
        let d = tmp("num");
        touch(&d, &["m.7z.001", "m.7z.002", "m.7z.003", "k.zip.001", "k.zip.002", "z.z01", "z.z02", "z.zip"]);
        assert_eq!(first_volume(&d.join("m.7z.003")), Some(d.join("m.7z.001")));
        assert_eq!(first_volume(&d.join("m.7z.001")), Some(d.join("m.7z.001")));
        assert_eq!(all_volumes(&d.join("m.7z.001")).len(), 3);
        assert_eq!(first_volume(&d.join("k.zip.002")), Some(d.join("k.zip.001")));
        assert_eq!(first_volume(&d.join("z.z02")), Some(d.join("z.z01")));
        assert_eq!(first_volume(&d.join("z.zip")), Some(d.join("z.z01")));
        assert_eq!(first_volume(&d.join("z.z01")), Some(d.join("z.z01")));
        assert_eq!(all_volumes(&d.join("z.z01")), vec![d.join("z.z01"), d.join("z.z02"), d.join("z.zip")]);
        touch(&d, &["solo.zip", "notes.txt"]);
        assert_eq!(first_volume(&d.join("solo.zip")), None);
        assert_eq!(first_volume(&d.join("notes.txt")), None);
        assert_eq!(all_volumes(&d.join("solo.zip")), vec![d.join("solo.zip")]);
        // gaps
        touch(&d, &["h.7z.001", "h.7z.003"]);
        assert_eq!(gap(&d.join("h.7z.001")), Some("h.7z.002".into()));
        touch(&d, &["y.z01", "y.z03", "y.zip"]);
        assert_eq!(gap(&d.join("y.z01")), Some("y.z02".into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn chain_reads_and_seeks() {
        let d = tmp("chain");
        std::fs::write(d.join("p.001"), b"hello ").unwrap();
        std::fs::write(d.join("p.002"), b"").unwrap();
        std::fs::write(d.join("p.003"), b"big world").unwrap();
        let parts = all_volumes(&d.join("p.001"));
        assert_eq!(parts.len(), 3);
        let mut c = Chain::open(&parts).unwrap();
        assert_eq!(c.len(), 15);
        let mut s = String::new();
        c.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello big world");
        c.seek(SeekFrom::Start(4)).unwrap();
        let mut b = [0u8; 5];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"o big");
        c.seek(SeekFrom::End(-5)).unwrap();
        let mut b = [0u8; 5];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"world");
        c.seek(SeekFrom::Current(-11)).unwrap();
        let mut b = [0u8; 3];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"o b");
        drop(c);
        let _ = std::fs::remove_dir_all(&d);
    }
}
