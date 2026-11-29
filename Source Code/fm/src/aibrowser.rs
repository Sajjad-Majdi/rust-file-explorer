//! A browser that is never shown, for the web chat that sits behind Cloudflare (Le Chat, chat.mistral.ai).
//!
//! A plain HTTP client gets Cloudflare's JS challenge there (403 "Just a moment"), and its clearance cookie is bound
//! to the browser that solved it. So the call runs INSIDE a WebView2 that uses the sign-in window's own profile
//! folder (`ailogin`): the page's own `fetch` carries the cookies, Cloudflare sees a real browser, and nothing
//! secret ever leaves the browser engine (no cookie or token is read, printed or kept by this code).
//!
//! It runs as its own short-lived process (`wfm ai-web mistral`, started with CREATE_NO_WINDOW), so WebView2's
//! DLLs and memory never stay in the file manager's window. The host window is a WS_POPUP tool window that is never
//! shown (no WS_VISIBLE, never ShowWindow) and sits at -32000,-32000; new windows, script dialogs, permission
//! prompts, autofill and password bubbles are all refused.
//!
//! Protocol (one JSON object per line):
//! - stdin  `{"id": n, "js": "<body of an async function>"}` runs the body in the page; `{"quit": true}` ends.
//! - stdout `{"nav": url, "ok": bool, "status": http}` after each top-level navigation,
//!   `{"id": n, "ok": value}` or `{"id": n, "err": "text"}` for each script, `{"error": "text"}` when it cannot start.
//!
//! [`Worker`] is the other end (used by `mistral`): it starts the process, sends scripts and waits for answers
//! with a timeout, and kills the process when it is dropped.
use crate::util::{Res, take_pwstr, wide};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, PWSTR, w};

const WM_JOB: u32 = WM_APP + 7;

#[derive(Default)]
struct St {
    hwnd: HWND,
    ctl: Option<ICoreWebView2Controller>,
    wv: Option<ICoreWebView2>,
    jobs: Arc<Mutex<VecDeque<String>>>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn emit(v: &Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

/// The page script around one job: the body runs as an async function and its value (or error) comes back by
/// postMessage with the job's id.
pub fn wrap(id: u64, body: &str) -> String {
    format!(
        "(()=>{{const __id={id};(async()=>{{{body}\n}})().then(v=>window.chrome.webview.postMessage(JSON.stringify({{id:__id,ok:(v===undefined?null:v)}})),e=>window.chrome.webview.postMessage(JSON.stringify({{id:__id,err:String((e&&e.message)||e)}})));return 1}})()"
    )
}

unsafe extern "system" fn wnd(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_JOB => {
            run_jobs();
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                if let Some(c) = ST.with(|s| s.borrow_mut().ctl.take()) {
                    let _ = c.Close();
                }
                let _ = DestroyWindow(h);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}

fn run_jobs() {
    let (wv, jobs, hwnd) = ST.with(|s| {
        let s = s.borrow();
        (s.wv.clone(), s.jobs.clone(), s.hwnd)
    });
    let Some(wv) = wv else { return };
    loop {
        let Some(line) = jobs.lock().unwrap().pop_front() else { break };
        let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        if v["quit"].as_bool() == Some(true) || v.is_null() && line.trim() == "quit" {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        let id = v["id"].as_u64().unwrap_or(0);
        let Some(body) = v["js"].as_str() else {
            emit(&json!({"id": id, "err": "no script"}));
            continue;
        };
        let js = wide(wrap(id, body));
        let h = ExecuteScriptCompletedHandler::create(Box::new(move |hr, _v: String| {
            if hr.is_err() {
                emit(&json!({"id": id, "err": "the page could not run the script"}));
            }
            Ok(())
        }));
        unsafe {
            if wv.ExecuteScript(PCWSTR(js.as_ptr()), &h).is_err() {
                emit(&json!({"id": id, "err": "the page could not run the script"}));
            }
        }
    }
}

/// Serve scripts in a hidden page of `url` with the WebView2 profile folder `profile` until stdin closes or a
/// quit comes. `init` scripts run at the start of every document (tests and request mapping).
pub fn serve(profile: &Path, url: &str, init: &[String]) -> Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    std::fs::create_dir_all(profile).map_err(|e| e.to_string())?;
    let hwnd = unsafe {
        let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map_err(|e| e.message())?;
        let wc = WNDCLASSW { lpfnWndProc: Some(wnd), hInstance: inst.into(), lpszClassName: w!("WfmAiWeb"), ..Default::default() };
        RegisterClassW(&wc);
        // never shown: no WS_VISIBLE and no ShowWindow anywhere, off every screen, no taskbar button
        CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("WfmAiWeb"), w!("wfm ai-web"), WS_POPUP, -32000, -32000, 1280, 900, None, None, Some(inst.into()), None).map_err(|e| e.message())?
    };
    let jobs: Arc<Mutex<VecDeque<String>>> = Arc::default();
    ST.with(|s| *s.borrow_mut() = St { hwnd, jobs: jobs.clone(), ..Default::default() });
    // stdin -> the job queue; its end closes the page
    {
        let h = hwnd.0 as isize;
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                jobs.lock().unwrap().push_back(line);
                unsafe {
                    let _ = PostMessageW(Some(HWND(h as *mut _)), WM_JOB, WPARAM(0), LPARAM(0));
                }
            }
            jobs.lock().unwrap().push_back("{\"quit\":true}".into());
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_JOB, WPARAM(0), LPARAM(0));
            }
        });
    }
    let url = url.to_string();
    let init: Vec<String> = init.to_vec();
    let env_done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env: Option<ICoreWebView2Environment>| {
        let Some(env) = env.filter(|_| hr.is_ok()) else {
            emit(&json!({"error": "WebView2 could not start"}));
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        };
        let url = url.clone();
        let init = init.clone();
        let ctl_done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, ctl: Option<ICoreWebView2Controller>| {
            let Some(ctl) = ctl.filter(|_| hr.is_ok()) else {
                emit(&json!({"error": "WebView2 could not start"}));
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return Ok(());
            };
            unsafe { setup(hwnd, &ctl, &url, &init) }
        }));
        unsafe {
            if env.CreateCoreWebView2Controller(hwnd, &ctl_done).is_err() {
                emit(&json!({"error": "WebView2 could not start"}));
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        Ok(())
    }));
    if let Err(e) = crate::ailogin::create_env(&profile.to_string_lossy(), &env_done) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err(e);
    }
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

