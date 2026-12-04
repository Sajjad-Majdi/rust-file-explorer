//! Shortcuts: "Create shortcut" next to an item, and "Add to Start menu" / "Remove from Start menu".
//!
//! A program is on the Start menu when a shortcut to it is in the user's Start menu Programs folder
//! (%APPDATA%\Microsoft\Windows\Start Menu\Programs): it shows under All apps and in Start's search, which is what
//! every installer does. Pinning it to Start's top grid is Windows' own "Pin to Start" verb; Windows lets only some
//! callers use it, so it is tried after the shortcut is made and nothing depends on it.
use crate::util::*;
use std::path::{Path, PathBuf};

/// The current user's Start menu Programs folder.
pub fn programs_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs"))
}

/// The name a Start menu entry gets: a program or shortcut without its extension ("Notepad++"), anything else
/// with it ("report.pdf"), a drive by its letter ("Drive C").
pub fn entry_name(target: &Path) -> String {
    let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        let root = target.to_string_lossy();
        let letter = root.chars().next().filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_uppercase());
        return letter.map(|l| format!("Drive {l}")).unwrap_or_else(|| "Shortcut".into());
    };
    let lower = name.to_lowercase();
    let strip = [".exe", ".lnk", ".url", ".bat", ".cmd", ".msc", ".appref-ms"].iter().find(|e| lower.ends_with(*e) && lower.len() > e.len());
    match strip {
        Some(e) => name[..name.len() - e.len()].to_string(),
        None => name,
    }
}

/// The file name of a new shortcut next to the item, as File Explorer names it: "name - Shortcut.lnk", then
/// "name - Shortcut (2).lnk" ... (`taken` says whether a name is already used in that folder).
pub fn shortcut_file_name(target: &Path, taken: &dyn Fn(&str) -> bool) -> String {
    let base = match target.file_name() {
        Some(n) => format!("{} - Shortcut", n.to_string_lossy()),
        None => format!("{} - Shortcut", entry_name(target)),
    };
    let first = format!("{base}.lnk");
    if !taken(&first) {
        return first;
    }
    (2..).map(|n| format!("{base} ({n}).lnk")).find(|c| !taken(c)).unwrap()
}

/// Make a shortcut (or, for a .lnk / .url, a copy of it) at `lnk`.
fn make(target: &Path, lnk: &Path) -> Res<()> {
    let ext = target.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if (ext == "lnk" || ext == "url") && target.is_file() {
        std::fs::copy(target, lnk).map(|_| ()).map_err(|e| format!("cannot copy {}: {e}", target.display()))
    } else {
        let _c = com();
        crate::info::create_shortcut(lnk, target, "")
    }
}

/// Create "name - Shortcut.lnk" next to `target`; where that folder cannot take it (a drive root, a read-only
/// place) it goes on the desktop, as in File Explorer. Recorded for undo. Returns the new shortcut.
pub fn create_shortcut_next_to(target: &Path) -> Res<PathBuf> {
    let target = abs(target);
    if !crate::journal::exists(&target) {
        return Err(format!("not found: {}", target.display()));
    }
    let mut dirs: Vec<PathBuf> = target.parent().filter(|p| !p.as_os_str().is_empty()).map(|p| vec![p.to_path_buf()]).unwrap_or_default();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        dirs.push(PathBuf::from(home).join("Desktop"));
    }
    let mut last = String::from("no folder to put the shortcut in");
    for dir in dirs {
        let name = shortcut_file_name(&target, &|n| crate::journal::exists(&dir.join(n)));
        let lnk = dir.join(name);
        match make(&target, &lnk) {
            Ok(()) => {
                let mut op = crate::journal::Op::new("shortcut");
                op.created.push(lnk.clone());
                crate::journal::record_quiet(op);
                return Ok(lnk);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The Start menu shortcut this app would make for `target`, when it is there and points at `target`.
pub fn find(target: &Path) -> Option<PathBuf> {
    let dir = programs_dir()?;
    let target = abs(target);
    let ext = target.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    for file in [format!("{}.lnk", entry_name(&target)), format!("{}.url", entry_name(&target))] {
        let p = dir.join(&file);
        if !p.is_file() {
            continue;
        }
        // a copied .lnk / .url is the same file; a new shortcut must point at the target
        if ext == "lnk" || ext == "url" {
            if std::fs::read(&p).ok() == std::fs::read(&target).ok() {
                return Some(p);
            }
            continue;
        }
        let _c = com();
        if crate::info::read_shortcut(&p).is_some_and(|l| path_eq(Path::new(&l.target), &target)) {
            return Some(p);
        }
    }
    None
}

/// Put `target` on the Start menu (All apps and Start's search). Returns the shortcut. When a different entry
/// already has the name, the new one gets "name (2)".
pub fn add(target: &Path) -> Res<PathBuf> {
    let target = abs(target);
    if !crate::journal::exists(&target) {
        return Err(format!("not found: {}", target.display()));
    }
    if let Some(p) = find(&target) {
        return Ok(p);
    }
    let dir = programs_dir().ok_or("the Start menu folder is unknown (APPDATA is not set)")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let ext = target.extension().map(|e| e.to_string_lossy().to_lowercase()).filter(|e| e == "url").unwrap_or_else(|| "lnk".into());
    let name = entry_name(&target);
    let mut lnk = dir.join(format!("{name}.{ext}"));
    if crate::journal::exists(&lnk) {
        lnk = (2..).map(|n| dir.join(format!("{name} ({n}).{ext}"))).find(|p| !crate::journal::exists(p)).unwrap();
    }
    make(&target, &lnk)?;
    let mut op = crate::journal::Op::new("start menu");
    op.created.push(lnk.clone());
    crate::journal::record_quiet(op);
    Ok(lnk)
}

/// Take `target` off the Start menu: deletes the shortcut `add` made (other entries are left alone).
pub fn remove(target: &Path) -> Res<PathBuf> {
    let p = find(target).ok_or_else(|| format!("{} is not on the Start menu", entry_name(target)))?;
    std::fs::remove_file(&p).map_err(|e| format!("cannot remove {}: {e}", p.display()))?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(entry_name(Path::new(r"C:\Apps\Notepad++.exe")), "Notepad++");
        assert_eq!(entry_name(Path::new(r"C:\Apps\Tool.LNK")), "Tool");
        assert_eq!(entry_name(Path::new(r"C:\Docs\report.pdf")), "report.pdf");
        assert_eq!(entry_name(Path::new(r"C:\Games\My Game")), "My Game");
        assert_eq!(entry_name(Path::new(r"D:\")), "Drive D");
        assert_eq!(entry_name(Path::new(r"C:\x\.exe")), ".exe");
    }

    #[test]
    fn shortcut_names_like_explorer() {
        let none = |_: &str| false;
        assert_eq!(shortcut_file_name(Path::new(r"C:\a\app.exe"), &none), "app.exe - Shortcut.lnk");
        let taken = |n: &str| n == "app.exe - Shortcut.lnk" || n == "app.exe - Shortcut (2).lnk";
        assert_eq!(shortcut_file_name(Path::new(r"C:\a\app.exe"), &taken), "app.exe - Shortcut (3).lnk");
        assert_eq!(shortcut_file_name(Path::new(r"E:\"), &none), "Drive E - Shortcut.lnk");
    }
}
