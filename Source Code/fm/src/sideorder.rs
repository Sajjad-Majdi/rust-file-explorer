//! The order of the sidebar, set by dragging: the order of its groups (Drives, Libraries, Pinned, Recent) and the
//! order of the items inside Drives, Libraries and Pinned. Kept in fm.json as `sidebar_order`.
//!
//! Items are kept by a key (drive letter, library id, folder path). A key stays in the saved list while its item is
//! away (a drive that is not plugged in, a pinned folder on such a drive), so the item comes back to the same place;
//! an item never seen before goes to the end of its group.
use crate::util::Res;
use serde_json::{Value, json};

/// The groups that can be moved, in their first order.
pub const GROUPS: [&str; 5] = ["drives", "libraries", "pinned", "recent", "frequent"];

/// Most keys kept per list (old ones beyond this fall off the end).
const MAX_KEYS: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SideOrder {
    pub groups: Vec<String>,
    pub drives: Vec<String>,
    pub libraries: Vec<String>,
    pub pinned: Vec<String>,
}

/// Key of a drive: "C:" (upper case, no backslash); a share or other root: its path in lower case.
pub fn drive_key(root: &str) -> String {
    let r = root.trim_end_matches(['\\', '/']);
    if r.len() == 2 && r.ends_with(':') { r.to_ascii_uppercase() } else { r.to_lowercase() }
}

/// Key of a pinned place: the folder's path in lower case without a trailing backslash ("bin" for the Recycle Bin).
pub fn path_key(path: &str) -> String {
    let p = path.replace('/', "\\");
    let p = p.trim_end_matches('\\');
    // keep "C:\" a root, not "c:"
    if p.len() == 2 && p.ends_with(':') { format!("{}\\", p.to_lowercase()) } else { p.to_lowercase() }
}

fn strings(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for s in v.as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
        if !s.is_empty() && !out.iter().any(|o| o == s) && out.len() < MAX_KEYS {
            out.push(s.to_string());
        }
    }
    out
}

impl SideOrder {
    pub fn from_json(v: &Value) -> SideOrder {
        SideOrder { groups: strings(&v["groups"]), drives: strings(&v["drives"]), libraries: strings(&v["libraries"]), pinned: strings(&v["pinned"]) }
    }

    pub fn to_json(&self) -> Value {
        json!({"groups": self.groups, "drives": self.drives, "libraries": self.libraries, "pinned": self.pinned})
    }

    /// The saved order (an empty one when fm.json has none).
    pub fn load() -> SideOrder {
        SideOrder::from_json(&crate::pins::config()["sidebar_order"])
    }

    /// Write it into fm.json (the rest of the file stays as it is).
    pub fn save(&self) -> Res<()> {
        let mut cfg = crate::pins::config();
        cfg["sidebar_order"] = self.to_json();
        crate::pins::save_config(&cfg)
    }

    /// The saved list of a group's items ("drives", "libraries", "pinned"); None for a group without its own order.
    pub fn list(&self, group: &str) -> Option<&Vec<String>> {
        match group {
            "drives" => Some(&self.drives),
            "libraries" => Some(&self.libraries),
            "pinned" => Some(&self.pinned),
            _ => None,
        }
    }

    pub fn list_mut(&mut self, group: &str) -> Option<&mut Vec<String>> {
        match group {
            "drives" => Some(&mut self.drives),
            "libraries" => Some(&mut self.libraries),
            "pinned" => Some(&mut self.pinned),
            _ => None,
        }
    }

    /// Every group in the order to show: the saved ones first, any group the file does not name after them in
    /// their first order.
    pub fn group_order(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = vec![];
        for s in &self.groups {
            if let Some(g) = GROUPS.iter().find(|g| **g == s.as_str())
                && !out.contains(g)
            {
                out.push(g);
            }
        }
        for g in GROUPS {
            if !out.contains(&g) {
                out.push(g);
            }
        }
        out
    }

    /// Move the shown group at `from` to place `to` (both among `shown`, the groups on the screen now).
    pub fn move_group(&mut self, shown: &[&str], from: usize, to: usize) {
        let full: Vec<String> = self.group_order().iter().map(|s| s.to_string()).collect();
        let shown: Vec<String> = shown.iter().map(|s| s.to_string()).collect();
        self.groups = moved(&full, &shown, from, to);
    }

    /// Move the shown item at `from` to place `to` inside `group` (`shown` = its keys in the order on the screen).
    pub fn move_item(&mut self, group: &str, shown: &[String], from: usize, to: usize) {
        if let Some(l) = self.list_mut(group) {
            *l = moved(l, shown, from, to);
        }
    }