unsafe fn setup(hwnd: HWND, ctl: &ICoreWebView2Controller, url: &str, init: &[String]) -> windows::core::Result<()> {
    unsafe {
        let wv = ctl.CoreWebView2()?;
        let _ = ctl.SetBounds(RECT { left: 0, top: 0, right: 1280, bottom: 900 });
        // the page renders and runs as a normal tab would; its host window itself stays hidden
        let _ = ctl.SetIsVisible(true);
        if let Ok(st) = wv.Settings() {
            let _ = st.SetAreDefaultScriptDialogsEnabled(false);
            let _ = st.SetAreDefaultContextMenusEnabled(false);
            let _ = st.SetAreDevToolsEnabled(false);
            let _ = st.SetIsStatusBarEnabled(false);
            let _ = st.SetIsZoomControlEnabled(false);
            if let Ok(s4) = st.cast::<ICoreWebView2Settings4>() {
                let _ = s4.SetIsGeneralAutofillEnabled(false);
                let _ = s4.SetIsPasswordAutosaveEnabled(false);
            }
        }
        let mut tok = 0i64;
        // no new windows, ever (a link with target=_blank or window.open)
        let _ = wv.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, a: Option<ICoreWebView2NewWindowRequestedEventArgs>| {
                if let Some(a) = a {
                    let _ = a.SetHandled(true);
                }
                Ok(())
            })),
            &mut tok,
        );
        // script dialogs are answered "cancel" without showing
        let _ = wv.add_ScriptDialogOpening(&ScriptDialogOpeningEventHandler::create(Box::new(|_, _| Ok(()))), &mut tok);
        let _ = wv.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, a: Option<ICoreWebView2PermissionRequestedEventArgs>| {
                if let Some(a) = a {
                    let _ = a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
                }
                Ok(())
            })),
            &mut tok,
        );
        let _ = wv.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(|_, a: Option<ICoreWebView2WebMessageReceivedEventArgs>| {
                if let Some(a) = a {
                    let mut p = PWSTR::null();
                    if a.TryGetWebMessageAsString(&mut p).is_ok() {
                        let s = take_pwstr(p);
                        match serde_json::from_str::<Value>(&s) {
                            Ok(v) if v.get("id").is_some() => emit(&v),
                            _ => {}
                        }
                    }
                }
                Ok(())
            })),
            &mut tok,
        );
        let wv_nav = wv.clone();
        let _ = wv.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, a: Option<ICoreWebView2NavigationCompletedEventArgs>| {
                let Some(a) = a else { return Ok(()) };
                let mut ok = windows::core::BOOL(0);
                let _ = a.IsSuccess(&mut ok);
                let mut status = 0i32;
                if let Ok(a2) = a.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                    let _ = a2.HttpStatusCode(&mut status);
                }
                let mut web = COREWEBVIEW2_WEB_ERROR_STATUS(0);
                let _ = a.WebErrorStatus(&mut web);
                let mut src = PWSTR::null();
                let _ = wv_nav.Source(&mut src);
                emit(&json!({"nav": take_pwstr(src), "ok": ok.as_bool(), "status": status, "web_error": web.0}));
                Ok(())
            })),
            &mut tok,
        );
        for js in init {
            let j = wide(js);
            let _ = wv.AddScriptToExecuteOnDocumentCreated(PCWSTR(j.as_ptr()), &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))));
        }
        let u = wide(url);
        wv.Navigate(PCWSTR(u.as_ptr()))?;
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.ctl = Some(ctl.clone());
            s.wv = Some(wv);
        });
        // jobs that came before the page was made
        let _ = PostMessageW(Some(hwnd), WM_JOB, WPARAM(0), LPARAM(0));
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the other end

