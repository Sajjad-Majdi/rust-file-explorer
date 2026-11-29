//! (Ported from the Rust Taskbar's core/src/deepseek.rs.)
//! DeepSeek's own web backend (chat.deepseek.com), used with the session of the user's own sign-in (no API key, no
//! relay). The session token is read from the site's localStorage `userToken` by the sign-in window (`ailogin`) and
//! kept DPAPI-encrypted (`aiweb`); nothing is shipped or hard-coded.
//!
//! One completion = a proof-of-work challenge (DeepSeekHashV1), a new chat session, the completion (an SSE stream),
//! then the session is deleted again so the user's chat list stays clean.
//! DeepSeekHashV1 = SHA3-256 whose Keccak-f[1600] runs rounds 1..23 only (round 0 skipped); padding 0x06, rate 136.
use crate::util::Res;
use serde_json::{Value, json};

const BASE: &str = "https://chat.deepseek.com";
pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

// ---------------------------------------------------------------------------------------------------------------
// Keccak / SHA3-256

const RC: [u64; 24] = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000, 0x000000000000808B, 0x0000000080000001,
    0x8000000080008081, 0x8000000000008009, 0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
    0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003, 0x8000000000008002, 0x8000000000000080,
    0x000000000000800A, 0x800000008000000A, 0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
];
const ROT: [u32; 25] = [0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14];

/// Keccak-f[1600] from round `first` to round 23.
fn keccak_f(a: &mut [u64; 25], first: usize) {
    for rc in RC.iter().skip(first) {
        // theta
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                a[x + 5 * y] ^= d;
            }
        }
        // rho and pi
        let mut b = [0u64; 25];
        for x in 0..5 {
            for y in 0..5 {
                b[y + 5 * ((2 * x + 3 * y) % 5)] = a[x + 5 * y].rotate_left(ROT[x + 5 * y]);
            }
        }
        // chi
        for y in 0..5 {
            for x in 0..5 {
                a[x + 5 * y] = b[x + 5 * y] ^ (!b[(x + 1) % 5 + 5 * y] & b[(x + 2) % 5 + 5 * y]);
            }
        }
        // iota
        a[0] ^= rc;
    }
}

/// SHA3-256 with the permutation starting at round `first` (0 = the real SHA3-256, 1 = DeepSeekHashV1).
pub fn sha3_256_from(data: &[u8], first: usize) -> [u8; 32] {
    const RATE: usize = 136;
    let mut st = [0u64; 25];
    let absorb = |st: &mut [u64; 25], block: &[u8]| {
        for (i, ch) in block.chunks(8).enumerate() {
            let mut w = [0u8; 8];
            w[..ch.len()].copy_from_slice(ch);
            st[i] ^= u64::from_le_bytes(w);
        }
        keccak_f(st, first);
    };
    let mut chunks = data.chunks_exact(RATE);
    for block in &mut chunks {
        absorb(&mut st, block);
    }
    let rest = chunks.remainder();
    let mut last = [0u8; RATE];
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] ^= 0x06;
    last[RATE - 1] ^= 0x80;
    absorb(&mut st, &last);
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..i * 8 + 8].copy_from_slice(&st[i].to_le_bytes());
    }
    out
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()).collect()
}

/// The answer n (0..difficulty) whose DeepSeekHashV1 of "{salt}_{expire_at}_{n}" is the challenge.
pub fn solve(challenge: &str, salt: &str, expire_at: i64, difficulty: u64) -> Option<u64> {
    let want = unhex(&challenge.to_ascii_lowercase())?;
    let prefix = format!("{salt}_{expire_at}_");
    let mut buf = prefix.clone().into_bytes();
    for n in 0..difficulty {
        buf.truncate(prefix.len());
        buf.extend_from_slice(n.to_string().as_bytes());
        if sha3_256_from(&buf, 1)[..] == want[..] {
            return Some(n);
        }
    }
    None
}

pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if ch.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if ch.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// The x-ds-pow-response header for a challenge object (`data.biz_data.challenge`).
pub fn pow_header(ch: &Value) -> Res<String> {
    let s = |k: &str| ch[k].as_str().map(String::from).ok_or_else(|| format!("DeepSeek challenge without {k}"));
    let algo = s("algorithm")?;
    if algo != "DeepSeekHashV1" {
        return Err(format!("DeepSeek asks for an unknown check ({algo})"));
    }
    let (challenge, salt, signature) = (s("challenge")?, s("salt")?, s("signature")?);
    let expire = ch["expire_at"].as_i64().ok_or("DeepSeek challenge without expire_at")?;
    let difficulty = ch["difficulty"].as_u64().unwrap_or(144_000);
    let target = ch["target_path"].as_str().unwrap_or("/api/v0/chat/completion");
    let n = solve(&challenge, &salt, expire, difficulty).ok_or("DeepSeek's check could not be solved")?;
    let v = json!({"algorithm": algo, "challenge": challenge, "salt": salt, "answer": n, "signature": signature, "target_path": target});
    Ok(b64(v.to_string().as_bytes()))
}

