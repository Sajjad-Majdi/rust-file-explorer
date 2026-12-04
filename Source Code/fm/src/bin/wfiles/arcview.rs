//! Inside an archive like a folder (`Loc::Archive`): the archive is listed once and kept (until its size or time
//! changes), a folder inside shows its direct children, and a file opens after a quick extract to a temp folder.
//! The password typed for an archive is kept in memory only (never on disk) while the window runs.
use crate::ficons::kind_of;
use crate::model::Item;
use fmcore::archive::{self, Error, Listing, Opts};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

struct Cached {
    stamp: (u64, Option<SystemTime>),
    listing: Option<Arc<Listing>>,
    password: Option<String>,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, Cached>> {
    static C: OnceLock<Mutex<HashMap<PathBuf, Cached>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stamp(p: &Path) -> (u64, Option<SystemTime>) {
    std::fs::metadata(p).map(|m| (m.len(), m.modified().ok())).unwrap_or((0, None))
}

/// The password that opened this archive (typed earlier in this run of the window).
pub fn password(archive: &Path) -> Option<String> {
    cache().lock().unwrap().get(archive).and_then(|c| c.password.clone())
}

/// Keep a password for this archive (after it opened something).
pub fn set_password(archive: &Path, pw: Option<String>) {
    let mut g = cache().lock().unwrap();
    let st = stamp(archive);
    let e = g.entry(archive.to_path_buf()).or_insert(Cached { stamp: st, listing: None, password: None });
    if pw.is_some() {
        e.password = pw;
    }
}

/// The listing (cached while the file is unchanged). `pw` overrides the kept password.
pub fn listing(archive: &Path, pw: Option<&str>) -> Result<Arc<Listing>, Error> {
    let st = stamp(archive);
    let kept = {
        let g = cache().lock().unwrap();
        match g.get(archive) {
            Some(c) if c.stamp == st && pw.is_none() && c.listing.is_some() => return Ok(c.listing.clone().unwrap()),
            Some(c) => c.password.clone(),
            None => None,
        }
    };
    let use_pw = pw.map(str::to_string).or(kept);
    let l = match archive::list(archive, &Opts::with_password(use_pw.as_deref())) {
        Ok(l) => Arc::new(l),
        Err(e) => {
            // a kept password that does not open it any more (or a wrong one just typed) is dropped
            if matches!(e, Error::WrongPassword | Error::NeedPassword)
                && let Some(c) = cache().lock().unwrap().get_mut(archive)
            {
                c.password = None;
            }
            return Err(e);
        }
    };
    let mut g = cache().lock().unwrap();
    let e = g.entry(archive.to_path_buf()).or_insert(Cached { stamp: st, listing: None, password: None });
    e.stamp = st;
    e.listing = Some(l.clone());
    if use_pw.is_some() && l.names_encrypted {
        e.password = use_pw;
    }
    Ok(l)
}

/// The virtual path shown for an item inside: `archive\inner\name` (never touched on disk).
pub fn virtual_path(archive: &Path, inside: &str) -> PathBuf {
    let mut p = archive.to_path_buf();
    for part in inside.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    p
}

/// Split a virtual path back into (archive, inside path) when `p` lies inside `archive`.
pub fn inside_of(archive: &Path, p: &Path) -> Option<String> {
    let rel = p.strip_prefix(archive).ok()?;
    Some(rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"))
}

/// The direct children of folder `inner` ("" = the top) as list items: folders that only appear as part of a
/// deeper path are shown too.
pub fn children(archive: &Path, inner: &str, pw: Option<&str>) -> Result<Vec<Item>, Error> {
    let l = listing(archive, pw)?;
    let inner = archive::norm(inner);
    let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
    let mut dirs: HashMap<String, u64> = HashMap::new();
    let mut files: Vec<(String, u64, u64)> = vec![];
    for e in &l.entries {
        let p = archive::norm(&e.path);
        let Some(rest) = p.strip_prefix(&prefix) else { continue };
        if rest.is_empty() {
            continue;
        }
        match rest.split_once('/') {
            Some((first, _)) => {
                dirs.entry(first.to_string()).or_insert(0);
            }
            None if e.is_dir => {
                let d = dirs.entry(rest.to_string()).or_insert(0);
                *d = (*d).max(e.modified);
            }
            None => files.push((rest.to_string(), e.size, e.modified)),
        }
    }
    let mut out: Vec<Item> = dirs
        .into_iter()
        .map(|(name, modified)| item(archive, &prefix, name, true, None, modified))
        .collect();
    out.extend(files.into_iter().map(|(name, size, modified)| item(archive, &prefix, name, false, Some(size), modified)));
    Ok(out)
}

fn item(archive: &Path, prefix: &str, name: String, is_dir: bool, size: Option<u64>, modified: u64) -> Item {
    Item {
        kind: kind_of(&name, is_dir),
        path: virtual_path(archive, &format!("{prefix}{name}")),
        name,
        is_dir,
        size,
        modified,
        attrs: if is_dir { 0x10 } else { 0x20 },
        folder: String::new(),
        hl: vec![],
        recycled: None,
        empty: false,
        count: 0,
    }
}

/// Where items opened from inside an archive are put: %TEMP%\RustFileExplorer\open\<archive hash>.
fn temp_dir(archive: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    archive.to_string_lossy().to_lowercase().hash(&mut h);
    stamp(archive).0.hash(&mut h);
    std::env::temp_dir().join("RustFileExplorer").join("open").join(format!("{:016x}", h.finish()))
}

/// Extract one file from inside the archive to the temp folder and return its path on disk (for opening).
pub fn extract_for_open(archive: &Path, inside: &str, pw: Option<&str>) -> Result<PathBuf, Error> {
    let dir = temp_dir(archive);
    let use_pw = pw.map(str::to_string).or_else(|| password(archive));
    let opts = Opts::with_password(use_pw.as_deref());
    let rep = archive::extract(archive, &dir, Some(&[inside.to_string()]), "", &opts)?;
    if let Some((_, why)) = rep.failed.first() {
        return Err(Error::Other(why.clone()));
    }
    if use_pw.is_some() {
        set_password(archive, use_pw);
    }
    let mut renamed = vec![];
    archive::safe_join(&dir, inside, &mut renamed).ok_or_else(|| Error::Other("empty name".into()))
}

/// The message shown for an engine error (Persian for the password ones, as Sajjad asked).
pub fn say(e: &Error) -> String {
    match e {
        Error::WrongPassword => "رمز درست نیست. دوباره امتحان کنید.".into(),
        Error::NeedPassword => "این فایل فشرده رمز دارد.".into(),
        Error::MissingVolume(v) => format!("A part of this archive is missing: {v}"),
        Error::Unsupported(_) => "This file is not an archive the File Explorer can open".into(),
        other => other.to_string(),
    }
}
