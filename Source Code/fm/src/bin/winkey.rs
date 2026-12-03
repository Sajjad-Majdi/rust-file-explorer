//! RustFileExplorerWinE.exe: makes Win+E open Rust File Explorer.
//!
//! Windows 11 builds from November 2026 (feature 63202390) launch Explorer on Win+E directly and no longer read the
//! per-user `opennewwindow` verb, so the registry way stopped working for every file manager. This tiny resident
//! process (no window, a few MB) watches only the E key with a low-level keyboard hook: plain Win+E is swallowed and
//! RustFileExplorer.exe (next to this file) opens instead. Every other key passes through untouched.
//!
//! It also catches File Explorer windows (Settings > "Catch File Explorer windows", on by default): the taskbar's File
//! Explorer button, Start's File Explorer, apps that run explorer.exe and "Show in folder" open Explorer directly and
//! never ask the folder verbs. A window event hook sees each new File Explorer window, hides it at once, waits until
//! Explorer says what it shows, then closes it and opens the same folder (the item selected) here. Places this app
//! does not show (Control Panel, Network, libraries, phones) are shown again and stay Explorer's; windows this app
//! opened in Explorer on purpose, and windows opened with Shift held, are left alone.
//!
//! Started at sign-in from HKCU\...\Run (written by "Set as default"; "Restore Explorer" removes it and stops it).
//! `--quit` stops a running copy. Only one copy runs.
#![windows_subsystem = "windows"]
#![allow(non_snake_case)]
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("RustFileExplorerWinE");
const WM_LAUNCH: u32 = WM_APP + 1;
const TIMER_CATCH: usize = 1;
const VK_E: u32 = 0x45;
static HWND_MAIN: AtomicIsize = AtomicIsize::new(0);
/// the E key-down was swallowed: its repeats and key-up are swallowed too
static HELD: AtomicBool = AtomicBool::new(false);

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 }
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if k.vkCode == VK_E && k.flags.0 & LLKHF_INJECTED.0 == 0 {
            let msg = wp.0 as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                // plain Win+E only (Win+Shift+E and friends stay Windows' own)
                if (down(VK_LWIN) || down(VK_RWIN)) && !down(VK_SHIFT) && !down(VK_CONTROL) && !down(VK_MENU) {
                    if !HELD.swap(true, Ordering::SeqCst) {
                        // the work runs on the message loop: the hook must return at once
                        let h = HWND(HWND_MAIN.load(Ordering::SeqCst) as *mut _);
                        let _ = unsafe { PostMessageW(Some(h), WM_LAUNCH, WPARAM(0), LPARAM(0)) };
                    }
                    return LRESULT(1);
                }
            } else if HELD.swap(false, Ordering::SeqCst) {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// A key nobody uses (0xE8) between Win down and Win up, so letting go of Win does not open Start.
fn mask_win() {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
}

fn launch() {
    let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("RustFileExplorer.exe"))) else { return };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let e = wide(&exe.to_string_lossy());
    let d = wide(&exe.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    unsafe {
        // the new window may take the foreground (this process just had the key)
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteW(None, w!("open"), PCWSTR(e.as_ptr()), PCWSTR::null(), PCWSTR(d.as_ptr()), SW_SHOWNORMAL);
    }
}

// ------------------------------------------------------------------ catching File Explorer windows

/// A hidden File Explorer window the helper is deciding about.
struct Pending {
    hwnd: isize,
    since: Instant,
    /// when it first showed a place we take: one more look then, so a "Show in folder" selection has landed
    ready: Option<Instant>,
}

/// every File Explorer window seen once (decided about, or open before the helper started)
static KNOWN: Mutex<Option<HashSet<isize>>> = Mutex::new(None);
static NEW: Mutex<Vec<isize>> = Mutex::new(Vec::new());
static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
/// a timer tick is running (Explorer's answers pump messages: a nested tick waits for the next one)
static BUSY: AtomicBool = AtomicBool::new(false);

fn class_is_explorer(h: HWND) -> bool {
    let mut b = [0u16; 32];
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize]) == "CabinetWClass"
}

/// first sight of a window: true once per window
fn first_sight(h: isize) -> bool {
    KNOWN.lock().map(|mut k| k.get_or_insert_with(HashSet::new).insert(h)).unwrap_or(false)
}

unsafe extern "system" fn enum_known(h: HWND, _: LPARAM) -> windows::core::BOOL {
    if class_is_explorer(h) {
        first_sight(h.0 as isize);
    }
    windows::core::BOOL(1)
}

