//! What the window shows: locations, items, panes (with history, selection, search), tabs.
use crate::ficons::{Kind, kind_of};
use crate::fmt::Field;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Debug, PartialEq)]
pub enum Loc {
    Folder(PathBuf),
    ThisPc,
    RecycleBin,
    Settings,
    Cleanup,
    /// a library (its id): every folder of the PC that holds its kind of file; with a folder, that folder's files
    /// of that kind only
    Lib(String, Option<PathBuf>),
    /// inside an archive (the archive file, the folder inside it with `/`; "" = its top), read with our own engine
    Archive(PathBuf, String),
    /// one sidebar group as its own page, like a virtual folder (0 Recent, 1 Frequent, 2 Pinned, 3 Libraries;
    /// Sajjad, 2026-12-08: a group's title opens its own page, not This PC at that tab)
    Quick(u8),
}

impl Loc {
    pub fn title(&self) -> String {
        match self {
            Loc::Folder(p) => folder_title(p),
            Loc::ThisPc => "This PC".into(),
            Loc::RecycleBin => "Recycle Bin".into(),
            Loc::Settings => "Settings".into(),
            Loc::Cleanup => "Cleanup".into(),
            Loc::Lib(_, Some(p)) => folder_title(p),
            Loc::Lib(id, None) => lib_name(id),
            Loc::Quick(k) => ["Recent", "Frequent", "Pinned", "Libraries"].get(*k as usize).unwrap_or(&"Recent").to_string(),
            Loc::Archive(a, inner) => inner.rsplit('/').find(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| folder_title(a)),
        }
    }
    pub fn path(&self) -> Option<&Path> {
        match self {
            Loc::Folder(p) | Loc::Lib(_, Some(p)) => Some(p),
            _ => None,
        }
    }
    pub fn display(&self) -> String {
        match self {
            Loc::Folder(p) if fmcore::phone::is(p) => fmcore::phone::display(p),
            Loc::Folder(p) | Loc::Lib(_, Some(p)) => p.display().to_string(),
            Loc::Archive(a, inner) => crate::arcview::virtual_path(a, inner).display().to_string(),
            other => other.title(),
        }
    }
    /// The library this place belongs to (its list or one of its folders).
    pub fn lib(&self) -> Option<fmcore::libraries::Library> {
        match self {
            Loc::Lib(id, _) => fmcore::libraries::get(id),
            _ => None,
        }
    }
    /// The page that lists a library's folders.
    pub fn is_lib_list(&self) -> bool {
        matches!(self, Loc::Lib(_, None))
    }
}

/// A library's name ("Library" when it was removed meanwhile).
pub fn lib_name(id: &str) -> String {
    fmcore::libraries::get(id).map(|l| l.name).unwrap_or_else(|| "Library".into())
}

/// The path of a library's tile on This PC ("::lib::videos"), and back.
pub const LIB_TILE: &str = "::lib::";
pub fn lib_tile_id(p: &Path) -> Option<String> {
    p.to_str()?.strip_prefix(LIB_TILE).map(|s| s.to_string())
}

/// Segoe Fluent glyph and colour of a library: Videos, Music, Pictures, or the user's own.
pub fn lib_glyph(kind: &str) -> (u32, u32) {
    match kind {
        "videos" => (0xE714, 0x9B4FD6),
        "music" => (0xEC4F, 0xE3562F),
        "pictures" => (0xE91B, 0x2B8FD9),
        "notes" => (0xE70B, 0x3A7BD5),
        "saved" => (0xEBD3, 0x2E9E5B),
        "devices" => (0xE772, 0x2E7DD1),
        "books" => (0xE736, 0xD98A2B),
        "code" => (0xE943, 0x6A6FD8),
        "archive" => (0xE7B8, 0xB0793A),
        "work" => (0xE821, 0x8A6D4B),
        "games" => (0xE7FC, 0xD94A4A),
        "star" => (0xE734, 0xD9A400),
        "heart" => (0xEB51, 0xE0457B),
        "camera" => (0xE722, 0x7A5AF8),
        "cloud" => (0xE753, 0x3B9AE1),
        "home" => (0xE80F, 0x2E9E8E),
        "people" => (0xE716, 0xC2603A),
        "mail" => (0xE715, 0x2F7FD3),
        "globe" => (0xE774, 0x1E9BB0),
        "school" => (0xE7BE, 0x8A5CD1),
        "shop" => (0xE719, 0xD9762B),
        "flag" => (0xE7C1, 0xD94A4A),
        "design" => (0xE790, 0xC54FB5),
        "mic" => (0xE720, 0x5C8A3A),
        "idea" => (0xEA80, 0xD9A400),
        "health" => (0xE95E, 0xD94A6A),
        _ => (0xE8F1, 0x2E9E8E),
    }
}

pub fn folder_title(p: &Path) -> String {
    match p.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => {
            let s = p.to_string_lossy();
            let letter = s.trim_end_matches('\\').to_string();
            drive_label(&letter)
        }
    }
}

/// "Local Disk (C:)" style name for a drive root ("C:"), from the last drive list (painting never waits on a disk).
/// Before the first list only a local fixed disk is asked for its label (instant); a share root keeps its path.
pub fn drive_label(letter: &str) -> String {
    let l = letter.trim_end_matches('\\');
    let b = l.as_bytes();
    if b.len() != 2 || b[1] != b':' {
        return l.to_string();
    }
    if let Some(n) = crate::drives::cached_name(l) {
        return n;
    }
    let w = fmcore::util::wide(format!("{l}\\"));
    let kind = match unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(w.as_ptr())) } {
        2 => "removable",
        4 => "network",
        5 => "cdrom",
        6 => "ramdisk",
        _ => "fixed",
    };
    let mut name = [0u16; 128];
    let ok = kind == "fixed" && unsafe { windows::Win32::Storage::FileSystem::GetVolumeInformationW(windows::core::PCWSTR(w.as_ptr()), Some(&mut name), None, None, None, None) }.is_ok();
    let label = if ok { String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)]) } else { String::new() };
    if label.is_empty() { format!("{} ({l})", crate::drives::generic_name(kind, "")) } else { format!("{label} ({l})") }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: u64,
    pub attrs: u32,
    pub kind: Kind,
    /// search results: the folder shown under the name
    pub folder: String,
    /// search results: UTF-16 ranges of the matched words in the name
    pub hl: Vec<(u32, u32)>,
    /// recycle bin: the record (for restore)
    pub recycled: Option<usize>,
    /// a folder with nothing in it at all (not "0 bytes": that can be empty files or folders)
    pub empty: bool,
    /// a library's folder: how many of the library's files it holds
    pub count: u32,
}

