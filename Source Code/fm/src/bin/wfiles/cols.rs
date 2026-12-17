//! Details-view columns, custom Windows metadata columns (`IPropertyStore`), per-library column profiles,
//! and the "Choose columns" dialog.
//!
//! Metadata values load asynchronously on a single COM worker thread (LIFO so currently visible rows
//! populate first) and are cached by `(path, modified, size)` so opening folders stays instant.
use fmcore::libraries::LibProfile;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

/// Every column Details view can show. `Name` is always column 0 and cannot be hidden.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ColId {
    Name,
    DateModified,
    Type,
    Size,
    DateCreated,
    Title,
    Artist,
    Album,
    AlbumArtist,
    Track,
    Duration,
    Genre,
    Year,
    Bitrate,
    Dimensions,
    DateTaken,
    CameraModel,
    Authors,
    Pages,
    Tags,
    Folder,
}

impl ColId {
    /// All toggleable columns (everything after `Name`), in Windows Explorer order.
    pub const EXTRA: &'static [ColId] = &[
        ColId::DateModified,
        ColId::Type,
        ColId::Size,
        ColId::DateCreated,
        ColId::Title,
        ColId::Artist,
        ColId::Album,
        ColId::AlbumArtist,
        ColId::Track,
        ColId::Duration,
        ColId::Genre,
        ColId::Year,
        ColId::Bitrate,
        ColId::Dimensions,
        ColId::DateTaken,
        ColId::CameraModel,
        ColId::Authors,
        ColId::Pages,
        ColId::Tags,
        ColId::Folder,
    ];

    pub fn key(self) -> &'static str {
        match self {
            ColId::Name => "name",
            ColId::DateModified => "date",
            ColId::Type => "type",
            ColId::Size => "size",
            ColId::DateCreated => "date_created",
            ColId::Title => "title",
            ColId::Artist => "artist",
            ColId::Album => "album",
            ColId::AlbumArtist => "album_artist",
            ColId::Track => "track",
            ColId::Duration => "duration",
            ColId::Genre => "genre",
            ColId::Year => "year",
            ColId::Bitrate => "bitrate",
            ColId::Dimensions => "dimensions",
            ColId::DateTaken => "date_taken",
            ColId::CameraModel => "camera_model",
            ColId::Authors => "authors",
            ColId::Pages => "pages",
            ColId::Tags => "tags",
            ColId::Folder => "folder",
        }
    }

    pub fn from_key(s: &str) -> Option<ColId> {
        match s {
            "name" => Some(ColId::Name),
            "date" | "date_modified" => Some(ColId::DateModified),
            "type" => Some(ColId::Type),
            "size" => Some(ColId::Size),
            "date_created" => Some(ColId::DateCreated),
            "title" => Some(ColId::Title),
            "artist" | "artists" => Some(ColId::Artist),
            "album" => Some(ColId::Album),
            "album_artist" => Some(ColId::AlbumArtist),
            "track" => Some(ColId::Track),
            "duration" | "length" => Some(ColId::Duration),
            "genre" => Some(ColId::Genre),
            "year" => Some(ColId::Year),
            "bitrate" => Some(ColId::Bitrate),
            "dimensions" => Some(ColId::Dimensions),
            "date_taken" => Some(ColId::DateTaken),
            "camera_model" => Some(ColId::CameraModel),
            "authors" => Some(ColId::Authors),
            "pages" => Some(ColId::Pages),
            "tags" => Some(ColId::Tags),
            "folder" => Some(ColId::Folder),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ColId::Name => "Name",
            ColId::DateModified => "Date modified",
            ColId::Type => "Type",
            ColId::Size => "Size",
            ColId::DateCreated => "Date created",
            ColId::Title => "Title",
            ColId::Artist => "Artists",
            ColId::Album => "Album",
            ColId::AlbumArtist => "Album artist",
            ColId::Track => "#",
            ColId::Duration => "Length",
            ColId::Genre => "Genre",
            ColId::Year => "Year",
            ColId::Bitrate => "Bit rate",
            ColId::Dimensions => "Dimensions",
            ColId::DateTaken => "Date taken",
            ColId::CameraModel => "Camera model",
            ColId::Authors => "Authors",
            ColId::Pages => "Pages",
            ColId::Tags => "Tags",
            ColId::Folder => "Folder",
        }
    }

    /// Windows Property System canonical key, or `None` for instant built-in columns.
    pub fn prop_key(self) -> Option<&'static str> {
        match self {
            ColId::DateCreated => Some("System.DateCreated"),
            ColId::Title => Some("System.Title"),
            ColId::Artist => Some("System.Music.Artist"),
            ColId::Album => Some("System.Music.AlbumTitle"),
            ColId::AlbumArtist => Some("System.Music.AlbumArtist"),
            ColId::Track => Some("System.Music.TrackNumber"),
            ColId::Duration => Some("System.Media.Duration"),
            ColId::Genre => Some("System.Music.Genre"),
            ColId::Year => Some("System.Media.Year"),
            ColId::Bitrate => Some("System.Audio.EncodingBitrate"),
            ColId::Dimensions => Some("System.Image.Dimensions"),
            ColId::DateTaken => Some("System.Photo.DateTaken"),
            ColId::CameraModel => Some("System.Photo.CameraModel"),
            ColId::Authors => Some("System.Author"),
            ColId::Pages => Some("System.Document.PageCount"),
            ColId::Tags => Some("System.Keywords"),
            _ => None,
        }
    }

    pub fn default_width(self) -> f32 {
        match self {
            ColId::Name => 280.0,
            ColId::DateModified => 136.0,
            ColId::Type => 120.0,
            ColId::Size => 84.0,
            ColId::DateCreated => 136.0,
            ColId::Title => 140.0,
            ColId::Artist => 120.0,
            ColId::Album => 130.0,
            ColId::AlbumArtist => 120.0,
            ColId::Track => 44.0,
            ColId::Duration => 66.0,
            ColId::Genre => 110.0,
            ColId::Year => 64.0,
            ColId::Bitrate => 88.0,
            ColId::Dimensions => 100.0,
            ColId::DateTaken => 136.0,
            ColId::CameraModel => 135.0,
            ColId::Authors => 150.0,
            ColId::Pages => 68.0,
            ColId::Tags => 140.0,
            ColId::Folder => 220.0,
        }
    }

    pub fn min_width(self) -> f32 {
        match self {
            ColId::Name => crate::look::NAME_MIN,
            ColId::Track | ColId::Year | ColId::Pages => 36.0,
            _ => crate::look::COL_MIN,
        }
    }

    pub fn max_width(self) -> f32 {
        if self == ColId::Name { crate::look::NAME_MAX } else { crate::look::COL_MAX }
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Option<ColId> {
        if v == 0 {
            return Some(ColId::Name);
        }
        Self::EXTRA.get((v - 1) as usize).copied()
    }
}

