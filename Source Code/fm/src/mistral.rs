//! Le Chat (chat.mistral.ai) with the user's own sign-in, the second web chat of AI Search (after DeepSeek).
//!
//! The site is behind Cloudflare's JS challenge, so a plain HTTP call with copied cookies does not work (and the
//! clearance cookie is bound to the browser that solved it). The call runs inside a hidden WebView2 page instead
//! (`aibrowser`, its own short-lived process) that uses the sign-in window's profile folder: the page's own fetch
//! posts the question and reads the answer's stream, then deletes the chat again (`mistral.js`, mapped 2026-11-30):
//! - POST /api/chat {content: [{type: "text", text}], mode: "create", uploadTargetChatId: <new uuid>,
//!   productType: "work", modelConfig (from tRPC chat.getNewChatConfig), features: [], ...}
//!   -> a stream of lines `<n>:{"json": {"type": "message", "messageId", "patches": [JSON-patch ops]}}` that build
//!   the assistant message; its text = the text chunks of `contentChunks`; `generationStatus` "success" ends it.
//! - POST /api/trpc/chat.delete?batch=1 {"0": {"json": {"id": <chat id>}}} removes the chat afterwards.
//!
//! One page serves the calls of a whole search (two questions) and closes after a minute without calls.
use crate::aibrowser::Worker;
use crate::util::Res;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const JS: &str = include_str!("mistral.js");
pub const SIGN_IN_AGAIN: &str = "Mistral: the sign-in has expired, sign in again";
/// The whole call, from starting the hidden page to the last word of the answer.
pub const TIMEOUT: Duration = Duration::from_secs(45);
const IDLE: Duration = Duration::from_secs(60);

struct Kept {
    w: Worker,
    profile: Option<PathBuf>,
    used: Instant,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

/// The page script for one question.
pub fn script(prompt: &str) -> String {
    JS.replace("__PROMPT__", &serde_json::to_string(prompt).unwrap_or_else(|_| "\"\"".into()))
}

/// The script's answer as text, or a plain reason (for the log; the user sees one plain line).
pub fn interpret(v: &Value) -> Res<String> {
    if let Some(t) = v["text"].as_str().filter(|t| !t.trim().is_empty()) {
        return Ok(t.to_string());
    }
    let status = v["status"].as_i64().unwrap_or(0);
    Err(match v["error"].as_str().unwrap_or("") {
        "signin" => SIGN_IN_AGAIN.into(),
        "challenge" => "Mistral: Cloudflare did not let the page through".into(),
        "network" => "Mistral: cannot reach chat.mistral.ai".into(),
        "status" if status == 429 => "Mistral is busy or the free limit is reached, try again later".into(),
        "status" => format!("Mistral answered {status}"),
        "empty" => format!("Mistral gave no answer ({})", v["generation"].as_str().unwrap_or("no reply")),
        _ => "Mistral gave no answer".into(),
    })
}

/// Is this navigation the end of the page load: Ok(true) = Le Chat's page, Err = the sign-in is gone.
fn landed(nav: &Value) -> Res<bool> {
    let url = nav["nav"].as_str().unwrap_or("");
    let host = url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or("");
    let path = url.split("://").nth(1).and_then(|r| r.find('/').map(|i| &r[i..])).unwrap_or("/");
    if host == "auth.mistral.ai" || path.starts_with("/login") {
        return Err(SIGN_IN_AGAIN.into());
    }
    Ok(host == "chat.mistral.ai" && nav["ok"].as_bool() == Some(true))
}

/// Start the hidden page and wait until Le Chat's own page is there (past Cloudflare's check).
fn open(profile: Option<&Path>, until: Instant) -> Res<Worker> {
    let mut args: Vec<String> = vec!["ai-web".into(), "mistral".into()];
    if let Some(p) = profile {
        args.push("--profile".into());
        args.push(p.to_string_lossy().into_owned());
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut w = Worker::start(&refs)?;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("Mistral: the page did not load in time".into());
        }
        let nav = w.wait_nav(left).map_err(|e| format!("Mistral: {e}"))?;
        if !landed(&nav)? {
            continue;
        }
        // Cloudflare's check page comes first sometimes; it moves on to the real page by itself
        let title = w.eval("return document.title", Duration::from_secs(5)).unwrap_or(Value::Null);
        if !title.as_str().unwrap_or("").to_lowercase().contains("just a moment") {
            return Ok(w);
        }
    }
}

