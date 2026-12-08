//! Frequent folders: how often (and how lately) each folder was opened in the app, kept in
//! `frequent.json` in the data folder. The list ranks by "frecency": every visit counts, and a visit
//! loses half its weight every 30 days, so a folder used daily last month gives way to this week's work.
use crate::util::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Folders kept in the file (the lowest ranked go first).
const KEEP: usize = 200;
/// A visit's weight halves after this many days.
const HALF_LIFE_DAYS: f64 = 30.0;

/// One write at a time (bumps come from worker threads).
static LOCK: Mutex<()> = Mutex::new(());

pub fn path() -> PathBuf {
    data_dir().join("frequent.json")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: String,
    /// visits, already decayed to `last`
    pub score: f64,
    /// unix seconds of the last visit
    pub last: i64,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn decay(score: f64, from: i64, to: i64) -> f64 {
    let days = (to - from).max(0) as f64 / 86400.0;
    score * 0.5f64.powf(days / HALF_LIFE_DAYS)
}

fn load_from(p: &Path) -> Vec<Entry> {
    let v: Value = std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    v["folders"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    Some(Entry { path: e["path"].as_str()?.to_string(), score: e["score"].as_f64().unwrap_or(1.0), last: e["last"].as_i64().unwrap_or(0) })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn save_to(p: &Path, v: &[Entry]) -> Res<()> {
    std::fs::create_dir_all(p.parent().unwrap_or(Path::new("."))).map_err(|e| format!("cannot create {}: {e}", p.display()))?;
    let tmp = p.with_extension("json.tmp");
    let body = json!({"folders": v.iter().map(|e| json!({"path": e.path, "score": (e.score * 1000.0).round() / 1000.0, "last": e.last})).collect::<Vec<_>>()});
    std::fs::write(&tmp, body.to_string()).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, p).map_err(|e| format!("cannot write {}: {e}", p.display()))
}

/// A drive's root is not a frequent folder (This PC shows the drives already).
fn counted(p: &Path) -> bool {
    let s = p.to_string_lossy();
    !(s.len() <= 3 && s.ends_with(['\\', ':']))
}

/// `list` after one more visit of `dir` at time `at`, best first, at most KEEP.
pub fn bumped(mut list: Vec<Entry>, dir: &str, at: i64) -> Vec<Entry> {
    match list.iter_mut().find(|e| e.path.eq_ignore_ascii_case(dir)) {
        Some(e) => {
            e.score = decay(e.score, e.last, at) + 1.0;
            e.last = at;
            e.path = dir.to_string();
        }
        None => list.push(Entry { path: dir.to_string(), score: 1.0, last: at }),
    }
    rank(&mut list, at);
    list.truncate(KEEP);
    list
}

/// Best first: the score as of `at`, then the newest visit.
fn rank(list: &mut [Entry], at: i64) {
    list.sort_by(|a, b| decay(b.score, b.last, at).total_cmp(&decay(a.score, a.last, at)).then(b.last.cmp(&a.last)));
}

/// One visit of the folder `dir` (opened in the app).
pub fn bump(dir: &Path) -> Res<()> {
    if !counted(dir) {
        return Ok(());
    }
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let p = path();
    let list = bumped(load_from(&p), &dir.to_string_lossy(), now());
    save_to(&p, &list)
}

/// The `n` most frequent folders that still exist, best first.
pub fn top(n: usize) -> Vec<PathBuf> {
    let mut list = load_from(&path());
    rank(&mut list, now());
    list.into_iter().map(|e| PathBuf::from(e.path)).filter(|p| p.is_dir()).take(n).collect()
}

/// Forget one folder (it is gone, or the user removed it from the list).
pub fn forget(dir: &Path) -> Res<()> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let p = path();
    let mut list = load_from(&p);
    let s = dir.to_string_lossy();
    list.retain(|e| !e.path.eq_ignore_ascii_case(&s));
    save_to(&p, &list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visits_add_up_and_old_ones_fade() {
        let day = 86400;
        let mut l = vec![];
        // A: 6 visits 60 days ago; B: 2 visits today
        for _ in 0..6 {
            l = bumped(l, r"C:\A", 0);
        }
        for _ in 0..2 {
            l = bumped(l, r"C:\B", 60 * day);
        }
        // A as of day 60: 6 x 0.25 = 1.5 < 2
        assert_eq!(l[0].path, r"C:\B");
        assert!((decay(l[1].score, l[1].last, 60 * day) - 1.5).abs() < 1e-9);
        // the same folder in other letter case is one entry
        l = bumped(l, r"c:\a", 60 * day);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].path, r"c:\a");
    }

    #[test]
    fn drive_roots_are_not_counted_and_the_list_is_capped() {
        assert!(!counted(Path::new(r"D:\")) && counted(Path::new(r"D:\x")));
        let mut l = vec![];
        for i in 0..(KEEP + 20) {
            l = bumped(l, &format!(r"C:\f{i}"), i as i64);
        }
        assert_eq!(l.len(), KEEP);
        // the newest stay
        assert_eq!(l[0].path, format!(r"C:\f{}", KEEP + 19));
    }

    #[test]
    fn file_round_trip() {
        let d = std::env::temp_dir().join(format!("wfm-freq-{}", std::process::id()));
        let p = d.join("frequent.json");
        let l = bumped(bumped(vec![], r"C:\x", 5), r"C:\y", 6);
        save_to(&p, &l).unwrap();
        assert_eq!(load_from(&p).len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }
}