impl Item {
    pub fn from_entry(dir: &Path, e: &fmcore::list::Entry) -> Item {
        let is_dir = e.is_dir();
        Item {
            kind: kind_of(&e.name, is_dir),
            path: dir.join(&e.name),
            name: e.name.clone(),
            is_dir,
            size: if is_dir { None } else { Some(e.size) },
            modified: e.modified,
            attrs: e.attrs,
            folder: String::new(),
            hl: vec![],
            recycled: None,
            empty: false,
            count: 0,
        }
    }
    pub fn from_phone(dir: &Path, e: fmcore::phone::Entry) -> Item {
        Item {
            kind: kind_of(&e.name, e.is_dir),
            path: dir.join(&e.name),
            name: e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
            attrs: 0,
            folder: String::new(),
            hl: vec![],
            recycled: None,
            empty: false,
            count: 0,
        }
    }
    pub fn hidden(&self) -> bool {
        self.attrs & fmcore::util::ATTR_HIDDEN != 0
    }
    pub fn ext(&self) -> String {
        fmcore::util::ext_of(&self.name)
    }
    pub fn is_archive(&self) -> bool {
        let e = self.ext();
        // also the later parts of a set: .002 ..., .r00 ..., .z01 ...
        let part = |p: char| e.len() == 3 && e.starts_with(p) && e[1..].bytes().all(|b| b.is_ascii_digit());
        matches!(e.as_str(), "zip" | "tar" | "tgz" | "gz" | "xz" | "7z" | "rar" | "bz2" | "zst" | "lz4" | "cab" | "tbz2" | "tbz" | "txz" | "tzst")
            || (e.len() == 3 && e.bytes().all(|b| b.is_ascii_digit()))
            || part('r')
            || part('z')
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortCol {
    Name,
    Date,
    Size,
    Type,
    Meta(crate::cols::ColId),
}

impl SortCol {
    pub fn from_col(c: crate::cols::ColId) -> Self {
        use crate::cols::ColId;
        match c {
            ColId::Name => SortCol::Name,
            ColId::DateModified => SortCol::Date,
            ColId::Size => SortCol::Size,
            ColId::Type => SortCol::Type,
            other => SortCol::Meta(other),
        }
    }

    pub fn as_col(self) -> crate::cols::ColId {
        use crate::cols::ColId;
        match self {
            SortCol::Name => ColId::Name,
            SortCol::Date => ColId::DateModified,
            SortCol::Size => ColId::Size,
            SortCol::Type => ColId::Type,
            SortCol::Meta(c) => c,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Details,
    Grid,
}

impl View {
    pub fn name(&self) -> &'static str {
        match self {
            View::Details => "details",
            View::Grid => "grid",
        }
    }
    pub fn from_name(s: &str) -> Option<View> {
        match s {
            "details" => Some(View::Details),
            "grid" | "thumbnails" => Some(View::Grid),
            _ => None,
        }
    }
    /// A view name from saved data: the "Compact list" view is gone (Sajjad, 2026-11-26), so an old "list" /
    /// "compact" entry loads as Details; anything unknown is None.
    pub fn from_saved(s: &str) -> Option<View> {
        match s {
            "list" | "compact" => Some(View::Details),
            _ => View::from_name(s),
        }
    }
}

/// The files a folder's Grid view preview shows, like Windows: its first two pictures (videos when it has none), in
/// the folder's own (name) order, never hidden ones. At most 400 entries are looked at, so a huge folder costs no more.
pub fn peek_files(dir: &Path) -> Vec<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let (mut pics, mut vids) = (vec![], vec![]);
    for e in rd.flatten().take(400) {
        let name = e.file_name().to_string_lossy().into_owned();
        let kind = kind_of(&name, false);
        if !matches!(kind, Kind::Img | Kind::Video) || e.metadata().map(|m| m.file_attributes() & 0x6 != 0 || m.is_dir()).unwrap_or(true) {
            continue;
        }
        if kind == Kind::Img {
            pics.push(e.path());
            if pics.len() == 2 {
                break;
            }
        } else if vids.len() < 2 {
            vids.push(e.path());
        }
    }
    if pics.is_empty() { vids } else { pics }
}

/// The view each folder (or drive) was last shown in, so it opens that way again: `views.json` in the data dir. A
/// folder never set shows Details, so Details is not stored; the oldest choice goes once VIEW_MAX are kept.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewMemory {
    /// (folder key, view), the most recent last
    list: Vec<(String, View)>,
}

pub const VIEW_MAX: usize = 400;

/// "c:\users\me" style key of a place that remembers its view ("c:" for a drive, "::bin" for the Recycle Bin).
fn view_key(loc: &Loc) -> Option<String> {
    match loc {
        Loc::Folder(p) => Some(p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase()).filter(|k| !k.is_empty()),
        Loc::RecycleBin => Some("::bin".into()),
        Loc::Lib(id, None) => Some(format!("::lib:{id}")),
        Loc::Lib(id, Some(p)) => Some(format!("::lib:{id}:{}", p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase())),
        _ => None,
    }
}

impl ViewMemory {
    fn path() -> PathBuf {
        fmcore::util::data_dir().join("views.json")
    }
    pub fn load() -> ViewMemory {
        let v: serde_json::Value = std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        Self::from_json(&v)
    }
    pub fn from_json(v: &serde_json::Value) -> ViewMemory {
        let list = v["views"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| Some((x[0].as_str()?.to_lowercase(), View::from_saved(x[1].as_str()?)?))).filter(|(_, v)| *v != View::Details).collect::<Vec<_>>())
            .unwrap_or_default();
        let skip = list.len().saturating_sub(VIEW_MAX);
        ViewMemory { list: list.into_iter().skip(skip).collect() }
    }
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"views": self.list.iter().map(|(k, v)| serde_json::json!([k, v.name()])).collect::<Vec<_>>()})
    }
    pub fn save(&self) {
        let p = Self::path();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, self.to_json().to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
    /// The view this place opens in (None: a page with its own layout, This PC, Settings).
    pub fn get(&self, loc: &Loc) -> Option<View> {
        let k = view_key(loc)?;
        Some(self.list.iter().find(|(x, _)| *x == k).map(|(_, v)| *v).unwrap_or(View::Details))
    }
    /// Remember the view picked for this place; true when that changed what is kept.
    pub fn set(&mut self, loc: &Loc, v: View) -> bool {
        let Some(k) = view_key(loc) else { return false };
        let before = self.list.clone();
        self.list.retain(|(x, _)| *x != k);
        if v != View::Details {
            self.list.push((k, v));
            if self.list.len() > VIEW_MAX {
                self.list.remove(0);
            }
        }
        self.list != before
    }
}

/// Search state of a pane (the omnibox is in search mode).
#[derive(Clone, Debug)]
pub struct Search {
    /// the AI note when "AI Search" made the rows (typing again makes a normal search)
    pub ai: Option<String>,
    /// the words of the last finished query, and of the one on its way (for filtering locally while typing)
    pub done_words: String,
    pub pending_words: String,
    /// the words (spaces folded) of the last search asked for, plain or AI: an edit that leaves them as they are (a
    /// space, a caret move) asks nothing
    pub asked: String,
    /// the last plain answer found nothing: while the next answer is on its way that empty answer stays on screen as
    /// it is ("No results" and the AI Search button do not blink off and on per word)
    pub was_empty: bool,
    pub field: Field,
    pub pc: bool,
    pub ftype: usize,
    pub fsize: usize,
    pub fdate: usize,
    pub items: Vec<Item>,
    pub total: u32,
    pub seq: u64,
    pub busy: bool,
    pub note: String,
    /// every match Everything gave (ranked into `items`), "Include system & temp", and the opened "N more" rows
    pub all: Vec<Item>,
    pub junk: bool,
    /// the searched folder is itself a system / temp place (inside AppData or Temp): everything under it is shown
    pub scope_junk: bool,
    pub open: HashSet<String>,
    /// the user's own places (ranking), lower case with a trailing backslash
    pub own: Vec<String>,
}

pub const TYPES: [(&str, &str); 8] = [
    ("Any", ""),
    ("Folders", "folder:"),
    ("Documents", "ext:pdf;doc;docx;txt;md;rtf;odt;xls;xlsx;csv;ppt;pptx"),
    ("Images", "ext:png;jpg;jpeg;gif;webp;bmp;heic;svg;ico"),
    ("Video", "ext:mp4;mkv;mov;avi;webm;wmv"),
    ("Audio", "ext:mp3;wav;flac;m4a;ogg;opus;aac"),
    ("Archives", "ext:zip;rar;7z;tar;gz;tgz;xz;bz2;whl;iso"),
    ("Code", "ext:rs;py;js;ts;tsx;json;jsonl;toml;yml;yaml;c;cpp;h;cs;java;kt;go;html;css;ps1;sh;ipynb"),
];
/// The kinds a This PC search can leave out (Settings > Search): TYPES 1..=7, then every other file.
pub const KINDS: [&str; 8] = ["Folders", "Documents", "Images", "Video", "Audio", "Archives", "Code", "Other files"];

/// The user's own rules for This PC searches (Settings > Search), saved under "search" in the config.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchPrefs {
    /// show system and temp places (Windows, Program Files, AppData, temp, caches) instead of one hint row
    pub junk: bool,
    /// KINDS left out, one bit each
    pub kinds_off: u8,
    /// the folder tree's ticks: (folder or drive, searched). A folder follows its nearest listed parent; with none
    /// listed it is searched (the whole PC). Kept minimal: an entry always differs from its parent.
    pub places: Vec<(PathBuf, bool)>,
}

/// "c:\users\" style key: lower case, one trailing backslash.
fn pkey(p: &std::path::Path) -> String {
    format!("{}\\", p.to_string_lossy().trim_end_matches('\\').to_lowercase())
}

/// `a` is `b` or below it.
fn at_or_under(a: &std::path::Path, b: &std::path::Path) -> bool {
    pkey(a).starts_with(&pkey(b))
}

impl SearchPrefs {
    pub fn load(cfg: &serde_json::Value) -> SearchPrefs {
        let s = &cfg["search"];
        let places = s["places"].as_array().map(|a| a.iter().filter_map(|v| Some((PathBuf::from(v["path"].as_str()?), v["on"].as_bool()?))).collect()).unwrap_or_default();
        SearchPrefs { junk: s["system_temp"].as_bool().unwrap_or(false), kinds_off: s["kinds_off"].as_u64().unwrap_or(0) as u8, places }
    }

    pub fn save(&self) {
        let mut cfg = fmcore::pins::config();
        let places: Vec<serde_json::Value> = self.places.iter().map(|(p, on)| serde_json::json!({"path": p.to_string_lossy(), "on": on})).collect();
        cfg["search"] = serde_json::json!({"system_temp": self.junk, "kinds_off": self.kinds_off, "places": places});
        let _ = fmcore::pins::save_config(&cfg);
    }

    pub fn kind_on(&self, i: usize) -> bool {
        self.kinds_off & (1 << i) == 0
    }

    /// Is this folder searched? (its own entry, else the nearest listed parent's, else yes)
    pub fn searched(&self, p: &std::path::Path) -> bool {
        self.places.iter().filter(|(q, _)| at_or_under(p, q)).max_by_key(|(q, _)| pkey(q).len()).map(|(_, on)| *on).unwrap_or(true)
    }