// ------------------------------------------------------------------ widths and places

/// Space between two columns; the divider stands in its middle.
pub const COL_GAP: f32 = 24.0;
/// Space left of the first column.
const COL_LEAD: f32 = 10.0;
/// Name gives way to a narrower window down to this, then the list scrolls sideways.
const NAME_FLOOR: f32 = 280.0;

/// The kinds of list that keep their own column widths: folders (and search results), the Recycle Bin, a library's
/// list of folders, and the five library profiles.
pub const VIEWS: [&str; 8] = ["folder", "bin", "lib_list", "general", "music", "videos", "pictures", "documents"];

/// Name's width once it or any other column was sized by hand: `w` in a list with `room` for columns. A wider or
/// narrower window goes to Name alone, never under `floor`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NameW {
    pub w: f32,
    pub room: f32,
    pub floor: f32,
}

/// The column widths of one kind of view. Columns never sized keep their default; until the first change Name takes
/// what the list has left, but for some free space on the right of the last column, so a column can be made wider
/// before the list has to scroll.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColView {
    pub w: HashMap<ColId, f32>,
    pub name: Option<NameW>,
}

/// One column's place: (column, left edge from the list's left side, width).
pub type Cell = (ColId, f32, f32);

fn room(width: f32) -> f32 {
    width - COL_LEAD - COL_GAP
}

