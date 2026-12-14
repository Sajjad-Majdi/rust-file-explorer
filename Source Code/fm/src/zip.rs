//! Compress and extract for the window and `wfm`, on our own archive engine (`crate::archive`): no tar.exe,
//! PowerShell, 7-Zip or WinRAR is ever started for them. Every run records one undo step that removes exactly what
//! it made. The one exception is "Compress to RAR...", which opens WinRAR's own window when WinRAR is installed.
use crate::archive::{self, Error, Opts, Report};
use crate::util::*;
use std::path::{Path, PathBuf};

/// The extract error text that means "ask for the password and try again" (the window shows a password box).
pub const NEED_PASSWORD: &str = "This archive is protected with a password";
/// Same, after a password that did not open it.
pub const WRONG_PASSWORD: &str = "That password does not open this archive";

fn text(e: Error) -> String {
    match e {
        Error::NeedPassword => NEED_PASSWORD.into(),
        Error::WrongPassword => WRONG_PASSWORD.into(),
        other => other.to_string(),
    }
}

/// Pack files and folders into a .zip (Deflate, normal level). Each item goes in under its own name. Fails when
/// `out` exists.
pub fn zip(srcs: &[PathBuf], out: &Path) -> Res<PathBuf> {
    let out = abs(out);
    if srcs.is_empty() {
        return Err("nothing to zip".into());
    }
    let srcs: Vec<PathBuf> = srcs.iter().map(abs).collect();
    for s in &srcs {
        if !s.exists() {
            return Err(format!("not found: {}", s.display()));
        }
        if s.parent().is_none() || s.file_name().is_none() {
            return Err(format!("cannot zip a drive root: {}", s.display()));
        }
    }
    let co = archive::CreateOpts { format: archive::CreateFormat::Zip, level: 6, password: None, encrypt_names: false };
    archive::create(&srcs, &out, &co, &Opts::default()).map_err(text)?;
    record_created("zip", vec![out.clone()]);
    Ok(out)
}

pub fn record_created(kind: &str, paths: Vec<PathBuf>) -> u64 {
    let mut op = crate::journal::Op::new(kind);
    op.created = paths;
    crate::journal::record_quiet(op)
}

/// Extract `archive` into `dir` (made when missing). Existing files with the same names are replaced.
pub fn unzip(archive_path: &Path, dir: &Path) -> Res<PathBuf> {
    let dir = abs(dir);
    let created = !dir.exists();
    let before: std::collections::HashSet<String> = if created { Default::default() } else { crate::list::list_dir(&dir, true)?.into_iter().map(|e| e.name.to_lowercase()).collect() };
    let rep = archive::extract(&abs(archive_path), &dir, None, "", &Opts::default()).map_err(text)?;
    let made = if created {
        vec![dir.clone()]
    } else {
        crate::list::list_dir(&dir, true)?.into_iter().filter(|e| !before.contains(&e.name.to_lowercase())).map(|e| dir.join(&e.name)).collect()
    };
    record_created("unzip", made);
    if let Some((p, why)) = rep.failed.first() {
        return Err(format!("{} item(s) could not be extracted (first: {p}: {why})", rep.failed.len()));
    }
    Ok(dir)
}

/// Extract without ever overwriting anything, for the window's "Extract to" / "Extract here".
pub fn extract_safe(archive_path: &Path, parent: &Path, stem: &str, here: bool) -> Res<(PathBuf, bool)> {
    extract_safe_pw(archive_path, parent, stem, here, None)
}

/// `extract_safe` with the archive's password (`Err(NEED_PASSWORD | WRONG_PASSWORD)`: ask for it and call again).
pub fn extract_safe_pw(archive_path: &Path, parent: &Path, stem: &str, here: bool, pw: Option<&str>) -> Res<(PathBuf, bool)> {
    let (out, moved, rep, _) = extract_engine(archive_path, parent, stem, here, None, "", &Opts::with_password(pw)).map_err(text)?;
    if let Some((p, why)) = rep.failed.first() {
        return Err(format!("extracted to {}, but {} item(s) failed (first: {p}: {why})", out.display(), rep.failed.len()));
    }
    Ok((out, moved))
}