    /// A whole-PC result passes the rules (after Everything's query, which leaves a ticked-out folder's own row in).
    pub fn keeps(&self, p: &std::path::Path) -> bool {
        self.places.is_empty() || self.searched(p)
    }

    /// The ticked places whose own row Everything's query cannot return: a folder ticked ON under an unticked parent
    /// (`!<"E:\" !<"E:\CodeBase\">>` only lets back what is INSIDE E:\CodeBase, never the folder itself). Those whose
    /// name holds every word of the search (case-insensitive substrings, as Everything matches names). The caller
    /// adds them to the answer without another Everything call (a path term for it costs ~45 ms per rule).
    pub fn own_rows(&self, words: &str) -> Vec<PathBuf> {
        let ws: Vec<String> = words.split_whitespace().map(|w| w.to_lowercase()).collect();
        if ws.is_empty() {
            return vec![];
        }
        self.places
            .iter()
            .filter(|(_, on)| *on)
            .filter_map(|(p, _)| {
                // a drive has no parent (and no row of its own)
                let parent = p.parent().filter(|pp| !pp.as_os_str().is_empty())?;
                if self.searched(parent) {
                    return None;
                }
                let name = p.file_name()?.to_string_lossy().to_lowercase();
                ws.iter().all(|w| name.contains(w.as_str())).then(|| p.clone())
            })
            .collect()
    }

    /// Some folder below this one is ticked the other way (the tree shows a part tick).
    pub fn mixed(&self, p: &std::path::Path) -> bool {
        let on = self.searched(p);
        let k = pkey(p);
        self.places.iter().any(|(q, o)| *o != on && pkey(q).len() > k.len() && pkey(q).starts_with(&k))
    }

    /// Tick or untick a folder: it and everything below it follow (like Windows' Indexing Options).
    pub fn toggle(&mut self, p: &std::path::Path) {
        // a part-ticked folder becomes fully ticked; else it flips
        let on = self.mixed(p) || !self.searched(p);
        self.places.retain(|(q, _)| !at_or_under(q, p));
        let parent_on = p.parent().filter(|pp| pp != &p && !pp.as_os_str().is_empty()).map(|pp| self.searched(pp)).unwrap_or(true);
        if on != parent_on {
            self.places.push((p.to_path_buf(), on));
        }
        self.places.sort_by_key(|(q, _)| pkey(q));
    }

    /// Everything terms for these rules (empty when nothing is limited), with a trailing space.
    pub fn terms(&self) -> String {
        self.place_terms() + &self.kind_terms()
    }

    /// The places part (path terms: Everything checks them slower, so they go last in a query).
    pub fn place_terms(&self) -> String {
        let mut q = String::new();
        // the explicit entries form a tree; each one flips its parent's state
        let top: Vec<&(PathBuf, bool)> = self.places.iter().filter(|(p, _)| !self.places.iter().any(|(o, _)| o != p && at_or_under(p, o))).collect();
        if !top.is_empty() {
            q += &format!("!<{}> ", top.iter().map(|e| self.node(e)).collect::<Vec<_>>().join("|"));
        }
        q
    }

    /// The kinds part (name terms: cheap, they go first).
    pub fn kind_terms(&self) -> String {
        let mut q = String::new();
        if self.kinds_off != 0 {
            let mut alt: Vec<String> = (0..7).filter(|i| self.kind_on(*i)).map(|i| TYPES[i + 1].1.to_string()).collect();
            if self.kind_on(7) {
                // every other file: a file whose extension is none of the known kinds
                let known: Vec<&str> = TYPES[2..].iter().map(|t| t.1.trim_start_matches("ext:")).collect();
                alt.push(format!("<file: !ext:{}>", known.join(";")));
            }
            q += &match alt.len() {
                // every kind left out: nothing can match
                0 => "<folder: file:>".to_string(),
                1 => alt[0].clone(),
                _ => format!("<{}>", alt.join("|")),
            };
            q.push(' ');
        }
        q
    }

    /// One entry: the results below it that flip its parent's state (its own flipped children excepted).
    fn node(&self, e: &(PathBuf, bool)) -> String {
        let (p, _) = e;
        let own = p.to_string_lossy().trim_end_matches('\\').to_string();
        let dir = fmcore::evipc::quote(&format!("{own}\\"));
        // only what is inside the folder: a whole-path match (path:wfn:) for the folder itself cost ~45 ms per rule;
        // the folder's own row is put right afterwards by `keeps` (it follows its parent here)
        let under = dir;
        let kids: Vec<&(PathBuf, bool)> = self
            .places
            .iter()
            .filter(|(c, _)| c != p && at_or_under(c, p) && !self.places.iter().any(|(m, _)| m != c && m != p && at_or_under(c, m) && at_or_under(m, p)))
            .collect();
        if kids.is_empty() {
            under
        } else {
            format!("<{under} !<{}>>", kids.iter().map(|k| self.node(k)).collect::<Vec<_>>().join("|"))
        }
    }
}

pub const SIZES: [(&str, &str); 5] = [("Any", ""), ("Under 1 MB", "size:<1mb"), ("1 - 100 MB", "size:1mb..100mb"), ("Over 100 MB", "size:>100mb"), ("Over 1 GB", "size:>1gb")];
pub const DATES: [(&str, &str); 6] = [("Any", ""), ("Today", "dm:today"), ("This week", "dm:thisweek"), ("This month", "dm:thismonth"), ("This year", "dm:thisyear"), ("Older", "dm:<thisyear")];

/// Inside a phone folder, opening search defaults to that folder (Everything does not index MTP), without changing
/// the user's saved `scope_pc` preference for PC folders.
pub fn default_scope_pc(ui_scope_pc: bool, dir: Option<&Path>) -> bool {
    if dir.is_some_and(fmcore::phone::is) { false } else { ui_scope_pc }
}