impl ColView {
    pub fn new(view: &str) -> ColView {
        // the Recycle Bin shows where an item came from in the Type column: a path
        let w = if view == "bin" { HashMap::from([(ColId::Type, 220.0)]) } else { HashMap::new() };
        ColView { w, name: None }
    }

    fn col_w(&self, c: ColId) -> f32 {
        self.w.get(&c).copied().unwrap_or(c.default_width())
    }

    /// The room all columns but Name take, with the gap before each.
    fn others(&self, cols: &[ColId]) -> f32 {
        cols.iter().skip(1).map(|&c| self.col_w(c) + COL_GAP).sum()
    }

    /// Name's width in a list `width` wide.
    pub fn name_w(&self, cols: &[ColId], width: f32) -> f32 {
        match self.name {
            None => {
                let left = room(width) - self.others(cols);
                (left - ((left - 360.0) / 2.0).clamp(0.0, 160.0)).floor().max(NAME_FLOOR)
            }
            Some(n) => (n.w + room(width) - n.room).max(n.floor),
        }
    }

    /// Every column's place (not scrolled) and the width of them all.
    pub fn lay(&self, cols: &[ColId], width: f32) -> (Vec<Cell>, f32) {
        let mut x = COL_LEAD;
        let cells = cols
            .iter()
            .map(|&c| {
                let w = if c == ColId::Name { self.name_w(cols, width) } else { self.col_w(c) };
                let cell = (c, x, w);
                x += w + COL_GAP;
                cell
            })
            .collect();
        (cells, x)
    }

    /// Set one width. Only the columns right of it move: Name keeps the width it has now.
    pub fn set_w(&mut self, cols: &[ColId], width: f32, c: ColId, w: f32) {
        let w = w.clamp(c.min_width(), c.max_width());
        let (now, o) = (self.name_w(cols, width), self.others(cols));
        let name = if c == ColId::Name { w } else { now };
        if c == ColId::Name || self.name.is_none() {
            // wider than the list: that is its width until the window has room for all of them
            let over = name + o > room(width);
            let floor = if over && c == ColId::Name { name } else { name.min(NAME_FLOOR) };
            self.name = Some(NameW { w: name, room: room(width).max(name + o), floor });
        }
        if c != ColId::Name {
            self.w.insert(c, w);
        }
    }

