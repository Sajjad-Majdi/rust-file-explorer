//! Everything's index after a crash. Everything keeps its old data for a drive and follows the drive's USN change
//! journal; when the journal is re-created (after a crash, Dev Drive / ReFS too) it never rescans, so new and removed
//! folders stay wrong until `Everything.exe -reindex`. The window checks the journal id of each fixed NTFS / ReFS
//! drive once at start (a few ioctls, off the UI thread), compares with the ids it saved last time
//! (`journal-ids.json` in the data dir) and, when one changed, asks Everything to rebuild its index once.
//! The first run (nothing saved) only saves. FSCTL_QUERY_USN_JOURNAL needs no elevation and no access right.
use crate::util::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Drive ("E:") -> journal id (decimal text).
pub type Ids = BTreeMap<String, String>;

/// What the start check did.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// no change (or the first run: ids saved, nothing rebuilt)
    Nothing,
    /// these drives' journals changed and Everything was asked to rebuild
    Rebuilt(Vec<String>),
    /// the journals changed but the rebuild could not be asked (Everything not found / not running): tried again next start
    Failed(String),
}

pub fn ids_path() -> PathBuf {
    data_dir().join("journal-ids.json")
}

/// The journal id of a volume ("E:"): None when it has no journal or cannot be opened.
pub fn journal_id(drive: &str) -> Option<u64> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_QUERY_USN_JOURNAL;
    use windows::core::PCWSTR;
    // the drive's ROOT FOLDER ("E:\", opened as a directory), not the volume device: a volume handle opened with no
    // access answers "Incorrect function", and with read access it is denied unelevated. Access 0 is enough here.
    let path = wide(&format!("{}\\", drive.trim_end_matches('\\')));
    unsafe {
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let h = CreateFileW(PCWSTR(path.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(BACKUP_SEMANTICS), None).ok()?;
        // USN_JOURNAL_DATA_V0 / V1 / V2 all start with the 8-byte id
        let mut out = [0u8; 256];
        let mut got = 0u32;
        let ok = DeviceIoControl(h, FSCTL_QUERY_USN_JOURNAL, None, 0, Some(out.as_mut_ptr() as *mut _), out.len() as u32, Some(&mut got), None).is_ok();
        let _ = CloseHandle(h);
        (ok && got >= 8).then(|| u64::from_le_bytes(out[..8].try_into().unwrap()))
    }
}

/// The fixed local drives with NTFS or ReFS ("C:", "E:").
pub fn fixed_drives() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    use windows::core::PCWSTR;
    let mask = unsafe { GetLogicalDrives() };
    let mut v = vec![];
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = wide(&format!("{letter}:\\"));
        unsafe {
            if GetDriveTypeW(PCWSTR(root.as_ptr())) != 3 {
                continue;
            }
            let mut fsn = [0u16; 32];
            if GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut fsn)).is_err() {
                continue;
            }
            let fs = String::from_utf16_lossy(&fsn[..fsn.iter().position(|c| *c == 0).unwrap_or(0)]);
            if fs.eq_ignore_ascii_case("NTFS") || fs.eq_ignore_ascii_case("ReFS") {
                v.push(format!("{letter}:"));
            }
        }
    }
    v
}

/// The journal id of every fixed drive that has one.
pub fn current() -> Ids {
    fixed_drives().into_iter().filter_map(|d| journal_id(&d).map(|id| (d, id.to_string()))).collect()
}

/// Saved ids (None when the file is missing or broken: the first run).
pub fn load(p: &Path) -> Option<Ids> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()?;
    let o = v.as_object()?;
    Some(o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
}

pub fn save(p: &Path, ids: &Ids) {
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(ids).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}

/// The drives whose id differs from the saved one (a drive not saved yet, or gone now, is not a change).
pub fn changed(saved: &Ids, now: &Ids) -> Vec<String> {
    now.iter().filter(|(d, id)| saved.get(*d).is_some_and(|s| s != *id)).map(|(d, _)| d.clone()).collect()
}

/// The start check: compare `now` with the ids saved in `p`; when a journal changed call `rebuild` once. The new ids
/// are saved unless the rebuild failed (then the old ids stay, so the next start asks again). Ids of drives that are
/// not there now stay saved.
pub fn check(p: &Path, now: &Ids, rebuild: impl FnOnce() -> Res<()>) -> Outcome {
    if now.is_empty() {
        return Outcome::Nothing;
    }
    let Some(saved) = load(p) else {
        save(p, now);
        return Outcome::Nothing;
    };
    let diff = changed(&saved, now);
    let mut next = saved.clone();
    next.extend(now.clone());
    if diff.is_empty() {
        if next != saved {
            save(p, &next);
        }
        return Outcome::Nothing;
    }
    match rebuild() {
        Ok(()) => {
            save(p, &next);
            Outcome::Rebuilt(diff)
        }
        Err(e) => {
            // keep the changed drives' old ids; new drives are saved
            for d in &diff {
                if let Some(old) = saved.get(d) {
                    next.insert(d.clone(), old.clone());
                }
            }
            save(p, &next);
            Outcome::Failed(e)
        }
    }
}

