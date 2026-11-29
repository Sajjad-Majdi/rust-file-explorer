//! (Ported from the Rust Taskbar's core/src/ailogin.rs.)
//! The sign-in window for AI Search ("Sign in with DeepSeek" and "Sign in with Mistral" in Settings): a small window
//! of our own with WebView2 showing the site's own sign-in page (email and password, or Google; the user solves any
//! captcha). When the sign-in is done the session is kept DPAPI-encrypted (`aiweb`) and the window closes:
//! DeepSeek = localStorage `userToken` (read with ExecuteScript), Le Chat = its cookies, HttpOnly ones too (the
//! WebView2 cookie manager). Each site has its own WebView2 profile folder in the data folder.
//!
//! Started only by the user (Settings runs `wfm ai-login deepseek|mistral` as its own process); tests use
//! `wfm ai-login selftest` on a hidden desktop, with a local page instead of the real site.
//!
//! WebView2 loader: `WebView2Loader.dll` next to the exe when it is there, else the installed Evergreen runtime's
//! own entry (EmbeddedBrowserWebView.dll), so wfm.exe never needs the loader DLL to start.
use crate::aiweb::{self, Provider};
use crate::util::{Res, data_dir, take_pwstr, wide};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HRESULT, Interface, PCWSTR, PWSTR, w};

const T_CHECK: usize = 1;