    /// A column was added: what does not fit any more comes out of Name, as far as Name can give it.
    pub fn make_room(&mut self, cols: &[ColId], width: f32) {
        let name = self.name_w(cols, width);
        let over = name + self.others(cols) - room(width);
        if let Some(n) = self.name.as_mut()
            && over > 0.0
            && name > NAME_FLOOR
        {
            let w = (name - over).max(NAME_FLOOR);
            *n = NameW { w, room: room(width), floor: NAME_FLOOR };
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        let r = |x: f32| (x as f64 * 100.0).round() / 100.0;
        let mut m: serde_json::Map<String, serde_json::Value> = self.w.iter().map(|(c, w)| (c.key().to_string(), r(*w).into())).collect();
        if let Some(n) = self.name {
            m.insert("name".into(), serde_json::json!([r(n.w), r(n.room), r(n.floor)]));
        }
        m.into()
    }

    pub fn from_json(view: &str, v: &serde_json::Value) -> ColView {
        let mut out = ColView::new(view);
        for (k, x) in v.as_object().into_iter().flatten() {
            let Some(c) = ColId::from_key(k) else { continue };
            if c == ColId::Name {
                let n: Vec<f32> = x.as_array().into_iter().flatten().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
                if let [w, room, floor] = n[..] {
                    let w = w.clamp(c.min_width(), c.max_width());
                    out.name = Some(NameW { w, room: room.clamp(0.0, 20000.0), floor: floor.clamp(c.min_width(), w) });
                }
            } else if let Some(w) = x.as_f64() {
                out.w.insert(c, (w as f32).clamp(c.min_width(), c.max_width()));
            }
        }
        out
    }
}

/// The order while the header of `col` is dragged with its left edge at `left`: it changes place with a neighbour once
/// its own leading edge passes that neighbour's middle. Name stays first. None: nothing changes.
pub fn reorder(cells: &[Cell], col: ColId, left: f32) -> Option<Vec<ColId>> {
    let i = cells.iter().position(|c| c.0 == col).filter(|i| *i > 0)?;
    let right = left + cells[i].2;
    let mid = |j: usize| cells[j].1 + cells[j].2 / 2.0;
    let mut j = i;
    while j + 1 < cells.len() && right > mid(j + 1) {
        j += 1;
    }
    if j == i {
        while j > 1 && left < mid(j - 1) {
            j -= 1;
        }
    }
    (j != i).then(|| {
        let mut out: Vec<ColId> = cells.iter().map(|c| c.0).collect();
        out.remove(i);
        out.insert(j, col);
        out
    })
}

/// Default columns for a library profile (when viewing its files, before user customization).
pub fn profile_defaults(profile: Option<LibProfile>) -> Vec<ColId> {
    match profile {
        Some(LibProfile::Music) => vec![ColId::Name, ColId::Track, ColId::Title, ColId::Artist, ColId::Album, ColId::Duration, ColId::Size],
        Some(LibProfile::Videos) => vec![ColId::Name, ColId::Duration, ColId::Dimensions, ColId::DateModified, ColId::Size],
        Some(LibProfile::Pictures) => vec![ColId::Name, ColId::DateTaken, ColId::Dimensions, ColId::Size, ColId::DateModified],
        Some(LibProfile::Documents) => vec![ColId::Name, ColId::Authors, ColId::Pages, ColId::DateModified, ColId::Size],
        _ => vec![ColId::Name, ColId::DateModified, ColId::Size],
    }
}

/// Quick-toggle columns offered right inside the column-header context menu, tailored to the current view.
pub fn quick_menu_cols(profile: Option<LibProfile>) -> &'static [ColId] {
    match profile {
        Some(LibProfile::Music) => &[ColId::Track, ColId::Title, ColId::Artist, ColId::Album, ColId::AlbumArtist, ColId::Duration, ColId::Genre, ColId::Year, ColId::Bitrate, ColId::DateModified, ColId::Size],
        Some(LibProfile::Videos) => &[ColId::Duration, ColId::Dimensions, ColId::Title, ColId::Year, ColId::DateModified, ColId::Type, ColId::Size],
        Some(LibProfile::Pictures) => &[ColId::DateTaken, ColId::Dimensions, ColId::CameraModel, ColId::Tags, ColId::DateModified, ColId::Type, ColId::Size],
        Some(LibProfile::Documents) => &[ColId::Authors, ColId::Title, ColId::Pages, ColId::Tags, ColId::DateCreated, ColId::DateModified, ColId::Type, ColId::Size],
        _ => &[ColId::DateModified, ColId::Type, ColId::Size, ColId::DateCreated, ColId::Title, ColId::Artist, ColId::Album, ColId::Duration, ColId::Dimensions, ColId::Authors],
    }
}

/// Parse a saved list of column keys, guaranteeing `Name` is always first and no duplicates appear.
pub fn parse_cols(keys: &[String]) -> Vec<ColId> {
    let mut out = vec![ColId::Name];
    for k in keys {
        if let Some(c) = ColId::from_key(k)
            && c != ColId::Name
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    out
}

/// Natural / numeric-aware comparison of two formatted metadata strings for sorting.
pub fn cmp_meta(col: ColId, a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    let first_num = |s: &str| -> Option<u64> {
        let digits: String = s.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit()).collect();
        digits.parse().ok()
    };
    match col {
        ColId::Track | ColId::Year | ColId::Pages | ColId::Bitrate => {
            if let (Some(na), Some(nb)) = (first_num(a), first_num(b)) {
                return na.cmp(&nb);
            }
        }
        ColId::Duration => {
            let secs = |s: &str| -> Option<u64> {
                let mut acc = 0u64;
                let mut any = false;
                for part in s.split(':') {
                    let n = part.trim().parse::<u64>().ok()?;
                    acc = acc * 60 + n;
                    any = true;
                }
                any.then_some(acc)
            };
            if let (Some(sa), Some(sb)) = (secs(a), secs(b)) {
                return sa.cmp(&sb);
            }
        }
        ColId::Dimensions => {
            let area = |s: &str| -> Option<u64> {
                let mut it = s.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty());
                let w: u64 = it.next()?.parse().ok()?;
                let h: u64 = it.next()?.parse().ok()?;
                Some(w.saturating_mul(h))
            };
            if let (Some(aa), Some(ab)) = (area(a), area(b)) {
                return aa.cmp(&ab);
            }
        }
        _ => {}
    }
    fmcore::list::natural_cmp(a, b)
}

