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

    pub fn right_aligned(self) -> bool {
        matches!(self, ColId::Size | ColId::Track | ColId::Duration | ColId::Year | ColId::Bitrate | ColId::Pages)
    }

    pub fn default_width(self) -> f32 {
        match self {
            ColId::Name => 280.0,
            ColId::DateModified => 150.0,
            ColId::Type => 130.0,
            ColId::Size => 92.0,
            ColId::DateCreated => 150.0,
            ColId::Title => 180.0,
            ColId::Artist => 155.0,
            ColId::Album => 155.0,
            ColId::AlbumArtist => 140.0,
            ColId::Track => 48.0,
            ColId::Duration => 78.0,
            ColId::Genre => 110.0,
            ColId::Year => 64.0,
            ColId::Bitrate => 88.0,
            ColId::Dimensions => 118.0,
            ColId::DateTaken => 150.0,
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
            ColId::Track | ColId::Year | ColId::Pages => 44.0,
            _ => crate::look::COL_MIN,
        }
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
}

impl MetaCache {
    /// Look up one metadata value for `path`, scheduling a background read of all needed `req_keys`
    /// if it has not been requested yet.
    pub fn get_or_ask(&mut self, path: &Path, modified: u64, size: Option<u64>, col: ColId, req_keys: &[&'static str]) -> Option<&str> {
        let pk = col.prop_key()?;
        let mk: MetaKey = (path.to_path_buf(), modified, size);
        if let Some(map) = self.done.get(&mk)
            && let Some(val) = map.get(pk)
        {
            return Some(val.as_str());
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
                    g.drain(0..256);
                }
                g.push((mk, missing));
                cv.notify_one();
            }
        }
        None
    }

    /// Merge completed metadata values for one file.
    pub fn insert(&mut self, key: MetaKey, keys: Vec<&'static str>, vals: HashMap<String, String>) {
        if self.done.len() >= META_CACHE_MAX && !self.done.contains_key(&key) {
            self.done.clear();
            self.asked.clear();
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
    fn meta_sorting_understands_numbers_durations_and_dimensions() {
        use std::cmp::Ordering;
        assert_eq!(cmp_meta(ColId::Track, "2", "10"), Ordering::Less);
        assert_eq!(cmp_meta(ColId::Duration, "00:03:10", "00:12:00"), Ordering::Less);
        assert_eq!(cmp_meta(ColId::Dimensions, "1280 x 720", "1920 x 1080"), Ordering::Less);
        assert_eq!(cmp_meta(ColId::Artist, "", "Bach"), Ordering::Greater);
    }
}