#[derive(Default)]
struct St {
    p: Option<Provider>,
    map: bool,
    test_dir: Option<PathBuf>,
    hwnd: HWND,
    ctl: Option<ICoreWebView2Controller>,
    wv: Option<ICoreWebView2>,
    result: Option<Value>,
    loader: &'static str,
    busy: bool,
    t0: Option<std::time::Instant>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn finish(v: Value) {
    let h = ST.with(|s| {
        let mut s = s.borrow_mut();
        if s.result.is_none() {
            s.result = Some(v);
        }
        s.hwnd
    });
    unsafe {
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// The WebView2 profile folder of a site (its cookies and storage stay here).
fn profile_dir(p: Provider) -> PathBuf {
    data_dir().join(format!("webview-{}", p.id()))
}

/// Sign out: the kept session and the site's WebView2 profile (its cookies) go.
pub fn forget(p: Provider) -> Res<()> {
    aiweb::sign_out(p)?;
    let d = profile_dir(p);
    if d.is_dir() {
        std::fs::remove_dir_all(&d).map_err(|e| format!("the sign-in window's data is in use: {e}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// the loader

type CreateFn = unsafe extern "system" fn(PCWSTR, PCWSTR, *mut c_void, *mut c_void) -> HRESULT;
type InternalFn = unsafe extern "system" fn(i32, i32, PCWSTR, *mut c_void, *mut c_void) -> HRESULT;

/// The newest installed runtime's EmbeddedBrowserWebView.dll (machine-wide, then per-user).
fn runtime_dll() -> Option<PathBuf> {
    let roots = [std::env::var("ProgramFiles(x86)").map(|p| PathBuf::from(p).join(r"Microsoft\EdgeWebView\Application")).ok(), std::env::var("LOCALAPPDATA").map(|p| PathBuf::from(p).join(r"Microsoft\EdgeWebView\Application")).ok()];
    let ver = |n: &str| n.split('.').map(|x| x.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    for root in roots.into_iter().flatten() {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let dll = e.path().join(r"EBWebView\x64\EmbeddedBrowserWebView.dll");
            if name.chars().next().is_some_and(|c| c.is_ascii_digit()) && dll.is_file() && best.as_ref().is_none_or(|b| ver(&name) > b.0) {
                best = Some((ver(&name), dll));
            }
        }
    }
    best.map(|b| b.1)
}

/// Start making the environment; `handler` gets it. Returns which loader was used.
fn create_env(user_dir: &str, handler: &ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler) -> Res<&'static str> {
    let ud = wide(user_dir);
    unsafe {
        let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("WebView2Loader.dll")));
        if let Some(dll) = exe_dir.filter(|d| d.is_file()) {
            let wd = wide(&dll);
            if let Ok(m) = LoadLibraryW(PCWSTR(wd.as_ptr())) {
                if let Some(f) = GetProcAddress(m, windows::core::s!("CreateCoreWebView2EnvironmentWithOptions")) {
                    let f: CreateFn = std::mem::transmute(f);
                    f(PCWSTR::null(), PCWSTR(ud.as_ptr()), std::ptr::null_mut(), handler.as_raw()).ok().map_err(|e| e.message())?;
                    return Ok("WebView2Loader.dll");
                }
            }
        }
        let dll = runtime_dll().ok_or("WebView2 is not installed (Microsoft Edge WebView2 Runtime)")?;
        let wd = wide(&dll);
        let m = LoadLibraryW(PCWSTR(wd.as_ptr())).map_err(|e| format!("WebView2 runtime: {}", e.message()))?;
        let f = GetProcAddress(m, windows::core::s!("CreateWebViewEnvironmentWithOptionsInternal")).ok_or("WebView2 runtime: no entry point")?;
        let f: InternalFn = std::mem::transmute(f);
        // runtime type 1 = an installed (Evergreen) runtime; 0 as a second try
        let mut last = HRESULT(0);
        for kind in [1, 0] {
            last = f(1, kind, PCWSTR(ud.as_ptr()), std::ptr::null_mut(), handler.as_raw());
            if last.is_ok() {
                return Ok("runtime");
            }
        }
        Err(format!("WebView2 could not start ({:#x})", last.0))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the window

unsafe extern "system" fn wnd(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_SIZE => {
            if let Some(c) = ST.with(|s| s.borrow().ctl.clone()) {
                let mut r = RECT::default();
                unsafe {
                    let _ = GetClientRect(h, &mut r);
                    let _ = c.SetBounds(r);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == T_CHECK => {
            check();
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = KillTimer(Some(h), T_CHECK);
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

/// localStorage.getItem(key) of the page, to `then` (as ExecuteScript's JSON text).
fn read_storage(wv: &ICoreWebView2, key: &str, then: impl FnOnce(String) + 'static) {
    let js = wide(&format!("localStorage.getItem('{key}')"));
    let h = ExecuteScriptCompletedHandler::create(Box::new(move |hr, v: String| {
        ST.with(|s| s.borrow_mut().busy = false);
        if hr.is_ok() {
            then(v);
        }
        Ok(())
    }));
    ST.with(|s| s.borrow_mut().busy = true);
    unsafe {
        if wv.ExecuteScript(PCWSTR(js.as_ptr()), &h).is_err() {
            ST.with(|s| s.borrow_mut().busy = false);
        }
    }
}

/// The cookies of `uri` as (name, value), HttpOnly ones too, to `then`.
fn read_cookies(wv: &ICoreWebView2, uri: &str, then: impl FnOnce(Vec<(String, String)>) + 'static) {
    let Ok(cm) = wv.cast::<ICoreWebView2_2>().and_then(|w2| unsafe { w2.CookieManager() }) else { return };
    let h = GetCookiesCompletedHandler::create(Box::new(move |hr, list: Option<ICoreWebView2CookieList>| {
        ST.with(|s| s.borrow_mut().busy = false);
        let mut out = vec![];
        if let (true, Some(l)) = (hr.is_ok(), list) {
            unsafe {
                let mut n = 0u32;
                let _ = l.Count(&mut n);
                for i in 0..n {
                    let Ok(c) = l.GetValueAtIndex(i) else { continue };
                    let (mut a, mut b) = (PWSTR::null(), PWSTR::null());
                    if c.Name(&mut a).is_ok() && c.Value(&mut b).is_ok() {
                        out.push((take_pwstr(a), take_pwstr(b)));
                    }
                }
            }
        }
        then(out);
        Ok(())
    }));
    let wu = wide(uri);
    ST.with(|s| s.borrow_mut().busy = true);
    unsafe {
        if cm.GetCookies(PCWSTR(wu.as_ptr()), &h).is_err() {
            ST.with(|s| s.borrow_mut().busy = false);
        }
    }
}

/// Every second: is the sign-in done?
fn check() {
    let (wv, p, map, test, busy, t0) = ST.with(|s| {
        let s = s.borrow();
        (s.wv.clone(), s.p, s.map, s.test_dir.clone(), s.busy, s.t0)
    });
    let Some(wv) = wv else { return };
    if busy {
        return;
    }
    if test.is_some() {
        if t0.is_some_and(|t| t.elapsed().as_secs() > 40) {
            finish(json!({"error": "self-test: the page did not answer in 40 s"}));
            return;
        }
        let wv2 = wv.clone();
        read_storage(&wv, "userToken", move |raw| {
            let Some(tok) = aiweb::token_from_storage(&raw) else { return };
            read_cookies(&wv2, "https://wfm.test", move |cookies| {
                let loader = ST.with(|s| s.borrow().loader);
                finish(json!({"ok": tok == "wfm-selftest-token-0123456789", "token_read": true, "cookies": cookies.iter().map(|c| c.0.clone()).collect::<Vec<_>>(), "httponly_cookie": cookies.iter().any(|c| c.0 == "wfm_http_only"), "loader": loader}));
            });
        });
        return;
    }
    match p {
        Some(Provider::DeepSeek) => read_storage(&wv, "userToken", |raw| {
            if let Some(tok) = aiweb::token_from_storage(&raw) {
                match aiweb::save_session(Provider::DeepSeek, &tok) {
                    Ok(()) => finish(json!({"signed_in": "deepseek"})),
                    Err(e) => finish(json!({"error": e})),
                }
            }
        }),
        Some(Provider::Mistral) => {
            let wv2 = wv.clone();
            read_cookies(&wv, "https://chat.mistral.ai", move |cookies| {
                if !cookies.iter().any(|c| c.0.starts_with("ory_session")) {
                    return;
                }
                let header = cookies.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ");
                if let Err(e) = aiweb::save_session(Provider::Mistral, &header) {
                    finish(json!({"error": e}));
                    return;
                }
                if !map {
                    finish(json!({"signed_in": "mistral"}));
                    return;
                }
                // mapping: wait for one message sent by the user in this window
                read_storage(&wv2, "wfmMap", |raw| {
                    let inner = serde_json::from_str::<Value>(&raw).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                    if inner.contains("/api/") {
                        match aiweb::save_mistral_map(&inner) {
                            Ok(()) => finish(json!({"signed_in": "mistral", "mapped": true})),
                            Err(e) => finish(json!({"error": e})),
                        }
                    }
                });
            });
        }
        None => {}
    }
}

/// Records Le Chat's API requests (address, method, header names, body) while mapping; secrets are not kept.
const MAP_JS: &str = r#"(()=>{const of=window.fetch;window.fetch=async function(i,o){try{const u=(typeof i==='string')?i:((i&&i.url)||'');const m=((o&&o.method)||(i&&i.method)||'GET').toUpperCase();if(m==='POST'&&u.indexOf('/api/')>=0){const h={};const hh=(o&&o.headers)||{};const put=(k,v)=>{const l=k.toLowerCase();h[k]=(l==='authorization'||l==='cookie'||l.indexOf('token')>=0)?'<secret>':v};if(hh instanceof Headers){hh.forEach((v,k)=>put(k,v))}else{for(const k in hh)put(k,hh[k])}const b=(o&&typeof o.body==='string')?o.body.slice(0,6000):'';const a=JSON.parse(localStorage.getItem('wfmMap')||'[]');a.push({url:u,method:m,headers:h,body:b});localStorage.setItem('wfmMap',JSON.stringify(a.slice(-8)))}}catch(e){}return of.apply(this,arguments)}})();"#;

const TEST_PAGE: &str = r#"<!doctype html><meta charset="utf-8"><title>wfm self-test</title><body>self-test<script>
localStorage.setItem('userToken', JSON.stringify({value:'wfm-selftest-token-0123456789', __version:'0'}));
document.cookie='wfm_plain=1; path=/; secure';
</script>"#;

/// Show the sign-in window of `p` (None + `test_dir` = the self-test page) and wait until it closes. The result:
/// {"signed_in": ...}, {"cancelled": true} or {"error": ...}.
pub fn run(p: Option<Provider>, map: bool, test_dir: Option<PathBuf>) -> Res<Value> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let user_dir = match (&test_dir, p) {
        (Some(d), _) => d.join("webview"),
        (None, Some(p)) => profile_dir(p),
        (None, None) => return Err("which site?".into()),
    };
    std::fs::create_dir_all(&user_dir).map_err(|e| e.to_string())?;
    if let Some(d) = &test_dir {
        std::fs::write(d.join("index.html"), TEST_PAGE).map_err(|e| e.to_string())?;
    }
    let title = match p {
        Some(Provider::DeepSeek) => "Sign in with DeepSeek",
        Some(Provider::Mistral) => "Sign in with Mistral",
        None => "wfm self-test",
    };
    let hwnd = unsafe {
        let inst = GetModuleHandleW(None).map_err(|e| e.message())?;
        let wc = WNDCLASSW { lpfnWndProc: Some(wnd), hInstance: inst.into(), lpszClassName: w!("WfmAiLogin"), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
        RegisterClassW(&wc);
        let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as i32;
        let (w, h) = (480 * dpi / 96, 760 * dpi / 96);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let t = wide(title);
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("WfmAiLogin"), PCWSTR(t.as_ptr()), WS_OVERLAPPEDWINDOW | WS_VISIBLE, ((sw - w) / 2).max(0), ((sh - h) / 2).max(0), w, h, None, None, Some(inst.into()), None).map_err(|e| e.message())?
    };
    ST.with(|s| {
        let mut s = s.borrow_mut();
        *s = St { p, map, test_dir: test_dir.clone(), hwnd, t0: Some(std::time::Instant::now()), ..Default::default() };
    });
    let url = p.map(|p| p.login_url().to_string()).unwrap_or_else(|| "https://wfm.test/index.html".into());
    let folder = test_dir.clone();
    let env_done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env: Option<ICoreWebView2Environment>| {
        let Some(env) = env.filter(|_| hr.is_ok()) else {
            finish(json!({"error": format!("WebView2 could not start ({})", hr.err().map(|e| e.message()).unwrap_or_default())}));
            return Ok(());
        };
        let url = url.clone();
        let folder = folder.clone();
        let ctl_done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, ctl: Option<ICoreWebView2Controller>| {
            let Some(ctl) = ctl.filter(|_| hr.is_ok()) else {
                finish(json!({"error": format!("WebView2 window failed ({})", hr.err().map(|e| e.message()).unwrap_or_default())}));
                return Ok(());
            };
            unsafe {
                let wv = ctl.CoreWebView2()?;
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                let _ = ctl.SetBounds(r);
                if let Ok(st) = wv.Settings() {
                    let _ = st.SetAreDefaultContextMenusEnabled(true);
                    let _ = st.SetIsStatusBarEnabled(false);
                }
                if map {
                    let js = wide(MAP_JS);
                    let h = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(())));
                    let _ = wv.AddScriptToExecuteOnDocumentCreated(PCWSTR(js.as_ptr()), &h);
                }
                if let Some(d) = &folder {
                    let w3: ICoreWebView2_3 = wv.cast()?;
                    let dir = wide(d);
                    w3.SetVirtualHostNameToFolderMapping(w!("wfm.test"), PCWSTR(dir.as_ptr()), COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW)?;
                    // an HttpOnly cookie, as Le Chat's session is (set through the cookie manager)
                    if let Ok(cm) = wv.cast::<ICoreWebView2_2>().and_then(|w2| w2.CookieManager()) {
                        if let Ok(c) = cm.CreateCookie(w!("wfm_http_only"), w!("1"), w!("wfm.test"), w!("/")) {
                            let _ = c.SetIsHttpOnly(true);
                            let _ = c.SetIsSecure(true);
                            let _ = cm.AddOrUpdateCookie(&c);
                        }
                    }
                }
                let u = wide(&url);
                let _ = wv.Navigate(PCWSTR(u.as_ptr()));
                ST.with(|s| {
                    let mut s = s.borrow_mut();
                    s.ctl = Some(ctl.clone());
                    s.wv = Some(wv);
                });
                SetTimer(Some(hwnd), T_CHECK, 1000, None);
            }
            Ok(())
        }));
        unsafe {
            if let Err(e) = env.CreateCoreWebView2Controller(hwnd, &ctl_done) {
                finish(json!({"error": e.message()}));
            }
        }
        Ok(())
    }));
    match create_env(&user_dir.to_string_lossy(), &env_done) {
        Ok(l) => ST.with(|s| s.borrow_mut().loader = l),
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(e);
        }
    }
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(ST.with(|s| s.borrow_mut().result.take()).unwrap_or(json!({"cancelled": true})))
}