/// Apply the search strip's Type / Size / Date filters locally (for folder/phone walks that bypass Everything).
pub fn matches_search_filters(ftype: usize, fsize: usize, fdate: usize, name: &str, is_dir: bool, size: Option<u64>, modified: u64, now_ft: u64) -> bool {
    if ftype == 1 && !is_dir {
        return false;
    }
    if ftype >= 2 {
        if is_dir {
            return false;
        }
        let exts = TYPES.get(ftype).and_then(|(_, q)| q.strip_prefix("ext:")).unwrap_or("");
        let ext = fmcore::util::ext_of(name);
        if ext.is_empty() || !exts.split(';').any(|e| e.eq_ignore_ascii_case(&ext)) {
            return false;
        }
    }
    if fsize > 0 {
        let Some(sz) = size.filter(|_| !is_dir) else { return false };
        const MB: u64 = 1 << 20;
        const GB: u64 = 1 << 30;
        let ok = match fsize {
            1 => sz < MB,
            2 => (MB..=100 * MB).contains(&sz),
            3 => sz > 100 * MB,
            4 => sz > GB,
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    if fdate > 0 {
        if modified == 0 {
            return false;
        }
        const DAY: u64 = 864_000_000_000;
        let age = now_ft.saturating_sub(modified);
        let ok = match fdate {
            1 => age < DAY,
            2 => age < 7 * DAY,
            3 => age < 31 * DAY,
            4 => age < 366 * DAY,
            5 => age >= 366 * DAY,
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    true
}

impl Search {
    pub fn new(text: &str, pc: bool) -> Search {
        Search { ai: None, done_words: String::new(), pending_words: String::new(), asked: String::new(), was_empty: false, field: Field::new(text), pc, ftype: 0, fsize: 0, fdate: 0, items: vec![], total: 0, seq: 0, busy: false, note: String::new(), all: vec![], junk: false, scope_junk: false, open: HashSet::new(), own: vec![] }
    }
    /// True when `words` extends a finished, complete plain-word search whose full match list is already in `all`.
    pub fn can_refine(&self, words: &str, plain: bool) -> bool {
        if self.busy || self.ai.is_some() || !plain || self.done_words.is_empty() {
            return false;
        }
        let (lw, dw) = (words.to_lowercase(), self.done_words.to_lowercase());
        lw.len() > dw.len() && lw.starts_with(&dw) && (self.total as usize) <= self.all.len()
    }
    pub fn next_request(&mut self) -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.seq = NEXT.fetch_add(1, Ordering::Relaxed);
        self.seq
    }
    /// Busy, but showing the last (empty) answer unchanged: no "Searching..." and no blank list for the new words.
    /// Not after a Backspace: fewer letters can find what more letters did not, so that answer is stale.
    pub fn quiet(&self) -> bool {
        let (new, old) = (self.pending_words.to_lowercase(), self.done_words.to_lowercase());
        let shorter = new.len() < old.len() && old.starts_with(&new);
        self.busy && self.was_empty && self.note.is_empty() && self.ai.is_none() && !shorter
    }

    /// May a ticked place's own folder row be added to a whole-PC answer? Folders kind on, type Any or Folders, and no
    /// size or date filter (a folder passes neither the way Everything checks them here).
    pub fn folder_rows_ok(&self, sp: &SearchPrefs) -> bool {
        sp.kind_on(0) && self.ftype <= 1 && self.fsize == 0 && self.fdate == 0
    }

    /// Rank `all` into the rows shown (after a toggle or an opened "N more" row).
    pub fn rearrange(&mut self) {
        self.items = crate::rank::arrange(&self.all, self.field.text.trim(), &self.own, self.junk || self.scope_junk, &self.open, fmcore::util::now_ft());
    }

    /// The Everything query for the current words, scope and filters. `here` holds every real folder behind the
    /// place (the Desktop is the user's and the Public Desktop): they are OR-ed.
    pub fn query(&self, here: &[PathBuf]) -> String {
        self.query_with(here, &SearchPrefs::default())
    }

    /// The query with the user's own search settings: they apply to This PC searches (folders to search only /
    /// never, which kinds of files).
    pub fn query_with(&self, here: &[PathBuf], sp: &SearchPrefs) -> String {
        // Everything is faster with name terms first and path terms last (measured): the words, the filters and the
        // kinds, then the places rules, then the folder scope
        let mut parts: Vec<String> = vec![];
        let words = self.field.text.trim();
        if !words.is_empty() {
            parts.push(words.to_string());
        }
        for f in [TYPES[self.ftype].1, SIZES[self.fsize].1, DATES[self.fdate].1] {
            if !f.is_empty() {
                parts.push(f.to_string());
            }
        }
        // a whole-PC search: the This PC chip, or a place with no real folder behind it (This PC itself)
        if self.pc || here.is_empty() {
            for t in [sp.kind_terms(), sp.place_terms()] {
                if !t.trim().is_empty() {
                    parts.push(t.trim().to_string());
                }
            }
        }
        if !self.pc && !here.is_empty() {
            let ps: Vec<String> = here.iter().map(|h| fmcore::evipc::quote(&format!("{}\\", h.to_string_lossy().trim_end_matches('\\')))).collect();
            parts.push(if ps.len() == 1 { ps[0].clone() } else { format!("<{}>", ps.join("|")) });
        }
        parts.join(" ")
    }
}

pub struct HistoryEntry {
    pub loc: Loc,
    search: Option<Box<SearchView>>,
}

pub struct SearchView {
    search: Search,
    sel: HashSet<PathBuf>,
    focus: Option<usize>,
    anchor: Option<usize>,
    scroll: f32,
    kb: bool,
    saved_at: Instant,
}

pub struct Pane {
    pub loc: Loc,
    pub items: Vec<Item>,
    pub sel: HashSet<PathBuf>,
    pub focus: Option<usize>,
    pub anchor: Option<usize>,
    pub scroll: f32,
    /// horizontal scroll offset in Details view when total column widths exceed the pane width
    pub hscroll: f32,
    pub sort: (SortCol, bool),
    pub back: Vec<HistoryEntry>,
    pub fwd: Vec<HistoryEntry>,
    pub search: Option<Search>,
    pub seq: u64,
    pub loading: bool,
    pub error: Option<String>,
    pub shown_at: Instant,
    pub back_anim: bool,
    /// the folder's watchers (the Desktop also watches the Public Desktop)
    pub watch: Vec<crate::drives::Watch>,
    pub hidden_count: usize,
    /// keyboard focus ring visible (set by arrow keys)
    pub kb: bool,
    /// item to select once the listing arrives (after "up", new folder, rename)
    pub want: Option<PathBuf>,
    /// smooth / momentum scrolling (follows its target), and the value it last wrote to `scroll`
    pub sf: crate::motion::Follow,
    pub sf_written: f32,
    /// selection as last painted, newly selected rows (fade in), a single selection's slide (from rect, when)
    pub sel_seen: HashSet<PathBuf>,
    pub sel_fade: std::collections::HashMap<PathBuf, Instant>,
    pub slide: Option<(crate::gfx::Rect, Instant)>,
    /// a library's page (Loc::Lib(_, None)): 0 its folder list, 1 File view in one run, 2 File view on shelves
    pub lib_view: u8,
    /// File view on shelves: every file (folded shelves too), the shelves of `items`, the folded ones (lower-case
    /// paths), and the Grid's tile rows before each shelf for a column count (filled when first asked)
    pub shelf_all: Vec<Item>,
    pub shelves: Vec<Shelf>,
    pub shelf_closed: HashSet<String>,
    pub shelf_grid: std::cell::RefCell<(usize, Vec<usize>)>,
}

/// One shelf of a library's File view (a folder's files under its title); `start` / `count` index `Pane::items`
/// (a folded shelf has count 0 and keeps its `total`).
#[derive(Clone, Debug)]
pub struct Shelf {
    pub path: String,
    pub name: String,
    pub start: usize,
    pub count: usize,
    pub total: usize,
    pub closed: bool,
}

impl Pane {
    pub fn new(loc: Loc) -> Pane {
        Pane {
            loc,
            items: vec![],
            sel: HashSet::new(),
            focus: None,
            anchor: None,
            scroll: 0.0,
            hscroll: 0.0,
            sort: (SortCol::Date, true),
            back: vec![],
            fwd: vec![],
            search: None,
            seq: 0,
            loading: false,
            error: None,
            shown_at: Instant::now() - std::time::Duration::from_secs(5),
            back_anim: false,
            watch: vec![],
            hidden_count: 0,
            kb: false,
            want: None,
            sf: crate::motion::Follow::default(),
            sf_written: 0.0,
            sel_seen: HashSet::new(),
            sel_fade: std::collections::HashMap::new(),
            slide: None,
            lib_view: 0,
            shelf_all: vec![],
            shelves: vec![],
            shelf_closed: HashSet::new(),
            shelf_grid: std::cell::RefCell::new((0, vec![])),
        }
    }
    /// A library's folder list (not its File view, not a search in it).
    pub fn lib_list(&self) -> bool {
        self.loc.is_lib_list() && self.lib_view == 0
    }
    /// The shelves are shown (File view on shelves, not searching).
    pub fn shelved(&self) -> bool {
        self.lib_view == 2 && self.loc.is_lib_list() && !self.searching()
    }
    /// Shelf of row `i` (the last shelf starting at or before it; folded ones before it hold no rows).
    pub fn shelf_at(&self, i: usize) -> usize {
        self.shelves.partition_point(|s| s.start <= i).saturating_sub(1)
    }
    /// Grid tile rows above shelf `k` at `cols` columns (k = shelves.len(): all of them).
    pub fn shelf_rows_before(&self, k: usize, cols: usize) -> usize {
        let mut c = self.shelf_grid.borrow_mut();
        if c.0 != cols || c.1.len() != self.shelves.len() + 1 {
            let mut v = Vec::with_capacity(self.shelves.len() + 1);
            let mut n = 0;
            for s in &self.shelves {
                v.push(n);
                n += s.count.div_ceil(cols.max(1));
            }
            v.push(n);
            *c = (cols, v);
        }
        c.1[k.min(self.shelves.len())]
    }
    /// Put the files on shelves again (after a listing or a fold): A-Z shelves, A-Z files, folded shelves empty.
    pub fn reshelve(&mut self, roots: &[String]) {
        let all = std::mem::take(&mut self.shelf_all);
        let (all, ranges) = fmcore::libraries::shelve(all, roots, |i: &Item| i.path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), |i: &Item| i.name.clone());
        self.items.clear();
        self.shelves.clear();
        for r in ranges {
            let closed = self.shelf_closed.contains(&r.path.to_lowercase());
            let start = self.items.len();
            if !closed {
                self.items.extend(all[r.start..r.start + r.count].iter().cloned());
            }
            // a drive root reads as its name ("Local Disk (D:)")
            let name = if r.path.len() <= 3 { folder_title(Path::new(&r.path)) } else { r.name };
            self.shelves.push(Shelf { path: r.path, name, start, count: if closed { 0 } else { r.count }, total: r.count, closed });
        }
        self.shelf_all = all;
        *self.shelf_grid.borrow_mut() = (0, vec![]);
    }
    fn history_entry(&mut self) -> HistoryEntry {
        let search = if self.searching() {
            let mut search = self.search.take().unwrap();
            if std::mem::take(&mut search.busy) {
                search.note.clear();
                search.pending_words.clear();
                search.done_words.clear();
                search.asked.clear();
                search.seq = 0;
            }
            Some(Box::new(SearchView {
                search, sel: std::mem::take(&mut self.sel), focus: self.focus,
                anchor: self.anchor, scroll: self.scroll, kb: self.kb, saved_at: Instant::now(),
            }))
        } else { None };
        HistoryEntry { loc: self.loc.clone(), search }
    }

    pub fn restore_search(&mut self, view: SearchView) {
        self.search = Some(view.search);
        self.sel = view.sel;
        self.focus = view.focus;
        self.anchor = view.anchor;
        self.scroll = view.scroll;
        self.sf.set(view.scroll);
        self.sf_written = view.scroll;
        self.kb = view.kb;
        self.want = None;
        self.loading = false;
    }
    /// The rows currently shown: search results in search mode, else the folder.
    pub fn rows(&self) -> &Vec<Item> {
        match &self.search {
            Some(s) if !s.field.text.trim().is_empty() => &s.items,
            _ => &self.items,
        }
    }
    pub fn searching(&self) -> bool {
        self.search.as_ref().map(|s| !s.field.text.trim().is_empty()).unwrap_or(false)
    }
    pub fn selected(&self) -> Vec<Item> {
        self.rows().iter().filter(|i| self.sel.contains(&i.path)).cloned().collect()
    }
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.rows().iter().filter(|i| self.sel.contains(&i.path)).map(|i| i.path.clone()).collect()
    }
    pub fn dir(&self) -> Option<PathBuf> {
        self.loc.path().map(|p| p.to_path_buf())
    }
    pub fn sort_items(&mut self) {
        self.sort_items_with_meta(None);
    }

    pub fn sort_items_with_meta(&mut self, meta: Option<&crate::cols::MetaCache>) {
        // This PC keeps its own order: drives by letter, then the pinned folders as in the sidebar
        if self.loc == Loc::ThisPc {
            return;
        }
        // a library's shelves keep their own order (shelves A-Z, files A-Z on each)
        if self.lib_view == 2 && self.loc.is_lib_list() {
            return;
        }
        let (col, desc) = self.sort;
        let cmp = |a: &Item, b: &Item| {
            // folders before files always (reviewer fix), then the column
            let d = b.is_dir.cmp(&a.is_dir);
            if d != std::cmp::Ordering::Equal {
                return d;
            }
            // by size, an unknown size goes after the known ones in both orders (it is not "0"); then by name
            if col == SortCol::Size && a.size.is_some() != b.size.is_some() {
                return b.size.is_some().cmp(&a.size.is_some());
            }
            let o = match col {
                SortCol::Name => fmcore::list::natural_cmp(&a.name, &b.name),
                SortCol::Date => a.modified.cmp(&b.modified),
                SortCol::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)),
                // a library's folders: by how many of its files they hold
                SortCol::Type if a.count + b.count > 0 => a.count.cmp(&b.count),
                SortCol::Type => a.ext().cmp(&b.ext()),
                SortCol::Meta(crate::cols::ColId::Folder) => {
                    let fa = a.path.parent().map(|p| p.to_string_lossy()).unwrap_or_default();
                    let fb = b.path.parent().map(|p| p.to_string_lossy()).unwrap_or_default();
                    fmcore::list::natural_cmp(&fa, &fb)
                }
                SortCol::Meta(cid) => {
                    let va = meta.map(|m| m.peek(&a.path, a.modified, a.size, cid)).unwrap_or("");
                    let vb = meta.map(|m| m.peek(&b.path, b.modified, b.size, cid)).unwrap_or("");
                    crate::cols::cmp_meta(cid, va, vb)
                }
            };
            let o = if o == std::cmp::Ordering::Equal { fmcore::list::natural_cmp(&a.name, &b.name) } else { o };
            if desc { o.reverse() } else { o }
        };
        self.items.sort_by(cmp);
    }
}