/// Extract with the engine, never overwriting:
/// - "Extract to": into `parent\stem` (`stem (2)` when taken). When the archive holds just one folder named like
///   `stem`, its contents go straight into `parent\stem` (no `stem\stem`).
/// - "Extract here": into a fresh hidden folder first; with no top-level clash in `parent` the items move there,
///   else they stay together in `parent\stem (2)`.
///
/// `select` / `strip`: only those inside items, written from inside folder `strip` down. One undo step removes what
/// this run made. Returns (where it went, true when a new name had to be used, the report, journal id).
pub fn extract_engine(archive_path: &Path, parent: &Path, stem: &str, here: bool, select: Option<&[String]>, strip: &str, opts: &Opts) -> Result<(PathBuf, bool, Report, u64), Error> {
    let archive_path = abs(archive_path);
    let parent = abs(parent);
    let want = parent.join(stem);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() % 1_000_000_000).unwrap_or(0);
    let tmp = parent.join(format!(".rfe-extract-{}-{nanos}", std::process::id()));
    let tmp = if crate::journal::exists(&tmp) { crate::ops::unique_name(&tmp) } else { tmp };
    let rep = archive::extract(&archive_path, &tmp, select, strip, opts).inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&tmp);
    })?;
    copy_mark_of_the_web(&archive_path, &tmp);
    let mut names: Vec<String> = crate::list::list_dir(&tmp, true).map_err(Error::Io)?.into_iter().map(|e| e.name).collect();
    if names.is_empty() {
        let _ = std::fs::remove_dir_all(&tmp);
        let why = rep.failed.first().map(|(p, w)| format!("{p}: {w}")).unwrap_or_else(|| "the archive is empty".into());
        return Err(Error::Other(format!("nothing could be extracted ({why})")));
    }
    let finish = |from: &Path, to: &Path| -> Result<(), Error> { std::fs::rename(from, to).map_err(|e| Error::Io(format!("cannot move {}: {e}", from.display()))) };
    let (out, moved, jid) = if !here {
        // one folder with the archive's own name inside: lift its contents (no "name\name")
        let mut src = tmp.clone();
        if names.len() == 1 && names[0].eq_ignore_ascii_case(stem) && tmp.join(&names[0]).is_dir() {
            src = tmp.join(&names[0]);
        }
        let target = if crate::journal::exists(&want) { crate::ops::unique_name(&want) } else { want.clone() };
        finish(&src, &target)?;
        let _ = std::fs::remove_dir_all(&tmp);
        let jid = record_created("unzip", vec![target.clone()]);
        let moved = target != want;
        (target, moved, jid)
    } else {
        names.sort();
        let clash = names.iter().any(|n| crate::journal::exists(&parent.join(n)));
        if clash {
            let target = crate::ops::unique_name(&want);
            finish(&tmp, &target)?;
            let jid = record_created("unzip", vec![target.clone()]);
            (target, true, jid)
        } else {
            let mut made = vec![];
            for n in &names {
                let to = parent.join(n);
                finish(&tmp.join(n), &to)?;
                made.push(to);
            }
            let _ = std::fs::remove_dir(&tmp);
            let jid = record_created("unzip", made);
            (parent.clone(), false, jid)
        }
    };
    Ok((out, moved, rep, jid))
}

/// An archive downloaded from the internet carries Windows' "Mark of the Web" (the `Zone.Identifier` stream): every
/// file taken out of it gets the same mark, as Windows' own zip folder does (7-Zip and WinRAR leave it off by
/// default, so a program from a downloaded archive runs with no SmartScreen check).
fn copy_mark_of_the_web(archive_path: &Path, dir: &Path) {
    let mut ads = archive_path.as_os_str().to_owned();
    ads.push(":Zone.Identifier");
    let Ok(mark) = std::fs::read(PathBuf::from(&ads)) else { return };
    fn walk(d: &Path, mark: &[u8]) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                walk(&p, mark);
            } else {
                let mut s = p.as_os_str().to_owned();
                s.push(":Zone.Identifier");
                let _ = std::fs::write(PathBuf::from(s), mark);
            }
        }
    }
    walk(dir, &mark);
}