// ------------------------------------------------------------------ async metadata loader

/// Cache key for one file's metadata values.
pub type MetaKey = (PathBuf, u64, Option<u64>);

/// One queued metadata read: file key + exact set of property keys to read.
pub type MetaJob = (MetaKey, Vec<&'static str>);
pub type MetaQueue = Arc<(Mutex<Vec<MetaJob>>, Condvar)>;

pub const META_CACHE_MAX: usize = 4096;

#[derive(Default)]
pub struct MetaCache {
    pub q: MetaQueue,
    /// cached values: file key -> (canonical prop key -> formatted value)
    pub done: HashMap<MetaKey, HashMap<String, String>>,
    /// which (file key, prop key) pairs have already been requested or completed
    pub asked: HashSet<(MetaKey, &'static str)>,
    /// the newest read of each file: its values stay on screen while a changed file is read again
    pub newest: HashMap<PathBuf, MetaKey>,
    /// files whose values were changed (`changed`) and not read again yet
    pub stale: HashSet<PathBuf>,
}

impl MetaCache {
    /// Look up one metadata value for `path`, scheduling a background read of all needed `req_keys`
    /// if it has not been requested yet.
    pub fn get_or_ask(&mut self, path: &Path, modified: u64, size: Option<u64>, col: ColId, req_keys: &[&'static str]) -> Option<&str> {
        let pk = col.prop_key()?;
        let mk: MetaKey = (path.to_path_buf(), modified, size);
        if !self.stale.contains(path) && self.done.get(&mk).is_some_and(|m| m.contains_key(pk)) {
            return self.done[&mk].get(pk).map(|v| v.as_str());
        }
        // Only queue keys not yet asked for this file
        let mut missing = vec![];
        for &k in req_keys {
            if self.asked.insert((mk.clone(), k)) {
                missing.push(k);
            }
        }
        if !missing.is_empty() {
            let (m, cv) = &*self.q;
            if let Ok(mut g) = m.lock() {
                // Keep queue bounded so rapid scrolling never builds a huge backlog of stale off-screen rows
                if g.len() > 512 {
                    // dropped rows are asked for again when they are back on screen
                    for (k, keys) in g.drain(0..256) {
                        for p in keys {
                            self.asked.remove(&(k.clone(), p));
                        }
                    }
                }
                g.push((mk, missing));
                cv.notify_one();
            }
        }
        // until the new values are here: the ones this file had
        self.done.get(self.newest.get(path)?)?.get(pk).map(|v| v.as_str())
    }

    /// The file's properties were written: read them again, whatever time and size the list still has for it (a
    /// library's come from Everything, which hears of a change a moment later).
    pub fn changed(&mut self, path: &Path) {
        self.asked.retain(|(k, _)| k.0 != path);
        self.stale.insert(path.to_path_buf());
    }

    /// Merge completed metadata values for one file.
    pub fn insert(&mut self, key: MetaKey, keys: Vec<&'static str>, vals: HashMap<String, String>) {
        if self.done.len() >= META_CACHE_MAX && !self.done.contains_key(&key) {
            self.done.clear();
            self.asked.clear();
            self.newest.clear();
        }
        self.stale.remove(&key.0);
        if let Some(old) = self.newest.insert(key.0.clone(), key.clone())
            && old != key
        {
            self.done.remove(&old);
            self.asked.retain(|(k, _)| *k != old);
        }
        let entry = self.done.entry(key).or_default();
        for k in keys {
            let v = vals.get(k).cloned().unwrap_or_default();
            entry.insert(k.to_string(), v);
        }
    }

    /// Look up an already-cached metadata value without queuing work (used for sorting).
    pub fn peek(&self, path: &Path, modified: u64, size: Option<u64>, col: ColId) -> &str {
        let Some(pk) = col.prop_key() else { return "" };
        self.done.get(&(path.to_path_buf(), modified, size)).and_then(|m| m.get(pk)).map(|s| s.as_str()).unwrap_or("")
    }
}

/// Start the background metadata worker thread (one COM apartment, LIFO visible-first).
pub fn start_meta_worker(q: MetaQueue, done: impl Fn(MetaKey, Vec<&'static str>, HashMap<String, String>) + Send + 'static) {
    std::thread::spawn(move || {
        let _c = fmcore::util::com();
        loop {
            let (mk, keys) = {
                let (m, cv) = &*q;
                let mut g = m.lock().unwrap();
                while g.is_empty() {
                    g = cv.wait(g).unwrap();
                }
                // LIFO: visible rows painted most recently load first
                g.pop().unwrap()
            };
            let vals = fmcore::props::read_values(&mk.0, &keys);
            done(mk, keys, vals);
        }
    });
}

/// Modal "Choose columns" dialog state (opened via "More..." in the column header menu).
#[derive(Clone, Debug)]
pub struct ColChooser {
    /// Target profile key (`None` = general folders, `Some("music")` etc. = library profile).
    pub profile: Option<LibProfile>,
    /// Ordered list of (column, enabled). `Name` is implicit at index 0 and not listed here.
    pub rows: Vec<(ColId, bool)>,
    pub selected: usize,
    pub scroll: usize,
}

impl ColChooser {
    pub fn open(profile: Option<LibProfile>, active: &[ColId]) -> Self {
        let mut rows = vec![];
        for &c in active {
            if c != ColId::Name && !rows.iter().any(|(x, _)| *x == c) {
                rows.push((c, true));
            }
        }
        for &c in ColId::EXTRA {
            if !rows.iter().any(|(x, _)| *x == c) {
                rows.push((c, false));
            }
        }
        ColChooser { profile, rows, selected: 0, scroll: 0 }
    }

    pub fn result_cols(&self) -> Vec<ColId> {
        let mut out = vec![ColId::Name];
        for &(c, on) in &self.rows {
            if on && !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }

    pub fn move_selected(&mut self, dir: i32) {
        let n = self.rows.len();
        if n < 2 {
            return;
        }
        let i = self.selected;
        if dir < 0 && i > 0 {
            self.rows.swap(i, i - 1);
            self.selected = i - 1;
        } else if dir > 0 && i + 1 < n {
            self.rows.swap(i, i + 1);
            self.selected = i + 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOUR: [ColId; 4] = [ColId::Name, ColId::DateModified, ColId::Type, ColId::Size];

    fn edge(c: &Cell) -> f32 {
        c.1 + c.2 + COL_GAP / 2.0
    }

    #[test]
    fn a_dragged_edge_follows_the_mouse_and_left_columns_stay() {
        let mut v = ColView::new("folder");
        let (a, total) = v.lay(&FOUR, 1200.0);
        // untouched: some free space on the right, none of it in a narrow list
        assert_eq!(total, 1040.0);
        assert_eq!(v.lay(&FOUR, 760.0).1, 760.0);
        // every column's edge, wider and narrower, step by step as the pointer moves
        for c in FOUR {
            let i = FOUR.iter().position(|x| *x == c).unwrap();
            for d in [1.0, 7.0, 40.0, 13.0, -9.0, -20.0] {
                let mut w = v.clone();
                let (b, _) = w.lay(&FOUR, 1200.0);
                w.set_w(&FOUR, 1200.0, c, b[i].2 + d * 0.5);
                w.set_w(&FOUR, 1200.0, c, b[i].2 + d);
                let (n, _) = w.lay(&FOUR, 1200.0);
                assert!((edge(&n[i]) - edge(&b[i]) - d).abs() < 0.01, "{c:?} {d}");
                assert_eq!(n[..i], b[..i], "left of {c:?}");
                for j in i + 1..4 {
                    assert!((n[j].1 - b[j].1 - d).abs() < 0.01 && n[j].2 == b[j].2, "right of {c:?}");
                }
            }
        }
        // free space stays on the right of the last column
        v.set_w(&FOUR, 1200.0, ColId::Type, 60.0);
        let (n, total) = v.lay(&FOUR, 1200.0);
        assert_eq!((n[0], n[1]), (a[0], a[1]));
        assert_eq!(total, 980.0);
        // and a column wider than the list scrolls: Name does not give way
        v.set_w(&FOUR, 1200.0, ColId::Type, 400.0);
        let (n, total) = v.lay(&FOUR, 1200.0);
        assert_eq!(n[0], a[0]);
        assert_eq!(total, 1320.0);
    }

    #[test]
    fn a_window_resize_goes_to_name_alone() {
        let mut v = ColView::new("folder");
        v.set_w(&FOUR, 1200.0, ColId::Size, 60.0);
        let (a, t0) = v.lay(&FOUR, 1200.0);
        let (b, t1) = v.lay(&FOUR, 1350.0);
        assert_eq!(b[0].2, a[0].2 + 150.0);
        assert_eq!(t1 - t0, 150.0);
        for i in 1..4 {
            assert_eq!(b[i].2, a[i].2);
        }
        // down to its floor, then the list scrolls
        assert_eq!(v.lay(&FOUR, 500.0).0[0].2, NAME_FLOOR);
        assert!(v.lay(&FOUR, 500.0).1 > 500.0);
        // Name made narrower by hand: free space on the right, and the window still goes to Name
        v.set_w(&FOUR, 1200.0, ColId::Name, 200.0);
        assert_eq!(v.lay(&FOUR, 1200.0).0[0].2, 200.0);
        assert_eq!(v.lay(&FOUR, 1250.0).0[0].2, 250.0);
        assert_eq!(v.lay(&FOUR, 1100.0).0[0].2, 200.0);
        // Name made wider than a narrow list (a split pane): it keeps that width there, and fits a wide window
        v.set_w(&FOUR, 600.0, ColId::Name, 420.0);
        assert_eq!(v.lay(&FOUR, 600.0).0[0].2, 420.0);
        assert_eq!(v.lay(&FOUR, 1200.0).1, 1200.0);
    }

    #[test]
    fn added_columns_take_their_room_from_name() {
        let three = [ColId::Name, ColId::DateModified, ColId::Size];
        let mut v = ColView::new("folder");
        v.set_w(&three, 1000.0, ColId::Size, 84.0);
        let name = v.name_w(&three, 1000.0);
        // it fits into the free space
        v.make_room(&FOUR, 1000.0);
        assert_eq!(v.name_w(&FOUR, 1000.0), name);
        // it does not
        v.set_w(&three, 1000.0, ColId::Size, 244.0);
        assert_eq!(v.name_w(&three, 1000.0), name);
        v.make_room(&FOUR, 1000.0);
        assert!(v.name_w(&FOUR, 1000.0) < name);
        assert_eq!(v.lay(&FOUR, 1000.0).1, 1000.0);
    }

    #[test]
    fn a_dragged_header_changes_places_once_and_name_stays_first() {
        let v = ColView::new("folder");
        let (c, _) = v.lay(&FOUR, 1200.0);
        assert_eq!(reorder(&c, ColId::Name, 600.0), None);
        assert_eq!(reorder(&c, ColId::DateModified, c[1].1 + 5.0), None);
        // past the middle of Type
        let left = c[2].1 + c[2].2 / 2.0 - c[1].2 + 1.0;
        let o = reorder(&c, ColId::DateModified, left).unwrap();
        assert_eq!(o, [ColId::Name, ColId::Type, ColId::DateModified, ColId::Size]);
        // it stays there with the pointer at the same place (no flicker)
        assert_eq!(reorder(&v.lay(&o, 1200.0).0, ColId::DateModified, left), None);
        // and all the way: last, or first after Name
        assert_eq!(reorder(&c, ColId::DateModified, 5000.0).unwrap()[3], ColId::DateModified);
        assert_eq!(reorder(&c, ColId::Size, -5000.0).unwrap()[..2], [ColId::Name, ColId::Size]);
    }

    #[test]
    fn column_keys_round_trip_and_profiles_adapt() {
        for &c in ColId::EXTRA {
            assert_eq!(ColId::from_key(c.key()), Some(c));
            assert_eq!(ColId::from_u8(c.to_u8()), Some(c));
        }
        assert_eq!(ColId::from_u8(0), Some(ColId::Name));
        let m = profile_defaults(Some(LibProfile::Music));
        assert!(m.contains(&ColId::Artist) && m.contains(&ColId::Album) && m.contains(&ColId::Duration));
        let p = profile_defaults(Some(LibProfile::Pictures));
        assert!(p.contains(&ColId::DateTaken) && p.contains(&ColId::Dimensions));
        let v = profile_defaults(Some(LibProfile::Videos));
        assert!(v.contains(&ColId::Duration) && v.contains(&ColId::Dimensions));
        let d = profile_defaults(Some(LibProfile::Documents));
        assert!(d.contains(&ColId::Authors) && d.contains(&ColId::Pages));
    }

    #[test]
    fn edited_metadata_is_read_again_and_the_old_value_stays_until_then() {
        let keys = ["System.Title", "System.Music.Artist"];
        let p = Path::new("D:\\m\\a.mp3");
        let mut m = MetaCache::default();
        let queued = |m: &MetaCache| std::mem::take(&mut *m.q.0.lock().unwrap()).len();
        assert_eq!(m.get_or_ask(p, 1, Some(9), ColId::Title, &keys), None);
        assert_eq!(queued(&m), 1);
        m.insert((p.into(), 1, Some(9)), keys.to_vec(), HashMap::from([("System.Title".to_string(), "old".to_string())]));
        assert_eq!(m.get_or_ask(p, 1, Some(9), ColId::Title, &keys), Some("old"));
        assert_eq!(m.get_or_ask(p, 1, Some(9), ColId::Artist, &keys), Some(""));
        assert_eq!(queued(&m), 0);
        // written in the Details pane, the list still has the old time and size
        m.changed(p);
        assert_eq!(m.get_or_ask(p, 1, Some(9), ColId::Title, &keys), Some("old"));
        assert_eq!(m.get_or_ask(p, 1, Some(9), ColId::Artist, &keys), Some(""));
        assert_eq!(queued(&m), 1);
        m.insert((p.into(), 1, Some(9)), keys.to_vec(), HashMap::from([("System.Title".to_string(), "new".to_string())]));
        assert_eq!(m.get_or_ask(p, 1, Some(9), ColId::Title, &keys), Some("new"));
        // then the list hears of the new time and size: read once more, nothing goes blank
        assert_eq!(m.get_or_ask(p, 2, Some(10), ColId::Title, &keys), Some("new"));
        assert_eq!(queued(&m), 1);
        m.insert((p.into(), 2, Some(10)), keys.to_vec(), HashMap::from([("System.Title".to_string(), "new".to_string())]));
        assert_eq!((m.done.len(), m.newest.len(), m.stale.len()), (1, 1, 0));
    }

    #[test]
    fn rows_dropped_from_a_long_queue_are_asked_again() {
        let keys = ["System.Title"];
        let mut m = MetaCache::default();
        let path = |i: usize| PathBuf::from(format!("D:\\m\\{i}.mp3"));
        for i in 0..600 {
            m.get_or_ask(&path(i), 1, None, ColId::Title, &keys);
        }
        m.q.0.lock().unwrap().clear();
        m.get_or_ask(&path(0), 1, None, ColId::Title, &keys);
        assert_eq!(m.q.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn meta_sorting_understands_numbers_durations_and_dimensions() {
        use std::cmp::Ordering;
        assert_eq!(cmp_meta(ColId::Track, "2", "10"), Ordering::Less);
        assert_eq!(cmp_meta(ColId::Duration, "00:03:10", "00:12:00"), Ordering::Less);
        assert_eq!(cmp_meta(ColId::Dimensions, "1280 x 720", "1920 x 1080"), Ordering::Less);
        assert_eq!(cmp_meta(ColId::Artist, "", "Bach"), Ordering::Greater);
    }
}