unsafe extern "system" fn on_show(_: HWINEVENTHOOK, _ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    if obj != OBJID_WINDOW.0 || child != 0 || h.is_invalid() {
        return;
    }
    if unsafe { GetAncestor(h, GA_ROOT) } != h || !class_is_explorer(h) || !first_sight(h.0 as isize) {
        return;
    }
    // Shift held: this one stays Explorer's; this app opened it on purpose: the same
    if down(VK_SHIFT) || !fmcore::defaultfm::catch_explorer() || fmcore::explorer::explorer_window_allowed() {
        return;
    }
    // out of sight while Explorer finds out what it shows (it opens on the screen only when it stays Explorer's)
    let _ = unsafe { ShowWindowAsync(h, SW_HIDE) };
    if let Ok(mut n) = NEW.lock() {
        n.push(h.0 as isize);
    }
    let main = HWND(HWND_MAIN.load(Ordering::SeqCst) as *mut _);
    let _ = unsafe { SetTimer(Some(main), TIMER_CATCH, 60, None) };
}

/// Back on the screen, in front: Explorer keeps it.
fn release(h: HWND) {
    unsafe {
        let _ = ShowWindowAsync(h, SW_SHOW);
        SwitchToThisWindow(h, true);
    }
}

/// Close the Explorer window and open the same place here.
fn take(h: HWND, args: &[String]) {
    let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("RustFileExplorer.exe"))) else {
        return release(h);
    };
    // the new window may take the foreground (the masking key makes this process the last one with input)
    mask_win();
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    match std::process::Command::new(&exe).args(args).spawn() {
        Ok(_) => unsafe {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        Err(_) => release(h),
    }
}

/// One look at every hidden window: take it, give it back, or wait (at most 3 s, then Explorer keeps it).
fn catch_tick() {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut list = PENDING.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
    let fresh = NEW.lock().map(|mut n| std::mem::take(&mut *n)).unwrap_or_default();
    list.extend(fresh.into_iter().map(|hwnd| Pending { hwnd, since: Instant::now(), ready: None }));
    let mut keep = vec![];
    for mut p in list {
        let h = HWND(p.hwnd as *mut _);
        if !unsafe { IsWindow(Some(h)) }.as_bool() {
            continue;
        }
        let tabs = fmcore::explorer::window_tabs(p.hwnd);
        match fmcore::explorer::catch_plan(&tabs, |d| std::path::Path::new(d).is_dir()) {
            fmcore::explorer::Catch::Take(args) => match p.ready {
                Some(t) if t.elapsed() >= Duration::from_millis(150) => take(h, &args),
                Some(_) => keep.push(p),
                None => {
                    p.ready = Some(Instant::now());
                    keep.push(p);
                }
            },
            fmcore::explorer::Catch::Leave => release(h),
            fmcore::explorer::Catch::Wait if p.since.elapsed() > Duration::from_secs(3) => release(h),
            fmcore::explorer::Catch::Wait => keep.push(p),
        }
    }
    let left = if let Ok(mut pend) = PENDING.lock() {
        pend.extend(keep);
        pend.len()
    } else {
        0
    };
    let more = left > 0 || NEW.lock().map(|n| !n.is_empty()).unwrap_or(false);
    if !more {
        let main = HWND(HWND_MAIN.load(Ordering::SeqCst) as *mut _);
        let _ = unsafe { KillTimer(Some(main), TIMER_CATCH) };
    }
    BUSY.store(false, Ordering::SeqCst);
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_LAUNCH => {
            mask_win();
            launch();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_CATCH => {
            catch_tick();
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(h) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}

fn main() {
    unsafe {
        let running = FindWindowExW(Some(HWND_MESSAGE), None, CLASS, PCWSTR::null()).ok();
        if std::env::args().any(|a| a == "--quit") {
            if let Some(h) = running {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        if running.is_some() {
            return;
        }
        // at sign-in: folder keys left pointing at a RustFileExplorer.exe that is gone point to the one next to this
        // helper (the app was moved or updated), or put Explorer back when there is none (restore also stops this
        // helper and removes its Run value)
        let me = std::env::current_exe().unwrap_or_default();
        if fmcore::defaultfm::guard_for_helper(&me) {
            return;
        }
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, CLASS, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst.into()), None) else { return };
        HWND_MAIN.store(h.0 as isize, Ordering::SeqCst);
        let Ok(hk) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(inst.into()), 0) else { return };
        // File Explorer windows already open stay as they are; new ones are caught (Explorer's automation objects
        // are COM: this thread is a single-threaded apartment with the message loop below)
        let _com = fmcore::util::com();
        let _ = EnumWindows(Some(enum_known), LPARAM(0));
        let shows = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hk);
        if !shows.is_invalid() {
            let _ = UnhookWinEvent(shows);
        }
    }
}