// ---------------------------------------------------------------------------------------------------------------
// the stream

/// The answer text of a completion's SSE stream: `data: {...}` lines whose "v" is a text chunk (path
/// "response/content", or a ".../content" fragment path, or no path = the path before), or an object with
/// response.fragments[].content. Thinking text and status values are left out.
pub fn parse_sse(body: &str) -> String {
    let mut out = String::new();
    let mut path = String::from("response/content");
    let text_path = |p: &str| p == "response/content" || (p.ends_with("/content") && !p.contains("thinking"));
    let take = |v: &Value, p: &str, out: &mut String| {
        match v {
            Value::String(t) if text_path(p) => out.push_str(t),
            Value::Object(_) => {
                let r = if v.get("response").is_some() { &v["response"] } else { v };
                if let Some(fr) = r["fragments"].as_array() {
                    for f in fr {
                        let ty = f["type"].as_str().unwrap_or("RESPONSE");
                        if !ty.eq_ignore_ascii_case("THINK") {
                            if let Some(c) = f["content"].as_str() {
                                out.push_str(c);
                            }
                        }
                    }
                } else if let Some(c) = r["content"].as_str() {
                    out.push_str(c);
                }
            }
            _ => {}
        }
    };
    for line in body.lines() {
        let Some(d) = line.strip_prefix("data:") else { continue };
        let Ok(e) = serde_json::from_str::<Value>(d.trim()) else { continue };
        if let Some(p) = e["p"].as_str() {
            path = p.to_string();
        }
        match &e["v"] {
            // a batch of changes: each with its own path
            Value::Array(items) => {
                for it in items {
                    let p = it["p"].as_str().map(|p| if p.starts_with("response") { p.to_string() } else { format!("response/{p}") }).unwrap_or_else(|| path.clone());
                    take(&it["v"], &p, &mut out);
                }
            }
            v => take(v, &path, &mut out),
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------------------
// the calls

fn headers(token: &str, extra: &str) -> String {
    format!("Authorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: */*\r\nx-client-platform: web\r\nx-client-version: 2.10.0\r\nx-app-version: 20241129.1\r\nx-client-locale: en_US\r\nOrigin: {BASE}\r\nReferer: {BASE}/\r\n{extra}")
}

/// A plain message for a failed call (sign-in expired, busy...).
fn api_error(code: u32, body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let msg = v["msg"].as_str().or(v["data"]["biz_msg"].as_str()).unwrap_or("").to_string();
    match code {
        401 | 403 => "DeepSeek: the sign-in has expired, sign in again".into(),
        429 => "DeepSeek is busy, try again in a moment".into(),
        _ if v["code"].as_i64() == Some(40003) || msg.to_lowercase().contains("token") => "DeepSeek: the sign-in has expired, sign in again".into(),
        _ if !msg.is_empty() => format!("DeepSeek: {msg}"),
        _ => format!("DeepSeek answered {code}"),
    }
}

fn post_json(token: &str, path: &str, body: &Value, extra: &str) -> Res<Value> {
    let (code, b) = crate::aiweb::http("POST", &format!("{BASE}{path}"), &headers(token, extra), &body.to_string(), UA, 30_000)?;
    let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
    if code != 200 || v["code"].as_i64().unwrap_or(0) != 0 || v["data"]["biz_code"].as_i64().unwrap_or(0) != 0 {
        return Err(api_error(code, &b));
    }
    Ok(v)
}

/// One question, one answer (a new chat each time, deleted after).
pub fn complete(token: &str, prompt: &str) -> Res<String> {
    let ch = post_json(token, "/api/v0/chat/create_pow_challenge", &json!({"target_path": "/api/v0/chat/completion"}), "")?;
    let pow = pow_header(&ch["data"]["biz_data"]["challenge"])?;
    let s = post_json(token, "/api/v0/chat_session/create", &json!({"character_id": null}), "")?;
    let bd = &s["data"]["biz_data"];
    let id = bd["id"].as_str().or(bd["chat_session"]["id"].as_str()).ok_or("DeepSeek gave no chat")?.to_string();
    let body = json!({"chat_session_id": id, "parent_message_id": null, "prompt": prompt, "ref_file_ids": [], "thinking_enabled": false, "search_enabled": false});
    let r = crate::aiweb::http("POST", &format!("{BASE}/api/v0/chat/completion"), &headers(token, &format!("x-ds-pow-response: {pow}\r\n")), &body.to_string(), UA, 120_000);
    // the chat is not kept in the user's list (best effort)
    let _ = post_json(token, "/api/v0/chat_session/delete", &json!({"chat_session_id": id}), "");
    let (code, b) = r?;
    let text = String::from_utf8_lossy(&b);
    if code != 200 {
        return Err(api_error(code, &b));
    }
    let out = parse_sse(&text);
    if out.trim().is_empty() {
        // an error comes as plain JSON instead of a stream
        return Err(api_error(code, &b));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Base64 back to bytes (standard or URL alphabet), only for the tests.
    fn b64_decode(s: &str) -> Option<Vec<u8>> {
        let val = |c: u8| -> Option<u32> {
            Some(match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => return None,
            } as u32)
        };
        let mut out = Vec::with_capacity(s.len() * 3 / 4);
        let mut acc = 0u32;
        let mut bits = 0;
        for c in s.bytes() {
            if c == b'=' || c.is_ascii_whitespace() {
                continue;
            }
            acc = (acc << 6) | val(c)?;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
                acc &= (1 << bits) - 1;
            }
        }
        Some(out)
    }
    #[test]
    fn real_sha3_with_round_zero() {
        assert_eq!(hex(&sha3_256_from(b"", 0)), "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a");
        assert_eq!(hex(&sha3_256_from(b"abc", 0)), "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532");
        // longer than one block (200 x 'a' crosses the 136-byte rate)
        let long = vec![b'a'; 200];
        assert_eq!(sha3_256_from(&long, 0).len(), 32);
        assert_ne!(sha3_256_from(b"", 1), sha3_256_from(b"", 0));
    }
    #[test]
    fn pow_on_a_made_up_challenge() {
        let (salt, exp, n) = ("a1b2c3d4e5f6", 1764400000123i64, 4567u64);
        let challenge = hex(&sha3_256_from(format!("{salt}_{exp}_{n}").as_bytes(), 1));
        assert_eq!(solve(&challenge, salt, exp, 10_000), Some(n));
        assert_eq!(solve(&challenge, salt, exp, 4000), None);
        let ch = json!({"algorithm": "DeepSeekHashV1", "challenge": challenge, "salt": salt, "signature": "sig", "difficulty": 10000, "expire_at": exp, "target_path": "/api/v0/chat/completion"});
        let h = pow_header(&ch).unwrap();
        let back = b64_decode(&h).unwrap();
        let v: Value = serde_json::from_slice(&back).unwrap();
        assert_eq!(v["answer"], 4567);
        assert_eq!(v["signature"], "sig");
        assert_eq!(v["target_path"], "/api/v0/chat/completion");
    }
    #[test]
    fn base64() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
    }
    #[test]
    fn sse_chunks() {
        let body = "event: ready\ndata: {\"request_message_id\":1,\"response_message_id\":2}\n\n\
data: {\"v\":{\"response\":{\"message_id\":2,\"fragments\":[{\"id\":1,\"type\":\"RESPONSE\",\"content\":\"Hel\"}]}}}\n\n\
data: {\"p\":\"response/fragments/-1/content\",\"o\":\"APPEND\",\"v\":\"lo\"}\n\n\
data: {\"v\":\" world\"}\n\n\
data: {\"p\":\"response/status\",\"v\":\"FINISHED\"}\n\n\
data: {\"v\":\"ignored\"}\n\nevent: close\n";
        assert_eq!(parse_sse(body), "Hello world");
        let old = "data: {\"v\":\"{\\\"a\\\"\"}\ndata: {\"p\":\"response/content\",\"o\":\"APPEND\",\"v\":\": 1}\"}\ndata: {\"p\":\"response/thinking_content\",\"v\":\"hmm\"}\n";
        assert_eq!(parse_sse(old), "{\"a\": 1}");
        let batch = "data: {\"v\":{\"response\":{\"content\":\"A\"}}}\ndata: {\"p\":\"response\",\"o\":\"BATCH\",\"v\":[{\"p\":\"content\",\"v\":\"B\"},{\"p\":\"status\",\"v\":\"FINISHED\"}]}\n";
        assert_eq!(parse_sse(batch), "AB");
    }
    #[test]
    fn errors_are_plain() {
        assert!(api_error(401, b"{}").contains("sign in again"));
        assert!(api_error(200, br#"{"code":40003,"msg":"Authorization Failed (invalid token)"}"#).contains("sign in again"));
        assert_eq!(api_error(500, b""), "DeepSeek answered 500");
    }
}