/// Ask Everything to rebuild its index: the installed Everything.exe with -reindex, hidden (it hands the request to the
/// running Everything and exits). WFM_EV_DRYRUN=1 (tests) only writes a line to journal-dryrun.log in the data dir.
pub fn rebuild_everything() -> Res<()> {
    if std::env::var_os("WFM_EV_DRYRUN").is_some() {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("journal-dryrun.log")).map_err(|e| e.to_string())?;
        let _ = writeln!(f, "rebuild asked");
        return Ok(());
    }
    if !crate::evipc::available() {
        return Err("Everything is not running".into());
    }
    let exe = everything_exe().ok_or("Everything.exe not found")?;
    use std::os::windows::process::CommandExt;
    let st = std::process::Command::new(&exe).arg("-reindex").creation_flags(0x0800_0000).status().map_err(|e| e.to_string())?;
    if st.success() { Ok(()) } else { Err(format!("Everything -reindex exited with {st}")) }
}

/// Everything.exe: the process that owns the running IPC window, else the usual install folders.
fn everything_exe() -> Option<PathBuf> {
    use windows::Win32::Foundation::{CloseHandle, MAX_PATH};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId};
    use windows::core::{PCWSTR, PWSTR, w};
    unsafe {
        if let Ok(h) = FindWindowW(w!("EVERYTHING_TASKBAR_NOTIFICATION"), PCWSTR::null()) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != 0
                && let Ok(ph) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            {
                let mut buf = vec![0u16; MAX_PATH as usize * 2];
                let mut n = buf.len() as u32;
                let ok = QueryFullProcessImageNameW(ph, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
                let _ = CloseHandle(ph);
                if ok {
                    let p = PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]));
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
    }
    ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(|k| std::env::var_os(k)).map(|d| PathBuf::from(d).join("Everything").join("Everything.exe")).find(|p| p.is_file())
}

/// What the window does at start (call it on a worker thread): the note to show when a rebuild was asked.
pub fn startup() -> Option<String> {
    match check(&ids_path(), &current(), rebuild_everything) {
        Outcome::Rebuilt(_) => Some("Search index was out of date; Everything is rebuilding it".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[(&str, &str)]) -> Ids {
        v.iter().map(|(d, i)| (d.to_string(), i.to_string())).collect()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wfm-evindex-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("journal-ids.json")
    }

    #[test]
    fn changed_only_for_known_drives_with_another_id() {
        let saved = ids(&[("C:", "1"), ("E:", "2")]);
        assert!(changed(&saved, &ids(&[("C:", "1"), ("E:", "2")])).is_empty());
        assert_eq!(changed(&saved, &ids(&[("C:", "1"), ("E:", "9")])), vec!["E:".to_string()]);
        // a new drive and a drive that is gone are no change
        assert!(changed(&saved, &ids(&[("C:", "1"), ("F:", "5")])).is_empty());
    }

    #[test]
    fn first_run_saves_without_rebuilding() {
        let p = tmp("first");
        let now = ids(&[("C:", "1"), ("E:", "2")]);
        let mut asked = 0;
        assert_eq!(check(&p, &now, || { asked += 1; Ok(()) }), Outcome::Nothing);
        assert_eq!(asked, 0);
        assert_eq!(load(&p), Some(now));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn changed_journal_rebuilds_once_and_saves() {
        let p = tmp("changed");
        save(&p, &ids(&[("C:", "1"), ("E:", "2")]));
        let now = ids(&[("C:", "1"), ("E:", "7")]);
        let mut asked = 0;
        assert_eq!(check(&p, &now, || { asked += 1; Ok(()) }), Outcome::Rebuilt(vec!["E:".into()]));
        assert_eq!(asked, 1);
        assert_eq!(load(&p), Some(now.clone()));
        // the next start: same ids, nothing asked
        assert_eq!(check(&p, &now, || { asked += 1; Ok(()) }), Outcome::Nothing);
        assert_eq!(asked, 1);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn failed_rebuild_keeps_the_old_id_so_the_next_start_asks_again() {
        let p = tmp("failed");
        save(&p, &ids(&[("C:", "1"), ("E:", "2")]));
        let now = ids(&[("C:", "1"), ("E:", "7"), ("F:", "3")]);
        assert_eq!(check(&p, &now, || Err("Everything is not running".into())), Outcome::Failed("Everything is not running".into()));
        assert_eq!(load(&p), Some(ids(&[("C:", "1"), ("E:", "2"), ("F:", "3")])));
        let mut asked = 0;
        assert_eq!(check(&p, &now, || { asked += 1; Ok(()) }), Outcome::Rebuilt(vec!["E:".into()]));
        assert_eq!(asked, 1);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn no_journals_does_nothing_and_a_drive_with_none_is_skipped() {
        let p = tmp("none");
        save(&p, &ids(&[("C:", "1")]));
        assert_eq!(check(&p, &Ids::new(), || panic!("no rebuild")), Outcome::Nothing);
        assert_eq!(load(&p), Some(ids(&[("C:", "1")])));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// cargo test journal_ids_live -- --ignored --nocapture: reads the real drives' ids (no elevation needed)
    #[test]
    #[ignore]
    fn journal_ids_live() {
        println!("drives {:?}\nids {:?}", fixed_drives(), current());
        assert!(!current().is_empty());
    }
}