/// Cut an archive into volumes of `size` bytes: `name.7z` -> `name.7z.001`, `name.7z.002` ... (the plain split
/// 7-Zip and our engine both read back from the .001). A file that fits in one volume stays as it is. The parts
/// replace the original; returns them in order.
pub fn split_into_volumes(path: &Path, size: u64) -> Res<Vec<PathBuf>> {
    use std::io::{Read, Write};
    let len = std::fs::metadata(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?.len();
    if size == 0 || len <= size {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut src = std::fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut parts = vec![];
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 1;
    let mut left = len;
    while left > 0 {
        let mut part = path.as_os_str().to_owned();
        part.push(format!(".{n:03}"));
        let part = PathBuf::from(part);
        let mut out = std::fs::File::create(&part).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
        let mut room = size.min(left);
        while room > 0 {
            let want = buf.len().min(room as usize);
            src.read_exact(&mut buf[..want]).map_err(|e| e.to_string())?;
            out.write_all(&buf[..want]).map_err(|e| e.to_string())?;
            room -= want as u64;
            left -= want as u64;
        }
        parts.push(part);
        n += 1;
    }
    drop(src);
    std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    Ok(parts)
}

/// WinRAR.exe when WinRAR is installed (its App Paths entry, else the usual folders).
pub fn winrar_exe() -> Option<PathBuf> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::PCWSTR;
    let key: Vec<u16> = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\WinRAR.exe".encode_utf16().chain([0]).collect();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut buf = vec![0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let ok = unsafe { RegGetValueW(root, PCWSTR(key.as_ptr()), PCWSTR::null(), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) }.is_ok();
        if ok {
            let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            let p = PathBuf::from(String::from_utf16_lossy(&buf[..len]).trim_matches('"'));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .map(|d| PathBuf::from(d).join("WinRAR").join("WinRAR.exe"))
        .find(|p| p.is_file())
}

/// Open WinRAR's own "Archive name and parameters" window for these items (the same command its Explorer menu
/// runs). Many items go in a list file, so the command line never gets too long.
pub fn winrar_add_dialog(paths: &[PathBuf]) -> Res<()> {
    let exe = winrar_exe().ok_or("WinRAR is not installed")?;
    let first = paths.first().ok_or("nothing to compress")?;
    let dir = first.parent().map(Path::to_path_buf).unwrap_or_else(|| first.clone());
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["a", "-ep1", "-scul", "-r0", "-iext", "--", "."]).current_dir(&dir);
    let len: usize = paths.iter().map(|p| p.as_os_str().len() + 3).sum();
    if len < 24_000 {
        cmd.args(paths);
    } else {
        // a UTF-16 list file (-scul), left in %TEMP% for WinRAR to read
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let list = std::env::temp_dir().join(format!("rfe-rar-{}-{nanos}.lst", std::process::id()));
        let text: String = paths.iter().map(|p| format!("{}\r\n", p.display())).collect();
        let bytes: Vec<u8> = [0xFEFFu16].into_iter().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        std::fs::write(&list, bytes).map_err(|e| format!("cannot write the list of files: {e}"))?;
        let mut arg = std::ffi::OsString::from("@");
        arg.push(&list);
        cmd.arg(arg);
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("cannot start WinRAR: {e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn splits_into_numbered_volumes_and_joins_back() {
        let dir = std::env::temp_dir().join(format!("rfe-split-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.7z");
        let data: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&f, &data).unwrap();
        let parts = super::split_into_volumes(&f, 1000).unwrap();
        let names: Vec<String> = parts.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a.7z.001", "a.7z.002", "a.7z.003"]);
        assert!(!f.exists());
        let joined: Vec<u8> = parts.iter().flat_map(|p| std::fs::read(p).unwrap()).collect();
        assert_eq!(joined, data);
        // small enough: left alone
        let g = dir.join("b.zip");
        std::fs::write(&g, b"tiny").unwrap();
        assert_eq!(super::split_into_volumes(&g, 1000).unwrap(), vec![g.clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