/// wfm.exe next to this exe (RustFileExplorer.exe and wfm.exe ship side by side); WFM_EXE overrides it (tests).
pub fn wfm_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("WFM_EXE").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let me = std::env::current_exe().ok()?;
    let w = me.with_file_name("wfm.exe");
    w.is_file().then_some(w)
}

/// A running hidden page (`wfm ai-web <site>`), killed when dropped.
pub struct Worker {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    rx: mpsc::Receiver<Value>,
    next: u64,
    pub navs: Vec<Value>,
}

impl Worker {
    pub fn start(args: &[&str]) -> Res<Worker> {
        use std::os::windows::process::CommandExt;
        let exe = wfm_exe().ok_or("wfm.exe is missing next to the app")?;
        let mut child = std::process::Command::new(exe)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .creation_flags(crate::util::CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("the hidden browser could not start: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let out = child.stdout.take().ok_or("no stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Worker { child, stdin, rx, next: 1, navs: vec![] })
    }

    /// Wait for the next navigation report (or the start error).
    pub fn wait_nav(&mut self, timeout: Duration) -> Res<Value> {
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(v) if v.get("nav").is_some() => {
                    self.navs.push(v.clone());
                    return Ok(v);
                }
                Ok(v) if v.get("error").is_some() => return Err(v["error"].as_str().unwrap_or("").to_string()),
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => return Err("the page did not load in time".into()),
                Err(_) => return Err("the hidden browser stopped".into()),
            }
        }
    }

    /// Run `body` (an async function body) in the page and wait for its value.
    pub fn eval(&mut self, body: &str, timeout: Duration) -> Res<Value> {
        self.eval_until(body, timeout, &|| false)
    }

    /// `eval` that stops waiting when `cancelled` says so (the page finishes its work on its own; its late answer
    /// is ignored by the next call, which waits for its own id).
    pub fn eval_until(&mut self, body: &str, timeout: Duration, cancelled: &dyn Fn() -> bool) -> Res<Value> {
        let id = self.next;
        self.next += 1;
        let line = json!({"id": id, "js": body}).to_string();
        writeln!(self.stdin, "{line}").and_then(|_| self.stdin.flush()).map_err(|_| "the hidden browser stopped".to_string())?;
        let end = Instant::now() + timeout;
        loop {
            if cancelled() {
                return Err(crate::ai::CANCELLED.into());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("timed out".into());
            }
            match self.rx.recv_timeout(left.min(Duration::from_millis(100))) {
                Ok(v) if v["id"].as_u64() == Some(id) => {
                    return match v.get("err").and_then(|e| e.as_str()) {
                        Some(e) => Err(e.to_string()),
                        None => Ok(v["ok"].clone()),
                    };
                }
                Ok(v) if v.get("nav").is_some() => self.navs.push(v),
                Ok(v) if v.get("error").is_some() => return Err(v["error"].as_str().unwrap_or("").to_string()),
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err("the hidden browser stopped".into()),
            }
        }
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Close the page and wait a moment for the process to end (killed after that).
    pub fn quit(mut self) {
        let _ = writeln!(self.stdin, "{{\"quit\":true}}");
        let _ = self.stdin.flush();
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if !self.alive() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.alive() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn job_wrapper_posts_id_and_value() {
        let s = wrap(7, "return 1+1");
        assert!(s.contains("const __id=7"));
        assert!(s.contains("return 1+1\n"));
        assert!(s.contains("postMessage(JSON.stringify({id:__id,ok:"));
        assert!(s.contains("err:String("));
    }
}