pub struct Tab {
    pub id: u64,
    pub panes: Vec<Pane>,
    pub active: usize,
    pub view: View,
    pub split_at: Instant,
}

impl Tab {
    pub fn visit(&mut self, p: usize, loc: Loc, history: bool) {
        let pane = &mut self.panes[p];
        let searching = history && pane.searching();
        if history && (pane.loc != loc || searching) {
            let old = pane.history_entry();
            pane.back.push(old);
            pane.fwd.clear();
        }
        pane.back_anim = false;
        pane.hscroll = 0.0;
        pane.loc = loc;
        if searching { self.trim_search_history(); }
    }

    pub fn step(&mut self, p: usize, back: bool) -> Option<HistoryEntry> {
        let pane = &mut self.panes[p];
        let entry = if back { pane.back.pop() } else { pane.fwd.pop() }?;
        let old = pane.history_entry();
        let added_search = old.search.is_some() && entry.search.is_none();
        if back {
            pane.want = old.loc.path().map(Path::to_path_buf);
            pane.fwd.push(old);
        } else {
            pane.back.push(old);
        }
        pane.loc = entry.loc.clone();
        pane.back_anim = back;
        if added_search { self.trim_search_history(); }
        Some(entry)
    }

    fn trim_search_history(&mut self) {
        const MAX_SEARCHES: usize = 5;
        let mut searches = Vec::new();
        for (p, pane) in self.panes.iter().enumerate() {
            for (forward, entries) in [(false, &pane.back), (true, &pane.fwd)] {
                for (i, entry) in entries.iter().enumerate() {
                    if let Some(view) = &entry.search {
                        searches.push((view.saved_at, p, forward, i));
                    }
                }
            }
        }
        if searches.len() > MAX_SEARCHES {
            let (_, p, forward, i) = *searches.iter().min().unwrap();
            let pane = &mut self.panes[p];
            if forward { pane.fwd.remove(i); } else { pane.back.remove(i); }
        }
    }

    pub fn pane(&self) -> &Pane {
        &self.panes[self.active.min(self.panes.len() - 1)]
    }
    pub fn pane_mut(&mut self) -> &mut Pane {
        let i = self.active.min(self.panes.len() - 1);
        &mut self.panes[i]
    }
    pub fn split(&self) -> bool {
        self.panes.len() > 1
    }
    pub fn title(&self) -> String {
        self.pane().loc.title()
    }
}

impl HistoryEntry {
    pub fn into_search(self) -> Option<Box<SearchView>> {
        self.search
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    fn tab() -> Tab {
        Tab { id: 1, panes: vec![Pane::new(Loc::ThisPc)], active: 0, view: View::Details, split_at: Instant::now() }
    }

    #[test]
    fn back_and_forward_restore_normal_and_ai_search_views() {
        for ai in [None, Some("AI kept these results".to_owned())] {
            let mut tab = tab();
            let base = Loc::Folder(r"C:\fixture".into());
            tab.visit(0, base.clone(), true);
            let row = Item {
                name: "found folder".into(), path: r"C:\fixture\found folder".into(), is_dir: true,
                size: None, modified: 0, attrs: 0, kind: Kind::Folder, folder: r"C:\fixture".into(),
                hl: vec![], recycled: None, empty: true, count: 0,
            };
            let mut search = Search::new("fixture", false);
            search.ai = ai.clone();
            search.items.push(row.clone());
            search.all.push(row.clone());
            search.total = 1;
            search.ftype = 1;
            search.open.insert("group".into());
            let seq = search.next_request();
            let pane = tab.pane_mut();
            pane.search = Some(search);
            pane.sel.insert(row.path.clone());
            pane.focus = Some(0);
            pane.anchor = Some(0);
            pane.scroll = 75.0;
            pane.kb = true;

            // Opening a result's location can land in the same folder as the search scope.
            tab.visit(0, base.clone(), true);
            assert!(tab.pane().search.is_none());
            let back = tab.step(0, true).unwrap().into_search().unwrap();
            tab.pane_mut().restore_search(*back);
            let pane = tab.pane();
            let search = pane.search.as_ref().unwrap();
            assert_eq!(pane.loc, base);
            assert_eq!((pane.scroll, pane.focus, pane.anchor, pane.kb), (75.0, Some(0), Some(0), true));
            assert_eq!(pane.sel, HashSet::from([row.path.clone()]));
            assert_eq!(search.field.text, "fixture");
            assert_eq!(search.ai, ai);
            assert_eq!((search.total, search.ftype, search.seq), (1, 1, seq));
            assert_eq!(search.items[0].path, row.path);
            assert_eq!(search.all[0].path, row.path);
            assert!(search.open.contains("group"));
            assert!(tab.step(0, false).unwrap().into_search().is_none());
            assert!(tab.step(0, true).unwrap().into_search().is_some());
        }
    }

    #[test]
    fn search_history_caps_both_panes_and_can_restore_forward() {
        let mut tab = tab();
        tab.panes.push(Pane::new(Loc::RecycleBin));
        for i in 0..6 {
            let p = i % 2;
            tab.panes[p].search = Some(Search::new(&format!("query {i}"), false));
            tab.visit(p, Loc::Folder(format!(r"C:\fixture{i}").into()), true);
        }
        assert_eq!(tab.panes.iter().flat_map(|p| &p.back).filter(|e| e.search.is_some()).count(), 5);
        assert!(tab.panes[0].back.iter().all(|e| e.search.as_ref().is_none_or(|s| s.search.field.text != "query 0")));
        let first = tab.step(1, true).unwrap().into_search().unwrap();
        tab.panes[1].restore_search(*first);
        let older = tab.step(1, true).unwrap().into_search().unwrap();
        tab.panes[1].restore_search(*older);
        let newer = tab.step(1, false).unwrap().into_search().unwrap();
        assert_eq!(newer.search.field.text, "query 5");
        assert_eq!(tab.panes[0].loc, Loc::Folder(r"C:\fixture4".into()));
    }
}

/// Recycle Bin entries as items.
pub fn recycle_items() -> (Vec<Item>, Vec<fmcore::recycle::Recycled>) {
    let recs = fmcore::recycle::list_all();
    let items = recs
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let name = r.original.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let md = std::fs::metadata(&r.data).ok();
            let is_dir = md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            Item {
                kind: kind_of(&name, is_dir),
                name,
                path: r.data.clone(),
                is_dir,
                size: if is_dir { None } else { Some(fmcore::recycle::record_size(&r.record)) },
                modified: r.deleted,
                attrs: 0,
                folder: r.original.parent().map(|p| p.display().to_string()).unwrap_or_default(),
                hl: vec![],
                recycled: Some(i),
                empty: false,
                count: 0,
            }
        })
        .collect();
    (items, recs)
}