    /// Forget the keys of `group` that are not in `known` (an unpinned folder or a removed library comes back at the
    /// end, as a new one). Returns true when something was dropped.
    pub fn prune(&mut self, group: &str, known: &[String]) -> bool {
        let Some(l) = self.list_mut(group) else { return false };
        let n = l.len();
        l.retain(|k| known.iter().any(|x| x == k));
        l.len() != n
    }
}

/// The order to show items in: indices into `keys` (the items there now, in their own order), the saved ones first
/// in the saved order, then the ones the saved list does not have, in their own order.
pub fn arrange(saved: &[String], keys: &[String]) -> Vec<usize> {
    let mut out: Vec<usize> = vec![];
    for s in saved {
        if let Some(i) = keys.iter().position(|k| k == s)
            && !out.contains(&i)
        {
            out.push(i);
        }
    }
    for i in 0..keys.len() {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

/// The new saved list after the shown item at `from` moved to place `to`. `shown` are the keys on the screen in their
/// shown order (= `arrange` of the saved list). Keys that are not shown keep their neighbours: the moved key goes
/// right before the shown key it now stands before (or right after the one it follows, at the end).
pub fn moved(saved: &[String], shown: &[String], from: usize, to: usize) -> Vec<String> {
    let mut full: Vec<String> = vec![];
    for k in saved.iter().chain(shown.iter()) {
        if !full.contains(k) {
            full.push(k.clone());
        }
    }
    if from >= shown.len() {
        return full;
    }
    let key = shown[from].clone();
    let mut now: Vec<String> = shown.to_vec();
    now.remove(from);
    let to = to.min(now.len());
    now.insert(to, key.clone());
    full.retain(|k| *k != key);
    if let Some(next) = now.get(to + 1) {
        let at = full.iter().position(|k| k == next).unwrap_or(full.len());
        full.insert(at, key);
    } else if to > 0 {
        let prev = &now[to - 1];
        let at = full.iter().position(|k| k == prev).map(|i| i + 1).unwrap_or(full.len());
        full.insert(at, key);
    } else {
        full.insert(0, key);
    }
    full.truncate(MAX_KEYS);
    full
}

/// Where a dragged block lands: the number of other blocks whose middle is above the dragged block's middle.
/// `others` = (top, height) of the other blocks in their shown order; `mid` = middle of the dragged block.
pub fn drop_slot(others: &[(f32, f32)], mid: f32) -> usize {
    others.iter().filter(|(y, h)| y + h / 2.0 < mid).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    fn shown(saved: &[String], keys: &[String]) -> Vec<String> {
        arrange(saved, keys).into_iter().map(|i| keys[i].clone()).collect()
    }

    #[test]
    fn arrange_puts_saved_first_and_new_ones_last() {
        let keys = v(&["C:", "D:", "E:", "F:"]);
        assert_eq!(arrange(&[], &keys), vec![0, 1, 2, 3]);
        assert_eq!(shown(&v(&["E:", "C:"]), &keys), v(&["E:", "C:", "D:", "F:"]));
        // a saved key that is not there now (an unplugged drive) is skipped
        assert_eq!(shown(&v(&["X:", "D:", "C:"]), &keys), v(&["D:", "C:", "E:", "F:"]));
        // duplicates in a hand-edited file do not show an item twice
        assert_eq!(arrange(&v(&["D:", "D:"]), &keys), vec![1, 0, 2, 3]);
    }

    #[test]
    fn moving_items() {
        let keys = v(&["a", "b", "c", "d"]);
        let s = moved(&[], &keys, 3, 0);
        assert_eq!(shown(&s, &keys), v(&["d", "a", "b", "c"]));
        let s2 = moved(&s, &shown(&s, &keys), 0, 3);
        assert_eq!(shown(&s2, &keys), v(&["a", "b", "c", "d"]));
        let s3 = moved(&s2, &keys, 1, 2);
        assert_eq!(shown(&s3, &keys), v(&["a", "c", "b", "d"]));
        // a move to the same place changes nothing that shows
        assert_eq!(shown(&moved(&s3, &shown(&s3, &keys), 2, 2), &keys), v(&["a", "c", "b", "d"]));
        // out of range: nothing breaks
        assert_eq!(shown(&moved(&[], &keys, 9, 0), &keys), keys);
        assert_eq!(shown(&moved(&[], &keys, 0, 99), &keys), v(&["b", "c", "d", "a"]));
    }

    #[test]
    fn an_unplugged_drive_keeps_its_place() {
        // C: D: X: E: saved; X: is not plugged in now, F: is new
        let saved = v(&["C:", "D:", "X:", "E:"]);
        let now = v(&["C:", "D:", "E:", "F:"]);
        let s = shown(&saved, &now);
        assert_eq!(s, v(&["C:", "D:", "E:", "F:"]));
        // F: to the top
        let after = moved(&saved, &s, 3, 0);
        assert_eq!(after, v(&["F:", "C:", "D:", "X:", "E:"]));
        // X: comes back between D: and E:
        let back = v(&["C:", "D:", "E:", "F:", "X:"]);
        assert_eq!(shown(&after, &back), v(&["F:", "C:", "D:", "X:", "E:"]));
        // E: moved to the end: it goes right after F... no, after the last shown one, X: keeps its neighbour D:
        let after2 = moved(&after, &shown(&after, &now), 1, 3);
        assert_eq!(shown(&after2, &now), v(&["F:", "D:", "E:", "C:"]));
        assert_eq!(shown(&after2, &back), v(&["F:", "D:", "X:", "E:", "C:"]));
    }

    #[test]
    fn new_items_go_to_the_end() {
        let saved = v(&["pictures", "videos", "music"]);
        let now = v(&["videos", "music", "pictures", "books"]);
        assert_eq!(shown(&saved, &now), v(&["pictures", "videos", "music", "books"]));
    }

    #[test]
    fn group_order_and_moves() {
        let mut o = SideOrder::default();
        assert_eq!(o.group_order(), vec!["drives", "libraries", "pinned", "recent", "frequent"]);
        // Libraries to the top (Recent hidden: not shown, keeps its place after Pinned)
        o.move_group(&["drives", "libraries", "pinned"], 1, 0);
        assert_eq!(o.group_order(), vec!["libraries", "drives", "pinned", "recent", "frequent"]);
        // unknown names in the file are ignored, missing ones come after
        let o2 = SideOrder::from_json(&json!({"groups": ["pinned", "bogus", "pinned"]}));
        assert_eq!(o2.group_order(), vec!["pinned", "drives", "libraries", "recent", "frequent"]);
        // a hidden group keeps its neighbours: Drives hidden, Pinned moved above Libraries
        let mut o3 = SideOrder::default();
        o3.move_group(&["libraries", "pinned", "recent"], 1, 0);
        assert_eq!(o3.group_order(), vec!["drives", "pinned", "libraries", "recent", "frequent"]);
    }

    #[test]
    fn json_round_trip_and_bad_input() {
        let mut o = SideOrder::default();
        o.move_group(&GROUPS, 2, 0);
        o.move_item("drives", &v(&["C:", "D:"]), 1, 0);
        o.move_item("pinned", &v(&["c:\\users\\a\\desktop", "bin"]), 1, 0);
        let back = SideOrder::from_json(&o.to_json());
        assert_eq!(back, o);
        assert_eq!(back.drives, v(&["D:", "C:"]));
        assert_eq!(SideOrder::from_json(&json!(null)), SideOrder::default());
        assert_eq!(SideOrder::from_json(&json!({"drives": "C:", "pinned": [1, "", "x"]})).pinned, v(&["x"]));
        // "recent" has no item order
        o.move_item("recent", &v(&["a", "b"]), 1, 0);
        assert!(o.list("recent").is_none());
    }

    #[test]
    fn prune_forgets_removed_ones() {
        let mut o = SideOrder { pinned: v(&["a", "b", "c"]), ..Default::default() };
        assert!(o.prune("pinned", &v(&["c", "a"])));
        assert_eq!(o.pinned, v(&["a", "c"]));
        assert!(!o.prune("pinned", &v(&["a", "c"])));
    }

    #[test]
    fn keys() {
        assert_eq!(drive_key("c:\\"), "C:");
        assert_eq!(drive_key("D:"), "D:");
        assert_eq!(drive_key("\\\\Server\\Share\\"), "\\\\server\\share");
        assert_eq!(path_key("C:\\Users\\Me\\Desktop\\"), "c:\\users\\me\\desktop");
        assert_eq!(path_key("E:/"), "e:\\");
    }

    #[test]
    fn drop_slot_by_middles() {
        let others = [(0.0, 46.0), (46.0, 46.0), (92.0, 46.0)];
        assert_eq!(drop_slot(&others, 10.0), 0);
        assert_eq!(drop_slot(&others, 24.0), 1);
        assert_eq!(drop_slot(&others, 70.0), 2);
        assert_eq!(drop_slot(&others, 500.0), 3);
    }
}