/// One question, one answer (a new chat each time, deleted after), with the sign-in window's profile.
pub fn complete(prompt: &str, cancelled: &dyn Fn() -> bool) -> Res<String> {
    complete_in(None, prompt, TIMEOUT, cancelled)
}

/// `profile`: another WebView2 profile folder (a test copy); None = the sign-in window's own.
pub fn complete_in(profile: Option<&Path>, prompt: &str, timeout: Duration, cancelled: &dyn Fn() -> bool) -> Res<String> {
    let until = Instant::now() + timeout;
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    // a page kept from the last question, if it is still there and for the same profile
    let reuse = kept.as_mut().is_some_and(|k| k.profile.as_deref() == profile && k.used.elapsed() < IDLE && k.w.alive());
    if !reuse {
        *kept = None;
        let w = open(profile, until)?;
        *kept = Some(Kept { w, profile: profile.map(Path::to_path_buf), used: Instant::now() });
        reaper();
    }
    let k = kept.as_mut().unwrap();
    let left = until.saturating_duration_since(Instant::now()).max(Duration::from_secs(5));
    let r = k.w.eval_until(&script(prompt), left, cancelled);
    k.used = Instant::now();
    match r {
        Ok(v) => interpret(&v),
        Err(e) if e == crate::ai::CANCELLED => Err(e),
        Err(e) => {
            // a page that hung or stopped is not used again
            *kept = None;
            Err(format!("Mistral: {e}"))
        }
    }
}

/// Close the kept page after a minute without questions (one watcher thread at a time).
fn reaper() {
    static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let Ok(mut k) = KEPT.try_lock() else { continue };
            match k.as_ref() {
                Some(x) if x.used.elapsed() >= IDLE => {
                    if let Some(x) = k.take() {
                        x.w.quit();
                    }
                }
                Some(_) => continue,
                None => {}
            }
            if k.is_none() {
                RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn the_prompt_goes_in_as_a_js_string() {
        let s = script("say \"hi\"\nand </script> \\ ok");
        assert!(s.contains(r#"const prompt = "say \"hi\"\nand </script> \\ ok";"#), "{}", &s[..400]);
        assert!(!s.contains("__PROMPT__"));
        // the calls mapped from Le Chat's own page
        assert!(s.contains("'/api/chat'") && s.contains("mode: 'create'") && s.contains("uploadTargetChatId: id"));
        assert!(s.contains("/api/trpc/chat.delete?batch=1") && s.contains("{ 0: { json: { id } } }"));
    }
    #[test]
    fn answers_and_reasons() {
        assert_eq!(interpret(&json!({"text": "OK", "generation": "success"})).unwrap(), "OK");
        assert_eq!(interpret(&json!({"error": "signin", "status": 401})).unwrap_err(), SIGN_IN_AGAIN);
        assert!(interpret(&json!({"error": "status", "status": 429})).unwrap_err().contains("busy"));
        assert_eq!(interpret(&json!({"error": "status", "status": 500})).unwrap_err(), "Mistral answered 500");
        assert!(interpret(&json!({"text": "  "})).is_err());
        assert!(interpret(&Value::Null).is_err());
    }
    #[test]
    fn where_the_page_lands() {
        let nav = |u: &str, ok: bool| json!({"nav": u, "ok": ok, "status": 200});
        assert_eq!(landed(&nav("https://chat.mistral.ai/work", true)), Ok(true));
        assert_eq!(landed(&nav("https://chat.mistral.ai/work", false)), Ok(false));
        assert_eq!(landed(&nav("https://chat.mistral.ai/login?return_to=%2Fwork", true)).unwrap_err(), SIGN_IN_AGAIN);
        assert_eq!(landed(&nav("https://auth.mistral.ai/self-service/login/browser", true)).unwrap_err(), SIGN_IN_AGAIN);
        assert_eq!(landed(&nav("https://challenges.cloudflare.com/x", true)), Ok(false));
    }
}