/// Words of the search typed text matched inside `name` (case-insensitive), as UTF-16 ranges.
pub fn match_ranges(name: &str, words: &str) -> Vec<(u32, u32)> {
    let lower = name.to_lowercase();
    let mut out = vec![];
    for w in words.split_whitespace() {
        if w.contains(':') {
            continue;
        }
        let wl = w.to_lowercase().trim_matches('*').to_string();
        if wl.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(i) = lower[from..].find(&wl) {
            let b = from + i;
            if !lower.is_char_boundary(b) || lower.len() != name.len() {
                break;
            }
            let s16 = name[..b].encode_utf16().count() as u32;
            let l16 = name[b..b + wl.len()].encode_utf16().count() as u32;
            out.push((s16, l16));
            from = b + wl.len().max(1);
        }
    }
    out
}

/// Known folders for the sidebar.
/// Shell names Windows passes for its virtual folders (the desktop icons, "shell:" links) -> our pages.
/// This PC: `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` / `shell:MyComputerFolder`; Recycle Bin:
/// `::{645FF040-5081-101B-9F08-00AA002F954E}` / `shell:RecycleBinFolder`.
pub fn special_loc(s: &str) -> Option<Loc> {
    // a folder on a phone: its virtual path
    if fmcore::phone::is(Path::new(s.trim().trim_matches('"'))) {
        return Some(Loc::Folder(PathBuf::from(s.trim().trim_matches('"').trim_end_matches('\\'))));
    }
    let s = s.trim().trim_matches('"').to_ascii_lowercase();
    let s = s.strip_prefix("shell:").unwrap_or(&s);
    let s = s.trim_start_matches(':');
    match s {
        "{20d04fe0-3aea-1069-a2d8-08002b30309d}" | "mycomputerfolder" | "this pc" => Some(Loc::ThisPc),
        "{645ff040-5081-101b-9f08-00aa002f954e}" | "recyclebinfolder" | "recycle bin" => Some(Loc::RecycleBin),
        // library:<id or name> (agents, tests)
        l if l.starts_with("library:") => {
            let k = l["library:".len()..].trim();
            fmcore::libraries::all().into_iter().find(|x| x.id.eq_ignore_ascii_case(k) || x.name.trim().eq_ignore_ascii_case(k)).map(|x| Loc::Lib(x.id, None))
        }
        _ => None,
    }
}

pub fn known(id: &str) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads};
    let guid = match id {
        "Desktop" => FOLDERID_Desktop,
        "Downloads" => FOLDERID_Downloads,
        "Documents" => FOLDERID_Documents,
        _ => return None,
    };
    known_folder(&guid, id)
}

/// A known folder's real path (OneDrive-redirected folders included), cached; `name` = the fallback under the profile.
fn known_folder(id: &windows::core::GUID, name: &str) -> Option<PathBuf> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::UI::Shell::{KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    static CACHE: OnceLock<Mutex<HashMap<String, Option<PathBuf>>>> = OnceLock::new();
    let c = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(p) = c.lock().unwrap().get(name) {
        return p.clone();
    }
    let p = unsafe { SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None) }
        .ok()
        .map(fmcore::util::take_pwstr)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(name)))
        .filter(|p| p.is_dir());
    c.lock().unwrap().insert(name.to_string(), p.clone());
    p
}

/// The Public Desktop (FOLDERID_PublicDesktop): shortcuts installed "for all users" live there.
pub fn public_desktop() -> Option<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_PublicDesktop, "PublicDesktop")
}

