//! BitLocker on a drive, as File Explorer offers it: Turn on BitLocker (a drive without it), Unlock (a locked drive),
//! Lock (an unlocked data drive) and Manage BitLocker. The state comes from the shell property Explorer reads for its lock icon
//! (System.Volume.BitLockerProtection), which needs no administrator rights; locking runs Windows' manage-bde
//! with the administrator prompt; unlocking and managing open Windows' own dialogs.
use crate::util::*;
use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, PROPERTYKEY, WAIT_OBJECT_0};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantToBooleanWithDefault, PropVariantToUInt32WithDefault};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};
use windows::core::PCWSTR;

/// System.Volume.BitLockerProtection: what the drive's BitLocker is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bde {
    /// BitLocker can be turned on here but is not (Explorer's "Turn on BitLocker")
    Off,
    /// no BitLocker on this drive (or it cannot have it: network, DVD ...)
    None,
    /// encrypted and open
    On,
    /// encrypted, protection paused
    Suspended,
    /// being encrypted or decrypted
    Changing,
    /// encrypted and locked: nothing can be read until it is unlocked
    Locked,
}

impl Bde {
    /// From the property's number (Explorer's own verbs: 1 On, 2 Off, 3 Suspended, 6 Locked).
    pub fn from_code(n: u32) -> Bde {
        match n {
            1 => Bde::On,
            2 => Bde::Off,
            3 => Bde::Suspended,
            4 | 5 => Bde::Changing,
            6 => Bde::Locked,
            _ => Bde::None,
        }
    }

    /// "Manage BitLocker" fits it (Explorer: On, Encrypting or Suspended).
    pub fn manageable(self) -> bool {
        matches!(self, Bde::On | Bde::Suspended | Bde::Changing)
    }
}

/// "C:\" -> "C:"
fn letter(root: &str) -> String {
    root.trim_end_matches('\\').to_string()
}

/// The drive Windows runs from cannot be locked.
pub fn is_system_drive(root: &str) -> bool {
    let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    letter(root).eq_ignore_ascii_case(sys.trim_end_matches('\\'))
}

/// A shell property of a drive root ("D:\"), by its canonical name.
fn volume_prop(root: &str, prop: &str) -> Option<PROPVARIANT> {
    let _c = com();
    let mut key = PROPERTYKEY::default();
    let name = wide(prop);
    unsafe { PSGetPropertyKeyFromName(PCWSTR(name.as_ptr()), &mut key) }.ok()?;
    let w = wide(root);
    let store = unsafe { SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(PCWSTR(w.as_ptr()), None, GPS_DEFAULT) }.ok()?;
    unsafe { store.GetValue(&key) }.ok()
}

/// The raw property number of a drive root ("D:\"); 0 when the shell has none.
pub fn protection_code(root: &str) -> u32 {
    volume_prop(root, "System.Volume.BitLockerProtection").map(|v| unsafe { PropVariantToUInt32WithDefault(&v, 0) }).unwrap_or(0)
}

/// The BitLocker state of a drive root.
pub fn state(root: &str) -> Bde {
    Bde::from_code(protection_code(root))
}

fn system32(exe: &str) -> PathBuf {
    let win = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    win.join("System32").join(exe)
}

/// Windows' password / recovery key prompt for a locked drive.
pub fn unlock(root: &str) -> Res<()> {
    std::process::Command::new(system32("bdeunlock.exe")).arg(letter(root)).spawn().map(|_| ()).map_err(|e| format!("cannot open the unlock prompt: {e}"))
}

/// This Windows has the BitLocker wizard (Pro, Enterprise, Education; not Home).
pub fn can_turn_on() -> bool {
    system32("BitLockerWizardElev.exe").exists()
}

/// Windows' "Turn on BitLocker" wizard for this drive, as Explorer starts it: the elevated wizard (administrator
/// prompt) where the drive needs it (fixed drives), the plain one otherwise (most USB drives).
pub fn turn_on(root: &str) -> Res<()> {
    let admin = volume_prop(root, "System.Volume.BitLockerRequiresAdmin").map(|v| unsafe { PropVariantToBooleanWithDefault(&v, true) }.as_bool()).unwrap_or(true);
    let exe = system32(if admin { "BitLockerWizardElev.exe" } else { "BitLockerWizard.exe" });
    let _c = com();
    let (verb, file, args) = (wide("open"), wide(exe.as_os_str()), wide(&format!("{}\\ T", letter(root))));
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    match unsafe { ShellExecuteExW(&mut sei) } {
        Ok(()) => Ok(()),
        // 1223 = ERROR_CANCELLED: No on the administrator prompt
        Err(e) if e.code().0 as u32 & 0xFFFF == 1223 => Ok(()),
        Err(e) => Err(win_err("cannot open the BitLocker wizard", &e)),
    }
}

/// Windows' BitLocker page for this drive (Control Panel).
pub fn manage(root: &str) -> Res<()> {
    std::process::Command::new(system32("control.exe"))
        .args(["/name", "Microsoft.BitLockerDriveEncryption", "/page", &format!("?InitialVolume=={}", letter(root))])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot open BitLocker settings: {e}"))
}

/// Locks an open BitLocker data drive (manage-bde -lock, after the administrator prompt). Blocks until done.
/// Ok(false) = the user said No to the prompt.
pub fn lock(root: &str) -> Res<bool> {
    if is_system_drive(root) {
        return Err("The Windows drive cannot be locked.".into());
    }
    let _c = com();
    let (verb, file, args) = (wide("runas"), wide(system32("manage-bde.exe").as_os_str()), wide(&format!("-lock {} -ForceDismount", letter(root))));
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
        // 1223 = ERROR_CANCELLED: No on the administrator prompt
        if e.code().0 as u32 & 0xFFFF == 1223 {
            return Ok(false);
        }
        return Err(win_err("cannot start manage-bde", &e));
    }
    if sei.hProcess.is_invalid() {
        return Ok(true);
    }
    let mut code = 1u32;
    unsafe {
        if WaitForSingleObject(sei.hProcess, INFINITE) == WAIT_OBJECT_0 {
            let _ = GetExitCodeProcess(sei.hProcess, &mut code);
        }
        let _ = CloseHandle(sei.hProcess);
    }
    if code == 0 { Ok(true) } else { Err(format!("{} could not be locked (manage-bde error {code}). Close the files open on it and try again.", letter(root))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_follow_explorers_verbs() {
        assert_eq!(Bde::from_code(1), Bde::On);
        assert_eq!(Bde::from_code(2), Bde::Off);
        assert_eq!(Bde::from_code(0), Bde::None);
        assert_eq!(Bde::from_code(3), Bde::Suspended);
        assert_eq!(Bde::from_code(6), Bde::Locked);
        assert!(Bde::On.manageable() && Bde::Suspended.manageable() && !Bde::Locked.manageable() && !Bde::None.manageable() && !Bde::Off.manageable());
    }

    #[test]
    fn the_windows_drive_is_never_locked() {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        assert!(is_system_drive(&format!("{sys}\\")));
        assert!(lock(&format!("{sys}\\")).is_err());
    }
}