#[cfg(test)]
mod search_tests {
    use super::*;
    #[test]
    fn merged_desktop_query_ors_both_folders() {
        let s = Search::new("gears", false);
        let q = s.query(&[PathBuf::from(r"C:\Users\S\Desktop"), PathBuf::from(r"C:\Users\Public\Desktop")]);
        assert_eq!(q, r#"gears <"C:\Users\S\Desktop\"|"C:\Users\Public\Desktop\">"#);
        let one = s.query(&[PathBuf::from(r"E:\x")]);
        assert_eq!(one, r#"gears "E:\x\""#);
        let pc = Search::new("gears", true);
        assert_eq!(pc.query(&[PathBuf::from(r"E:\x")]), "gears");
    }

    #[test]
    fn search_places_tree() {
        let mut sp = SearchPrefs::default();
        let c = PathBuf::from(r"C:\");
        let me = PathBuf::from(r"C:\Users\Sajjad");
        // untick C:, then tick only C:\Users\Sajjad
        sp.toggle(&c);
        assert!(!sp.searched(&c) && !sp.searched(&PathBuf::from(r"C:\Windows")));
        sp.toggle(&me);
        assert!(sp.searched(&me) && sp.searched(&PathBuf::from(r"C:\Users\Sajjad\Docs")) && !sp.searched(&PathBuf::from(r"C:\Users")));
        assert!(sp.mixed(&c) && sp.mixed(&PathBuf::from(r"C:\Users")) && !sp.mixed(&me));
        let pc = Search::new("gears", true);
        assert_eq!(pc.query_with(&[], &sp), r#"gears !<<"C:\" !<"C:\Users\Sajjad\">>>"#);
        // the folder's own row: kept or dropped by its own tick
        assert!(sp.keeps(&me) && !sp.keeps(&PathBuf::from(r"C:\Users")));
        // a folder search ignores them
        let here = Search::new("gears", false);
        assert_eq!(here.query_with(&[PathBuf::from(r"E:\x")], &sp), r#"gears "E:\x\""#);
        // ticking C: again clears everything below
        sp.toggle(&c);
        assert!(sp.places.is_empty());
        // E: unticked, E:\CodeBase ticked: the query never returns the folder's own row, own_rows brings it back
        let pl = |v: &[(&str, bool)]| SearchPrefs { places: v.iter().map(|(p, on)| (PathBuf::from(p), *on)).collect(), ..Default::default() };
        let sp = pl(&[(r"E:\", false), (r"E:\CodeBase", true), (r"C:\", false), (r"C:\Users\Sajjad\Documents", true)]);
        assert_eq!(sp.own_rows("codebase"), vec![PathBuf::from(r"E:\CodeBase")]);
        assert_eq!(sp.own_rows("CODE base"), vec![PathBuf::from(r"E:\CodeBase")]);
        assert_eq!(sp.own_rows("doc"), vec![PathBuf::from(r"C:\Users\Sajjad\Documents")]);
        assert!(sp.own_rows("xyz").is_empty() && sp.own_rows("  ").is_empty());
        // a ticked folder under a ticked parent, or a drive, has nothing to add
        assert!(pl(&[(r"E:\", true)]).own_rows("e").is_empty() && SearchPrefs::default().own_rows("e").is_empty());
        // nested: E:\ off, E:\A on, E:\A\B off, E:\A\B\C on: A and C come back, B (off) does not
        let n = pl(&[(r"E:\", false), (r"E:\A", true), (r"E:\A\B", false), (r"E:\A\B\C", true)]);
        assert_eq!(n.own_rows("a"), vec![PathBuf::from(r"E:\A")]);
        assert_eq!(n.own_rows("c"), vec![PathBuf::from(r"E:\A\B\C")]);
        assert!(n.own_rows("b").is_empty());
        // the folder row is allowed only when a folder passes every filter
        let mut s = Search::new("codebase", true);
        let base = SearchPrefs::default();
        assert!(s.folder_rows_ok(&base));
        s.ftype = 1;
        assert!(s.folder_rows_ok(&base));
        s.ftype = 2;
        assert!(!s.folder_rows_ok(&base));
        s.ftype = 0;
        s.fsize = 1;
        assert!(!s.folder_rows_ok(&base));
        s.fsize = 0;
        s.fdate = 1;
        assert!(!s.folder_rows_ok(&base));
        s.fdate = 0;
        assert!(!s.folder_rows_ok(&SearchPrefs { kinds_off: 1, ..Default::default() }));
        // only folders and images
        let sp = SearchPrefs { kinds_off: 0xFF & !(1 | 4), ..Default::default() };
        assert_eq!(pc.query_with(&[], &sp), "gears <folder:|ext:png;jpg;jpeg;gif;webp;bmp;heic;svg;ico>");
        let sp = SearchPrefs { kinds_off: 0xFF, ..Default::default() };
        assert!(pc.query_with(&[], &sp).ends_with("<folder: file:>"));
    }
}

#[cfg(test)]
mod search_live {
    /// Live check against the running Everything (cargo test -- --ignored): the rule terms are valid syntax.
    #[test]
    #[ignore]
    fn rule_terms_work_in_everything() {
        use fmcore::evipc::*;
        let n = |q: &str| query(q, 50, REQ_NAME | REQ_PATH, SORT_NAME, false, std::time::Duration::from_secs(3)).map(|r| r.total).unwrap_or(9999);
        let all = n("gears");
        let d = n(r#""D:\" gears"#);
        let d2 = n(r#"<"D:\"|"C:\"> gears"#);
        let skip = n(r#"!"C:\ProgramData\" gears"#);
        let skip_self = n(r#"!<"D:\Gears of War - E day\"|path:wfn:"D:\Gears of War - E day"> gears"#);
        println!("skip_self {skip_self}");
        let kinds = n(r#"<folder:|<file: !ext:lnk;exe>> gears"#);
        let none = n(r#"<folder: file:> gears"#);
        // the tree: C: unticked except C:\Users\Sajjad (ticked again), from SearchPrefs::terms
        let mut sp = super::SearchPrefs::default();
        sp.toggle(std::path::Path::new(r"C:\"));
        sp.toggle(std::path::Path::new(r"C:\Users\Sajjad"));
        let tree = n(&format!("{}gears", sp.terms()));
        let c = n(r#""C:\" gears"#);
        let mine = n(r#""C:\Users\Sajjad\" gears"#);
        println!("tree {tree} = all {all} - c {c} + mine {mine}");
        assert_eq!(tree, all - c + mine);
        println!("all {all} d {d} d|c {d2} skip {skip} kinds {kinds} none {none}");
        assert!(all > 0 && d > 0 && d < all && d2 >= d && skip < all && kinds > 0 && none == 0);
    }
}

#[cfg(test)]
mod own_row_live {
    /// cargo test own_row_live -- --ignored --nocapture: Everything's answer to the rules `E:\ off, E:\CodeBase on`
    /// holds what is inside E:\CodeBase but not the folder itself (so `own_rows` has to add it).
    #[test]
    #[ignore]
    fn own_row_is_missing_from_the_query() {
        use fmcore::evipc::*;
        let sp = super::SearchPrefs { places: vec![(r"E:\".into(), false), (r"E:\CodeBase".into(), true)], ..Default::default() };
        let q = format!("codebase {}", sp.place_terms());
        let r = query(&q, 500, REQ_NAME | REQ_PATH, SORT_NAME, false, std::time::Duration::from_secs(5)).expect("Everything must be running");
        let has = r.items.iter().any(|i| i.full().eq_ignore_ascii_case(r"E:\CodeBase"));
        println!("query {q}: {} results, folder itself returned: {has}; own_rows: {:?}", r.total, sp.own_rows("codebase"));
        assert!(!has && r.total > 0);
        assert_eq!(sp.own_rows("codebase"), vec![std::path::PathBuf::from(r"E:\CodeBase")]);
    }
}

#[cfg(test)]
mod hidden_timing {
    /// cargo test hidden_cost -- --ignored --nocapture: how long the hidden-folder check takes on real results
    #[test]
    #[ignore]
    fn hidden_cost() {
        use fmcore::evipc::*;
        for w in ["lumen", "gears", "settings", "a", "settings", "a"] {
            let t0 = std::time::Instant::now();
            let r = query(&format!("{w} !\\."), 1500, REQ_NAME | REQ_PATH | REQ_SIZE | REQ_MODIFIED | REQ_ATTRS, SORT_DATE_MODIFIED_DESC, false, std::time::Duration::from_secs(3));
            let r = match r {
                Ok(r) => r,
                Err(e) => {
                    println!("{w}: error {e} after {:?}", t0.elapsed());
                    continue;
                }
            };
            let q = t0.elapsed();
            let t1 = std::time::Instant::now();
            let mut cache = crate::app::HIDDEN_DIRS.lock().unwrap();
            let kept = r.items.iter().filter(|i| i.attrs & 0x2 == 0 && !crate::app::in_hidden_folder(std::path::Path::new(&i.path), &mut cache)).count();
            println!("{w}: {} items, query {:?}, hidden check {:?} ({} folders read), kept {kept}", r.items.len(), q, t1.elapsed(), cache.len());
        }
    }
}

#[cfg(test)]
mod real_rules_timing {
    /// cargo test real_rules -- --ignored --nocapture: the user's own Settings > Search rules, timed in Everything
    #[test]
    #[ignore]
    fn real_rules() {
        use fmcore::evipc::*;
        let sp = super::SearchPrefs::load(&fmcore::pins::config());
        let s = super::Search::new("", true);
        println!("terms: {}", sp.terms());
        for w in ["l", "lu", "lum", "lumen", "a", "settings"] {
            for (name, q) in [("plain", w.to_string()), ("rules", format!("{}{w}", sp.terms()))] {
                let _ = &s;
                let t0 = std::time::Instant::now();
                let r = query(&q, 1500, REQ_NAME | REQ_PATH | REQ_SIZE | REQ_MODIFIED | REQ_ATTRS, SORT_DATE_MODIFIED_DESC, false, std::time::Duration::from_secs(5));
                println!("{w:>9} {name}: {:?} ({})", t0.elapsed(), r.map(|r| r.total.to_string()).unwrap_or_else(|e| e));
            }
        }
    }
}

/// Search words with every run of spaces folded to one (what Everything sees: "a  b " = "a b").
pub fn fold_words(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod quiet_tests {
    use super::*;
    #[test]
    fn empty_answer_stays_on_screen_only_for_more_letters() {
        let mut s = Search::new("zzz", false);
        s.busy = true;
        s.was_empty = true;
        s.done_words = "zzzx".into();
        // a Backspace: fewer letters can find what more letters did not
        s.pending_words = "zzz".into();
        assert!(!s.quiet());
        // one more letter on an empty answer: nothing new can appear, the list stays as it is
        s.done_words = "zz".into();
        assert!(s.quiet());
    }
}

#[cfg(test)]
mod view_memory_tests {
    use super::*;

    #[test]
    fn each_folder_and_drive_keeps_its_own_view() {
        let mut m = ViewMemory::default();
        let pics = Loc::Folder(PathBuf::from("C:/Users/Me/Pictures"));
        let drive = Loc::Folder(PathBuf::from("D:/"));
        assert_eq!(m.get(&pics), Some(View::Details));
        assert!(m.set(&pics, View::Grid));
        assert!(m.set(&drive, View::Grid));
        // case and a trailing slash do not matter; other folders (even below) stay Details
        assert_eq!(m.get(&Loc::Folder(PathBuf::from("c:/users/me/pictures/"))), Some(View::Grid));
        assert_eq!(m.get(&Loc::Folder(PathBuf::from("D:"))), Some(View::Grid));
        assert_eq!(m.get(&Loc::Folder(PathBuf::from("C:/Users/Me/Pictures/2024"))), Some(View::Details));
        // pages with their own layout keep none
        assert_eq!(m.get(&Loc::ThisPc), None);
        assert!(!m.set(&Loc::Settings, View::Grid));
        // the same choice again changes nothing; Details is the default and is not stored
        m.set(&pics, View::Grid);
        assert!(!m.set(&pics, View::Grid));
        assert!(m.set(&pics, View::Details));
        assert_eq!(m.to_json()["views"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn kept_small_and_survives_a_save() {
        let mut m = ViewMemory::default();
        for i in 0..VIEW_MAX + 25 {
            m.set(&Loc::Folder(PathBuf::from(format!("E:/f{i}"))), View::Grid);
        }
        let back = ViewMemory::from_json(&m.to_json());
        assert_eq!(back, m);
        assert_eq!(m.to_json()["views"].as_array().unwrap().len(), VIEW_MAX);
        // the oldest went first; a folder set again moves to the newest end
        assert_eq!(m.get(&Loc::Folder(PathBuf::from("E:/f0"))), Some(View::Details));
        assert_eq!(m.get(&Loc::Folder(PathBuf::from(format!("E:/f{}", VIEW_MAX + 24)))), Some(View::Grid));
        m.set(&Loc::Folder(PathBuf::from("E:/f30")), View::Grid);
        m.set(&Loc::Folder(PathBuf::from("E:/new")), View::Grid);
        assert_eq!(m.get(&Loc::Folder(PathBuf::from("E:/f30"))), Some(View::Grid));
        // a broken file reads as empty
        assert_eq!(ViewMemory::from_json(&serde_json::json!({"views": [[1, 2], ["x", "nope"]]})), ViewMemory::default());
    }
}

#[cfg(test)]
mod peek_tests {
    use super::*;

    #[test]
    fn folder_preview_takes_the_first_two_pictures() {
        let d = std::env::temp_dir().join(format!("wfm-peek-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub.png")).unwrap();
        for f in ["a.txt", "b.mp4", "c.jpg", "d.png", "e.jpg"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        let names = |v: Vec<PathBuf>| v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        // pictures first, in name order; a folder named like a picture is not one
        assert_eq!(names(peek_files(&d)), ["c.jpg", "d.png"]);
        for f in ["c.jpg", "d.png", "e.jpg"] {
            std::fs::remove_file(d.join(f)).unwrap();
        }
        // no pictures: the videos
        assert_eq!(names(peek_files(&d)), ["b.mp4"]);
        std::fs::remove_file(d.join("b.mp4")).unwrap();
        assert!(peek_files(&d).is_empty());
        assert!(peek_files(&d.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn old_compact_list_entries_load_as_details() {
        assert_eq!(View::from_saved("list"), Some(View::Details));
        assert_eq!(View::from_saved("compact"), Some(View::Details));
        assert_eq!(View::from_saved("grid"), Some(View::Grid));
        assert_eq!(View::from_name("list"), None, "gui view list is gone");
        let v = serde_json::json!({"views": [["d:\\old", "list"], ["d:\\pics", "grid"], ["d:\\x", "nonsense"]]});
        let m = ViewMemory::from_json(&v);
        assert_eq!(m.get(&Loc::Folder(PathBuf::from(r"D:\old"))), Some(View::Details));
        assert_eq!(m.get(&Loc::Folder(PathBuf::from(r"D:\pics"))), Some(View::Grid));
        assert_eq!(m.to_json()["views"].as_array().unwrap().len(), 1, "only the Grid entry is kept");
    }
}

/// The address bar of a folder on a phone: This PC › the phone › its storage › ...
pub fn phone_crumbs(loc: &Loc) -> Option<Vec<(String, Loc)>> {
    let Loc::Folder(p) = loc else { return None };
    if !fmcore::phone::is(p) {
        return None;
    }
    let mut v = vec![("This PC".to_string(), Loc::ThisPc)];
    let mut at = fmcore::phone::PREFIX.to_string();
    for part in fmcore::phone::parts(p) {
        if !at.ends_with('\\') {
            at.push('\\');
        }
        at.push_str(&part);
        v.push((part, Loc::Folder(PathBuf::from(&at))));
    }
    Some(v)
}

/// The address bar of a library page: This PC › Videos (› the folder).
pub fn lib_crumbs(loc: &Loc) -> Option<Vec<(String, Loc)>> {
    let Loc::Lib(id, dir) = loc else { return None };
    let mut v = vec![("This PC".to_string(), Loc::ThisPc), (lib_name(id), Loc::Lib(id.clone(), None))];
    if let Some(d) = dir {
        v.push((folder_title(d), loc.clone()));
    }
    Some(v)
}

#[cfg(test)]
mod lib_tests {
    use super::*;

    #[test]
    fn library_places_have_their_own_keys_paths_and_crumbs() {
        let list = Loc::Lib("music".into(), None);
        let dir = Loc::Lib("music".into(), Some(PathBuf::from(r"D:\Songs\Album")));
        // a library's list is no folder; one of its folders is that folder (paste, details, watching)
        assert_eq!(list.path(), None);
        assert_eq!(dir.path(), Some(Path::new(r"D:\Songs\Album")));
        assert!(list.is_lib_list() && !dir.is_lib_list());
        assert_eq!(dir.title(), "Album");
        // views are remembered apart from the plain folder
        assert_eq!(view_key(&list).as_deref(), Some("::lib:music"));
        assert_eq!(view_key(&dir).as_deref(), Some(r"::lib:music:d:\songs\album"));
        assert_ne!(view_key(&dir), view_key(&Loc::Folder(PathBuf::from(r"D:\Songs\Album"))));
        let c = lib_crumbs(&dir).unwrap();
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].1, Loc::ThisPc);
        assert_eq!(c[1].1, list);
        assert_eq!(c[2].0, "Album");
        assert!(lib_crumbs(&Loc::ThisPc).is_none());
        assert_eq!(lib_tile_id(Path::new("::lib::pictures")).as_deref(), Some("pictures"));
        assert_eq!(lib_tile_id(Path::new(r"C:\x")), None);
    }

    #[test]
    fn library_folders_sort_by_how_many_files_under_type() {
        let mk = |n: &str, c: u32| Item { name: n.into(), path: PathBuf::from(n), is_dir: true, size: None, modified: 0, attrs: 0, kind: Kind::Folder, folder: String::new(), hl: vec![], recycled: None, empty: false, count: c };
        let mut p = Pane::new(Loc::Lib("music".into(), None));
        p.items = vec![mk("a", 3), mk("b", 10), mk("c", 1)];
        p.sort = (SortCol::Type, true);
        p.sort_items();
        assert_eq!(p.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), vec!["b", "a", "c"]);
    }

    #[test]
    fn files_go_on_shelves_and_a_folded_shelf_keeps_its_place() {
        let mk = |p: &str| {
            let path = PathBuf::from(p);
            Item { name: path.file_name().unwrap().to_string_lossy().into_owned(), path, is_dir: false, size: Some(1), modified: 9, attrs: 0, kind: Kind::Pdf, folder: String::new(), hl: vec![], recycled: None, empty: false, count: 0 }
        };
        let roots = vec![r"D:\eBook".to_string()];
        let mut p = Pane::new(Loc::Lib("books".into(), None));
        p.lib_view = 2;
        p.shelf_all = vec![mk(r"D:\eBook\Programming\Python\b.pdf"), mk(r"D:\eBook\Art\x.pdf"), mk(r"D:\eBook\Programming\a.pdf"), mk(r"D:\eBook\Art\c.pdf"), mk(r"D:\eBook\top.pdf")];
        p.reshelve(&roots);
        assert!(p.shelved());
        assert_eq!(p.shelves.iter().map(|s| (s.name.as_str(), s.start, s.count)).collect::<Vec<_>>(), vec![("Art", 0, 2), ("eBook", 2, 1), ("Programming", 3, 2)]);
        assert_eq!(p.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), vec!["c.pdf", "x.pdf", "top.pdf", "a.pdf", "b.pdf"]);
        // the shelf sort is fixed: a sort column does not move the files
        p.sort = (SortCol::Date, true);
        p.sort_items();
        assert_eq!(p.items[0].name, "c.pdf");
        assert_eq!((p.shelf_at(0), p.shelf_at(2), p.shelf_at(4)), (0, 1, 2));
        // Grid at 2 columns: Art takes one row, eBook one, Programming one
        assert_eq!((p.shelf_rows_before(1, 2), p.shelf_rows_before(2, 2), p.shelf_rows_before(3, 2)), (1, 2, 3));
        // fold eBook: its file leaves the rows, its title stays with its count
        p.shelf_closed.insert(r"d:\ebook".into());
        p.reshelve(&roots);
        assert_eq!(p.items.len(), 4);
        assert!(p.shelves[1].closed && p.shelves[1].count == 0 && p.shelves[1].total == 1);
        assert_eq!(p.shelf_at(2), 2);
        assert_eq!(p.shelf_rows_before(3, 2), 2);
        assert_eq!(p.shelf_all.len(), 5);
        // a search in the library shows no shelves
        p.lib_view = 1;
        assert!(!p.shelved() && !p.lib_list());
    }

    #[test]
    fn phone_search_scope_and_filters() {
        assert!(!default_scope_pc(true, Some(Path::new(r"\\?\phone\Dev\Storage"))));
        assert!(default_scope_pc(true, Some(Path::new(r"C:\Users"))));
        assert!(!default_scope_pc(false, Some(Path::new(r"C:\Users"))));
        assert!(default_scope_pc(true, None));
        let now = 10_000u64 * 864_000_000_000;
        let day = 864_000_000_000;
        // type: Folders (1), Images (3)
        assert!(matches_search_filters(1, 0, 0, "DCIM", true, None, 0, now));
        assert!(!matches_search_filters(1, 0, 0, "a.jpg", false, Some(10), 0, now));
        assert!(matches_search_filters(3, 0, 0, "a.JPG", false, Some(10), 0, now));
        assert!(!matches_search_filters(3, 0, 0, "a.pdf", false, Some(10), 0, now));
        // size: 1-100 MB (2)
        assert!(matches_search_filters(0, 2, 0, "a.bin", false, Some(5 << 20), 0, now));
        assert!(!matches_search_filters(0, 2, 0, "a.bin", false, Some(100), 0, now));
        assert!(!matches_search_filters(0, 2, 0, "dir", true, Some(5 << 20), 0, now));
        // date: Today (1), Older (5)
        assert!(matches_search_filters(0, 0, 1, "a.bin", false, Some(1), now - day / 2, now));
        assert!(!matches_search_filters(0, 0, 1, "a.bin", false, Some(1), now - 2 * day, now));
        assert!(matches_search_filters(0, 0, 5, "a.bin", false, Some(1), now - 400 * day, now));
        assert!(!matches_search_filters(0, 0, 1, "a.bin", false, Some(1), 0, now));
        // can_refine only when done_words is set and not busy
        let mut s = Search::new("img", false);
        assert!(!s.can_refine("img1", true));
        s.done_words = "img".into();
        s.total = 0;
        assert!(s.can_refine("img1", true));
        s.busy = true;
        assert!(!s.can_refine("img1", true));
    }
}
