//! Libraries: virtual drives that gather one kind of file from the whole PC. A library is a name and a set of file
//! extensions; opening it lists every folder that holds such files (from the Everything index, never a disk walk),
//! and a folder opened inside it shows only those files. Videos, Music and Pictures come by default; the user can
//! remove them and make, edit or delete their own (`libraries.json` in the data dir). A library may also name the
//! folders it looks in (none = every drive); system and junk places stay out unless a chosen folder is inside one.
//! The file type `*` means every file (then at least one folder must be chosen).
use crate::util::{Res, data_dir};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Library {
    /// stable key (tabs, saved views, the pipe): "videos", "music", "pictures", or one made from the name
    pub id: String,
    pub name: String,
    /// "videos" | "music" | "pictures" for the built-in ones (their icon and words), "" for the user's own
    pub kind: String,
    /// lower case, no dot; `["*"]` = every file
    pub exts: Vec<String>,
    /// the folders it looks in (with their sub-folders); empty = every drive
    pub paths: Vec<String>,
    /// the icon the user picked (one of [`ICONS`]); "" = the one of its kind
    pub icon: String,
    /// folders left out (with their sub-folders), e.g. by "Exclude from library"
    pub excluded: Vec<String>,
    /// turned off: not in the sidebar or on This PC (only the built-in ones; the user's own are removed instead)
    pub hidden: bool,
    /// File view: the files themselves (no folder list); saved as "view": "files" | "folders" (old files: folders)
    pub files: bool,
    /// File view laid out on shelves (one titled section per folder) instead of one plain run; "layout": "shelves" | "plain"
    pub shelves: bool,
}

impl Library {
    /// What one file of this library is called: ("video", "videos").
    pub fn noun(&self) -> (&'static str, &'static str) {
        match self.kind.as_str() {
            "videos" => ("video", "videos"),
            "music" => ("song", "songs"),
            "pictures" => ("picture", "pictures"),
            _ => ("file", "files"),
        }
    }
    /// "12 videos", "1 song".
    pub fn count_text(&self, n: u32) -> String {
        let (one, many) = self.noun();
        format!("{n} {}", if n == 1 { one } else { many })
    }
    /// Does a file name belong to this library?
    pub fn matches(&self, name: &str) -> bool {
        if self.any_type() {
            return true;
        }
        match name.rsplit_once('.') {
            Some((_, ext)) => {
                let e = ext.to_ascii_lowercase();
                self.exts.contains(&e)
            }
            _ => false,
        }
    }
    /// The Everything query for every file of this library outside system and junk places.
    pub fn query(&self) -> String {
        let mut q = query_in(&self.exts, &self.paths);
        for x in &self.excluded {
            let x = x.trim_end_matches('\\');
            q += &format!(" !\"{x}\\\"");
        }
        q
    }
    /// Videos, Music or Pictures: these can be turned off, never removed.
    pub fn built_in(&self) -> bool {
        matches!(self.kind.as_str(), "videos" | "music" | "pictures")
    }
    /// Which icon it shows: the picked one, else its kind's.
    pub fn look(&self) -> &str {
        if self.icon.is_empty() { &self.kind } else { &self.icon }
    }
    /// Every file type (`*`)?
    pub fn any_type(&self) -> bool {
        self.exts.iter().any(|e| e == "*")
    }
    /// Is a folder of the Everything reply one this library shows (inside its folders, not a system or junk place)?
    pub fn keeps(&self, folder: &str) -> bool {
        !skipped_in(folder, &self.paths) && !under_any(folder, &self.excluded)
    }
    /// A file of a folder opened inside this library: its type, and a `.ts` must be a real video stream (over 1 MB),
    /// not a TypeScript source file.
    pub fn matches_file(&self, name: &str, size: Option<u64>) -> bool {
        self.matches(name) && (self.any_type() || !name.to_ascii_lowercase().ends_with(".ts") || size.unwrap_or(0) >= TS_MIN)
    }
}

/// Effective content profile of a library (drives adaptive columns and contextual toolbar actions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LibProfile {
    General,
    Music,
    Videos,
    Pictures,
    Documents,
}

impl LibProfile {
    pub fn key(self) -> &'static str {
        match self {
            LibProfile::General => "general",
            LibProfile::Music => "music",
            LibProfile::Videos => "videos",
            LibProfile::Pictures => "pictures",
            LibProfile::Documents => "documents",
        }
    }
}

pub const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v", "flv", "mpg", "mpeg", "3gp", "ts", "m2ts", "vob", "ogv"];
pub const MUSIC_EXTS: &[&str] = &["mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma", "alac", "aiff", "aif", "ape", "mka"];
pub const PICTURE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "bmp", "tif", "tiff", "jxl", "raw", "cr2", "cr3", "nef", "arw", "dng", "orf", "rw2"];
pub const DOC_EXTS: &[&str] = &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "md", "csv", "epub", "djvu"];

impl Library {
    /// Classify a library (built-in or user-created) by its kind or extensions so columns and toolbar
    /// actions adapt automatically.
    pub fn profile(&self) -> LibProfile {
        match self.kind.as_str() {
            "music" => return LibProfile::Music,
            "videos" => return LibProfile::Videos,
            "pictures" => return LibProfile::Pictures,
            _ => {}
        }
        if self.any_type() || self.exts.is_empty() {
            return LibProfile::General;
        }
        let n = self.exts.len();
        let count = |set: &[&str]| self.exts.iter().filter(|e| set.contains(&e.as_str())).count();
        let scores = [
            (LibProfile::Music, count(MUSIC_EXTS)),
            (LibProfile::Videos, count(VIDEO_EXTS)),
            (LibProfile::Pictures, count(PICTURE_EXTS)),
            (LibProfile::Documents, count(DOC_EXTS)),
        ];
        if let Some((best, hits)) = scores.into_iter().max_by_key(|(_, c)| *c)
            && hits > 0
            && hits * 2 >= n
        {
            return best;
        }
        LibProfile::General
    }
}

/// The three built-in libraries, in sidebar order.
pub fn defaults() -> Vec<Library> {
    let mk = |id: &str, name: &str, exts: &[&str]| Library { id: id.into(), name: name.into(), kind: id.into(), exts: exts.iter().map(|e| e.to_string()).collect(), paths: vec![], icon: String::new(), excluded: vec![], hidden: false, files: false, shelves: false };
    vec![mk("videos", "Videos", VIDEO_EXTS), mk("music", "Music", MUSIC_EXTS), mk("pictures", "Pictures", PICTURE_EXTS)]
}

/// Places that never hold a person's own media (lower case, backslashes around): Windows, programs, app data,
/// caches, build output, game installs, the Recycle Bin. Folders under them are left out of every library.
pub const SKIP: &[&str] = &[
    "\\appdata\\", "\\program files\\", "\\program files (x86)\\", "\\programdata\\", "\\$recycle.bin\\", "\\system volume information\\",
    "\\windowsapps\\", "\\$windows.~ws\\", "\\$windows.~bt\\", "\\$winreagent\\", "\\msocache\\", "\\recovery\\", "\\node_modules\\", "\\.git\\",
    "\\site-packages\\", "\\__pycache__\\", "\\.venv\\", "\\venv\\", "\\.cache\\", "\\cache\\", "\\caches\\", "\\temp\\", "\\tmp\\",
    "\\target\\debug\\", "\\target\\release\\", "\\.gradle\\", "\\.m2\\", "\\.cargo\\", "\\.npm\\", "\\.vs\\", "\\obj\\debug\\",
    "\\obj\\release\\", "\\.next\\", "\\.dart_tool\\", "\\build\\intermediates\\", "\\build\\generated\\", "\\steamapps\\",
    "\\steamlibrary\\", "\\epic games\\", "\\xboxgames\\", "\\riot games\\", "\\gog galaxy\\", "\\ea games\\", "\\ubisoft game launcher\\",
];

/// The terms that keep the biggest junk places out of the Everything reply itself (the rest is [`skipped`]).
const QUERY_SKIP: &[&str] = &["!\\appdata\\", "!c:\\windows\\", "!\"\\program files\"", "!\\programdata\\", "!\\$recycle.bin\\", "!\\node_modules\\", "!\\steamapps\\", "!\\windowsapps\\", "!\\."];

/// Is a folder in a system or junk place (or a hidden dot folder)?
pub fn skipped(folder: &str) -> bool {
    let mut s = folder.to_lowercase().replace('/', "\\");
    if !s.ends_with('\\') {
        s.push('\\');
    }
    if s.get(3..).is_some_and(|r| r.starts_with("windows\\")) {
        return true;
    }
    s.contains("\\.") || SKIP.iter().any(|j| s.contains(j))
}

/// Lower case, `\` separators, ending in `\`.
fn norm_dir(p: &str) -> String {
    let mut s = p.trim().to_lowercase().replace('/', "\\");
    if !s.ends_with('\\') {
        s.push('\\');
    }
    s
}

/// Smallest `.ts` file taken as a video (TypeScript sources share the extension).
pub const TS_MIN: u64 = 1 << 20;

/// Is a folder one of `dirs` or inside one?
pub fn under_any(folder: &str, dirs: &[String]) -> bool {
    let s = norm_dir(folder);
    dirs.iter().any(|d| s.starts_with(&norm_dir(d)))
}

/// Is a folder skipped when the library looks only in `roots` (empty = every drive)? Outside every root: yes. Inside
/// one: the usual [`skipped`] places, except those the chosen root itself is in (the user picked that place on purpose).
pub fn skipped_in(folder: &str, roots: &[String]) -> bool {
    if roots.is_empty() {
        return skipped(folder);
    }
    let s = norm_dir(folder);
    let Some(r) = roots.iter().map(|r| norm_dir(r)).filter(|r| s.starts_with(r.as_str())).max_by_key(|r| r.len()) else { return true };
    let win = |x: &str| x.get(3..).is_some_and(|t| t.starts_with("windows\\"));
    (win(&s) && !win(&r)) || (s.contains("\\.") && !r.contains("\\.")) || SKIP.iter().any(|j| s.contains(j) && !r.contains(j))
}

/// `file: ext:mp3;flac <skip terms>` for these extensions.
pub fn query_for(exts: &[String]) -> String {
    query_in(exts, &[])
}

/// The Everything query for these types (`*` = any file) inside these folders (none = every drive). A skip term is
/// left out when a chosen folder is itself inside that place.
pub fn query_in(exts: &[String], roots: &[String]) -> String {
    let list: Vec<&str> = exts.iter().map(|e| e.as_str()).filter(|e| !e.is_empty()).collect();
    let mut q = if list.contains(&"*") || list.is_empty() {
        "file:".to_string()
    } else if list.contains(&"ts") {
        // .ts is also TypeScript: only files over 1 MB count
        let rest: Vec<&str> = list.iter().copied().filter(|e| *e != "ts").collect();
        if rest.is_empty() { "file: ext:ts size:>1mb".to_string() } else { format!("file: <ext:{}|<ext:ts size:>1mb>>", rest.join(";")) }
    } else {
        format!("file: ext:{}", list.join(";"))
    };
    let rs: Vec<String> = roots.iter().map(|r| norm_dir(r)).collect();
    if !rs.is_empty() {
        let any: Vec<String> = roots
            .iter()
            .map(|r| {
                let mut x = r.trim().replace('/', "\\");
                if !x.ends_with('\\') {
                    x.push('\\');
                }
                format!("\"{x}\"")
            })
            .collect();
        q += &format!(" <{}>", any.join("|"));
    }
    for t in QUERY_SKIP {
        let core = t.trim_start_matches('!').trim_matches('"').to_lowercase();
        if !rs.iter().any(|r| r.contains(&core)) {
            q.push(' ');
            q += t;
        }
    }
    q
}

/// Parse what the user typed as file types: "mp3, .flac; *.wav ogg" -> ["mp3", "flac", "wav", "ogg"] (lower case, no
/// dots, each once). Errors name the first bad one.
pub fn parse_exts(text: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = vec![];
    for raw in text.split(|c: char| c == ',' || c == ';' || c == '|' || c.is_whitespace()) {
        if matches!(raw.trim(), "*" | "*.*" | ".*") {
            return Ok(vec!["*".into()]);
        }
        let e = raw.trim().trim_start_matches('*').trim_start_matches('.').trim().to_lowercase();
        if e.is_empty() {
            continue;
        }
        if e.len() > 16 || !e.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '~') {
            return Err(format!("\u{201C}{}\u{201D} is not a file type", raw.trim()));
        }
        if !out.contains(&e) {
            out.push(e);
        }
    }
    if out.is_empty() {
        return Err("Type at least one file type, for example mp3".into());
    }
    if out.len() > 60 {
        return Err("Up to 60 file types".into());
    }
    Ok(out)
}

/// The types as the user reads and edits them: "mp3, flac, wav".
pub fn exts_text(exts: &[String]) -> String {
    if exts.iter().any(|e| e == "*") { "*.*".into() } else { exts.join(", ") }
}

/// A short line of the types: ".mp3 .flac .wav +4".
pub fn exts_short(exts: &[String], max: usize) -> String {
    if exts.iter().any(|e| e == "*") {
        return "All files".into();
    }
    let mut s = exts.iter().take(max).map(|e| format!(".{e}")).collect::<Vec<_>>().join(" ");
    if exts.len() > max {
        s += &format!(" +{}", exts.len() - max);
    }
    s
}

/// Most folders one library may look in.
pub const MAX_PATHS: usize = 15;
/// Most folders one library may leave out.
pub const MAX_EXCLUDED: usize = 100;

/// Add a folder to a library: it leaves the excluded list and joins the folders. A library that looks in every drive
/// has it already (unless it is a system place).
pub fn with_folder(mut lib: Library, folder: &str) -> Result<Library, String> {
    let n = norm_dir(folder);
    lib.excluded.retain(|x| !norm_dir(x).starts_with(&n) && !n.starts_with(&norm_dir(x)));
    if lib.paths.is_empty() {
        return if skipped(folder) { Err(format!("{} looks in every drive, but not in system folders", lib.name)) } else { Ok(lib) };
    }
    let mut v = lib.paths.clone();
    v.push(folder.to_string());
    lib.paths = clean_paths(&v)?;
    Ok(lib)
}

/// Leave folders out of a library: a chosen folder itself is removed from its folders, any other one is excluded.
/// The library's last chosen folder cannot go (it would then look in every drive).
pub fn without_folders(mut lib: Library, folders: &[String]) -> Result<Library, String> {
    for f in folders {
        let n = norm_dir(f);
        if let Some(i) = lib.paths.iter().position(|p| norm_dir(p) == n) {
            if lib.paths.len() == 1 {
                return Err(format!("{} is the only folder of {}: add another folder first, or remove the library", f, lib.name));
            }
            lib.paths.remove(i);
            continue;
        }
        if !under_any(f, &lib.excluded) {
            lib.excluded.retain(|x| !norm_dir(x).starts_with(&n));
            lib.excluded.push(f.trim_end_matches('\\').to_string());
        }
    }
    if lib.excluded.len() > MAX_EXCLUDED {
        return Err(format!("Up to {MAX_EXCLUDED} excluded folders"));
    }
    Ok(lib)
}

/// The icons a library can have ("" or "library" = the plain library icon).
pub const ICONS: &[&str] = &["library", "videos", "music", "pictures", "notes", "saved", "devices", "books", "code", "archive", "work", "games", "star",
    "heart", "camera", "cloud", "home", "people", "mail", "globe", "school", "shop", "flag", "design", "mic", "idea", "health"];
// (notes / saved / devices are near Documents / Downloads / Desktop in meaning, but not the sidebar's own icons)

/// The chosen folders, cleaned: full paths only, each once, none inside another one.
pub fn clean_paths(paths: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = vec![];
    for p in paths {
        let p = p.trim().trim_end_matches(['\\', '/']).replace('/', "\\");
        let p = if p.len() == 2 && p.ends_with(':') { format!("{p}\\") } else { p };
        if p.is_empty() {
            continue;
        }
        let b = p.as_bytes();
        if !(b.len() >= 3 && b[1] == b':' && b[2] == b'\\') && !p.starts_with("\\\\") {
            return Err(format!("\u{201C}{p}\u{201D} is not a full folder path"));
        }
        out.push(p);
    }
    let mut keep: Vec<String> = vec![];
    for p in &out {
        let n = norm_dir(p);
        let inside = out.iter().any(|q| {
            let m = norm_dir(q);
            n.starts_with(&m) && n != m
        });
        if inside || keep.iter().any(|k| norm_dir(k) == n) {
            continue;
        }
        keep.push(p.clone());
    }
    if keep.len() > MAX_PATHS {
        return Err(format!("Up to {MAX_PATHS} folders"));
    }
    Ok(keep)
}

/// Check a library being saved: a name, its types, and a name no other library has. `editing` = the id it replaces.
pub fn validate(all: &[Library], editing: Option<&str>, name: &str, exts_typed: &str) -> Result<(String, Vec<String>), String> {
    validate_in(all, editing, name, exts_typed, &[]).map(|(n, e, _)| (n, e))
}

/// [`validate`] with the folders it looks in (cleaned by [`clean_paths`]); every type (`*`) needs a folder.
pub fn validate_in(all: &[Library], editing: Option<&str>, name: &str, exts_typed: &str, paths: &[String]) -> Result<(String, Vec<String>, Vec<String>), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the library a name".into());
    }
    if name.chars().count() > 40 {
        return Err("The name is too long".into());
    }
    if all.iter().any(|l| Some(l.id.as_str()) != editing && l.name.trim().eq_ignore_ascii_case(name)) {
        return Err(format!("There is a library called {name} already"));
    }
    let exts = parse_exts(exts_typed)?;
    let paths = clean_paths(paths)?;
    if exts.iter().any(|e| e == "*") && paths.is_empty() {
        return Err("For all file types, add at least one folder".into());
    }
    Ok((name.to_string(), exts, paths))
}

/// A new id from a name, different from every id in `all`.
pub fn new_id(name: &str, all: &[Library]) -> String {
    let base: String = name.trim().to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    let base = base.trim_matches('-').to_string();
    let base = if base.is_empty() { "library".to_string() } else { base };
    let mut id = base.clone();
    let mut k = 2;
    while all.iter().any(|l| l.id == id) {
        id = format!("{base}-{k}");
        k += 1;
    }
    id
}

pub fn to_json(all: &[Library]) -> Value {
    json!({"libraries": all.iter().map(|l| json!({"id": l.id, "name": l.name, "kind": l.kind, "exts": l.exts, "paths": l.paths, "icon": l.icon, "excluded": l.excluded, "hidden": l.hidden,
        "view": if l.files { "files" } else { "folders" }, "layout": if l.shelves { "shelves" } else { "plain" }})).collect::<Vec<_>>()})
}

/// Libraries from saved JSON (bad entries dropped); None when it holds no list at all.
pub fn from_json(v: &Value) -> Option<Vec<Library>> {
    let arr = v["libraries"].as_array()?;
    let mut out: Vec<Library> = vec![];
    for x in arr {
        let (Some(id), Some(name)) = (x["id"].as_str(), x["name"].as_str()) else { continue };
        let exts: Vec<String> = x["exts"].as_array().map(|a| a.iter().filter_map(|e| e.as_str()).map(|e| e.to_lowercase()).filter(|e| !e.is_empty()).collect()).unwrap_or_default();
        if id.is_empty() || name.trim().is_empty() || exts.is_empty() || out.iter().any(|l| l.id == id) {
            continue;
        }
        let kind = x["kind"].as_str().unwrap_or("").to_string();
        let paths: Vec<String> = x["paths"].as_array().map(|a| a.iter().filter_map(|e| e.as_str()).map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect()).unwrap_or_default();
        if exts.iter().any(|e| e == "*") && paths.is_empty() {
            continue;
        }
        let icon = x["icon"].as_str().filter(|i| ICONS.contains(i)).unwrap_or("").to_string();
        let excluded: Vec<String> = x["excluded"].as_array().map(|a| a.iter().filter_map(|e| e.as_str()).map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect()).unwrap_or_default();
        let hidden = x["hidden"].as_bool().unwrap_or(false);
        // older files have no view: they keep the folder list
        let files = x["view"].as_str() == Some("files");
        let shelves = x["layout"].as_str() == Some("shelves");
        out.push(Library { id: id.into(), name: name.into(), kind, exts, paths, icon, excluded, hidden, files, shelves });
    }
    Some(out)
}

fn file() -> std::path::PathBuf {
    data_dir().join("libraries.json")
}

static ALL: Mutex<Option<Vec<Library>>> = Mutex::new(None);

/// The saved list with every built-in library present: one removed by an older version comes back turned off.
pub fn with_defaults(mut list: Vec<Library>) -> Vec<Library> {
    for (k, d) in defaults().into_iter().enumerate() {
        if !list.iter().any(|l| l.id == d.id) {
            list.insert(k.min(list.len()), Library { hidden: true, ..d });
        }
    }
    list
}

/// Every library (read once from `libraries.json`; the defaults while that file does not exist).
pub fn all() -> Vec<Library> {
    let mut g = ALL.lock().unwrap();
    if g.is_none() {
        let saved = std::fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| from_json(&v));
        *g = Some(saved.map(with_defaults).unwrap_or_else(defaults));
    }
    g.clone().unwrap_or_default()
}

pub fn get(id: &str) -> Option<Library> {
    all().into_iter().find(|l| l.id == id)
}

/// Save the whole list (an empty list stays empty: the user removed them all).
pub fn save_all(list: &[Library]) -> Res<()> {
    let p = file();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&to_json(list)).unwrap_or_default()).map_err(|e| format!("cannot save the libraries: {e}"))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("cannot save the libraries: {e}"))?;
    *ALL.lock().unwrap() = Some(list.to_vec());
    // a removed library also leaves the sidebar order (made again later, it comes at the end like any new one)
    let mut order = crate::sideorder::SideOrder::load();
    let ids: Vec<String> = list.iter().map(|l| l.id.clone()).collect();
    if order.prune("libraries", &ids) {
        let _ = order.save();
    }
    Ok(())
}

/// Forget the cached list (the next [`all`] reads the file again).
pub fn reload() {
    *ALL.lock().unwrap() = None;
}

/// The built-in libraries that are not in `all` (by id), for "Restore default libraries".
pub fn missing_defaults(all: &[Library]) -> Vec<Library> {
    defaults().into_iter().filter(|d| !all.iter().any(|l| l.id == d.id)).collect()
}

/// One folder of a library: where, how many of its files, their total size and the newest one's time (FILETIME).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: String,
    pub files: u32,
    pub bytes: u64,
    pub newest: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Folders {
    pub folders: Vec<Folder>,
    /// files found (after the skipped places), and whether Everything's reply stopped at the limit
    pub files: u64,
    pub cut: bool,
    pub ms: f64,
}

/// Add one file (its folder, size, time) to the running groups. Files of one folder usually come together (the
/// reply is sorted by path), so the last group is checked first.
pub fn add(groups: &mut Vec<Folder>, index: &mut HashMap<String, usize>, folder: &str, size: Option<u64>, modified: u64) {
    let i = match groups.last() {
        Some(g) if g.path == folder => groups.len() - 1,
        _ => {
            let key = folder.to_lowercase();
            match index.get(&key) {
                Some(i) => *i,
                None => {
                    groups.push(Folder { path: folder.to_string(), files: 0, bytes: 0, newest: 0 });
                    index.insert(key, groups.len() - 1);
                    groups.len() - 1
                }
            }
        }
    };
    let g = &mut groups[i];
    g.files += 1;
    g.bytes += size.unwrap_or(0);
    g.newest = g.newest.max(modified);
}

/// Group files (folder, size, modified) into library folders, leaving out skipped places; newest folder first.
pub fn group<'a>(files: impl IntoIterator<Item = (&'a str, Option<u64>, u64)>) -> Vec<Folder> {
    let mut groups = vec![];
    let mut index = HashMap::new();
    for (folder, size, modified) in files {
        add(&mut groups, &mut index, folder, size, modified);
    }
    finish(groups)
}

fn finish(groups: Vec<Folder>) -> Vec<Folder> {
    finish_in(groups, &[])
}

fn finish_in(mut groups: Vec<Folder>, roots: &[String]) -> Vec<Folder> {
    groups.retain(|g| !skipped_in(&g.path, roots));
    groups.sort_by(|a, b| b.newest.cmp(&a.newest).then_with(|| a.path.cmp(&b.path)));
    groups
}

/// Most files one library asks Everything for (about 200 bytes each in the reply).
pub const MAX_FILES: u32 = 1_000_000;

/// Every folder of a library, from one Everything query (paths, sizes and times only; the reply is walked in place).
pub fn folders(lib: &Library, timeout: Duration) -> Res<Folders> {
    use crate::evipc::*;
    let t0 = std::time::Instant::now();
    let b = query_bytes(&lib.query(), MAX_FILES, REQ_PATH | REQ_SIZE | REQ_MODIFIED, SORT_PATH_ASC, timeout)?;
    let mut groups: Vec<Folder> = vec![];
    let mut index = HashMap::new();
    let mut last: Vec<u8> = vec![];
    let mut last_s = String::new();
    let mut files = 0u64;
    let (total, num) = visit(&b, |e| {
        if e.is_dir {
            return;
        }
        if e.path != last.as_slice() {
            last = e.path.to_vec();
            last_s = utf16le(e.path);
        }
        files += 1;
        add(&mut groups, &mut index, &last_s, e.size, e.modified);
    })
    .ok_or("bad reply from Everything")?;
    let mut folders = finish_in(groups, &lib.paths);
    folders.retain(|f| !under_any(&f.path, &lib.excluded));
    let kept: u64 = folders.iter().map(|f| f.files as u64).sum();
    let _ = files;
    Ok(Folders { folders, files: kept, cut: total > num, ms: t0.elapsed().as_secs_f64() * 1000.0 })
}

/// One file of a library's File view: its folder, name, size, time (FILETIME) and attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibFile {
    pub folder: String,
    pub name: String,
    pub size: Option<u64>,
    pub modified: u64,
    pub attrs: u32,
}

/// Most files the File view lists at once.
pub const MAX_LIST: u32 = 200_000;

/// Every file of a library (its File view), from one Everything query; system, junk and excluded places left out.
/// The flag says the reply stopped at [`MAX_LIST`].
pub fn files(lib: &Library, timeout: Duration) -> Res<(Vec<LibFile>, bool)> {
    use crate::evipc::*;
    let r = query(&lib.query(), MAX_LIST, REQ_NAME | REQ_PATH | REQ_SIZE | REQ_MODIFIED | REQ_ATTRS, SORT_PATH_ASC, false, timeout)?;
    let cut = r.total as usize > r.items.len();
    let mut out = vec![];
    let (mut last, mut keep) = (String::new(), false);
    for it in r.items {
        if it.is_dir {
            continue;
        }
        if it.path != last {
            keep = lib.keeps(&it.path);
            last = it.path.clone();
        }
        if keep && lib.matches_file(&it.name, it.size) {
            out.push(LibFile { folder: it.path, name: it.name, size: it.size, modified: it.modified, attrs: it.attrs });
        }
    }
    Ok((out, cut))
}

/// The shelf a file sits on in the File view: the first folder under the library's chosen folder that holds it
/// (`eBook\Programming\Python\x.pdf` -> `eBook\Programming`; a file right in the chosen folder: that folder). A
/// library with no chosen folders: the file's own folder.
pub fn shelf_of(roots: &[String], folder: &str) -> String {
    let mut f = folder.trim().replace('/', "\\");
    if !f.ends_with('\\') {
        f.push('\\');
    }
    // ASCII lower case keeps every byte where it was, so a matched root's length cuts the original text
    let lf = f.to_ascii_lowercase();
    let root = roots
        .iter()
        .map(|r| {
            let mut r = r.trim().replace('/', "\\").to_ascii_lowercase();
            if !r.ends_with('\\') {
                r.push('\\');
            }
            r
        })
        .filter(|r| lf.starts_with(r.as_str()))
        .max_by_key(|r| r.len());
    let cut = match root {
        Some(r) => match f[r.len()..].split('\\').next().filter(|c| !c.is_empty()) {
            Some(c) => r.len() + c.len(),
            None => r.len(),
        },
        None => f.len(),
    };
    let s = &f[..cut];
    // "D:\" stays as it is, "D:\Books\" -> "D:\Books"
    if s.len() > 3 { s.trim_end_matches('\\').to_string() } else { s.to_string() }
}

/// A shelf's title: the last part of its folder ("D:" for a drive root).
pub fn shelf_name(shelf: &str) -> String {
    let t = shelf.trim_end_matches('\\');
    t.rsplit('\\').next().filter(|x| !x.is_empty()).unwrap_or(t).to_string()
}

/// One shelf of the File view: its folder, title, and its files' run in the shelved list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShelfRange {
    pub path: String,
    pub name: String,
    pub start: usize,
    pub count: usize,
}

/// Put files on shelves: shelves A-Z by title (then by folder), files A-Z by name inside each (natural order, as
/// Explorer sorts). Returns the files in that order and each shelf's run.
pub fn shelve<T>(items: Vec<T>, roots: &[String], folder: impl Fn(&T) -> String, name: impl Fn(&T) -> String) -> (Vec<T>, Vec<ShelfRange>) {
    use crate::list::natural_cmp;
    let mut keyed: Vec<(String, String, String, String, T)> = items
        .into_iter()
        .map(|it| {
            let s = shelf_of(roots, &folder(&it));
            (shelf_name(&s), s.to_lowercase(), s, name(&it), it)
        })
        .collect();
    keyed.sort_by(|a, b| natural_cmp(&a.0, &b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| natural_cmp(&a.3, &b.3)));
    let mut out = Vec::with_capacity(keyed.len());
    let mut shelves: Vec<ShelfRange> = vec![];
    let mut last_key = String::new();
    for (title, key, path, _, it) in keyed {
        if shelves.is_empty() || key != last_key {
            shelves.push(ShelfRange { path, name: title, start: out.len(), count: 0 });
            last_key = key;
        }
        shelves.last_mut().unwrap().count += 1;
        out.push(it);
    }
    (out, shelves)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_parse_like_people_type_them() {
        assert_eq!(parse_exts("mp3, .FLAC; *.wav  ogg|mp3").unwrap(), vec!["mp3", "flac", "wav", "ogg"]);
        assert_eq!(parse_exts(".mp3").unwrap(), vec!["mp3"]);
        assert!(parse_exts("  , ; ").is_err());
        assert!(parse_exts("mp3, a/b").unwrap_err().contains("a/b"));
        assert!(parse_exts("mp3 \"x\"").is_err());
        assert_eq!(exts_text(&parse_exts("mp3 flac").unwrap()), "mp3, flac");
        assert_eq!(exts_short(&parse_exts("a b c d e").unwrap(), 3), ".a .b .c +2");
    }

    #[test]
    fn names_are_checked_and_ids_stay_unique() {
        let all = defaults();
        assert!(validate(&all, None, "  ", "mp3").is_err());
        assert!(validate(&all, None, "music", "mp3").unwrap_err().contains("already"));
        // editing Music may keep its own name
        assert_eq!(validate(&all, Some("music"), "Music", "mp3 flac").unwrap(), ("Music".to_string(), vec!["mp3".to_string(), "flac".to_string()]));
        assert!(validate(&all, None, "Podcasts", "").is_err());
        assert_eq!(new_id("My MP3s!", &all), "my-mp3s");
        assert_eq!(new_id("Music", &all), "music-2");
        assert_eq!(new_id("آهنگ ها", &all), "آهنگ-ها");
        assert_eq!(new_id("***", &all), "library");
    }

    #[test]
    fn files_match_by_extension_only() {
        let m = &defaults()[1];
        assert!(m.matches("Song.MP3"));
        assert!(m.matches("a.b.flac"));
        assert!(!m.matches("mp3"));
        assert!(!m.matches("cover.jpg"));
        assert!(!m.matches("notes.mp3.txt"));
        assert_eq!(m.count_text(1), "1 song");
        assert_eq!(defaults()[0].count_text(12), "12 videos");
        assert_eq!(defaults()[0].profile(), LibProfile::Videos);
        assert_eq!(defaults()[1].profile(), LibProfile::Music);
        assert_eq!(defaults()[2].profile(), LibProfile::Pictures);
        let custom_music = Library { id: "beats".into(), name: "Beats".into(), kind: String::new(), exts: vec!["mp3".into(), "flac".into()], paths: vec![], icon: String::new(), excluded: vec![], hidden: false, files: true, shelves: false };
        assert_eq!(custom_music.profile(), LibProfile::Music);
        let custom_docs = Library { id: "books".into(), name: "Books".into(), kind: String::new(), exts: vec!["pdf".into(), "epub".into(), "docx".into()], paths: vec![], icon: String::new(), excluded: vec![], hidden: false, files: true, shelves: false };
        assert_eq!(custom_docs.profile(), LibProfile::Documents);
        let custom_all = Library { id: "all".into(), name: "All".into(), kind: String::new(), exts: vec!["*".into()], paths: vec![r"D:\Work".into()], icon: String::new(), excluded: vec![], hidden: false, files: true, shelves: false };
        assert_eq!(custom_all.profile(), LibProfile::General);
    }

    #[test]
    fn saved_list_round_trips_and_bad_entries_drop() {
        let mut all = defaults();
        all.remove(0);
        all.push(Library { id: "mp3".into(), name: "MP3".into(), kind: String::new(), exts: vec!["mp3".into()], paths: vec![r"D:\Music".into()], icon: "star".into(), excluded: vec![r"D:\Music\Old".into()], hidden: false, files: true, shelves: true });
        let back = from_json(&to_json(&all)).unwrap();
        assert_eq!(back, all);
        // an empty saved list stays empty (not the defaults)
        assert_eq!(from_json(&to_json(&[])).unwrap(), vec![]);
        let v = json!({"libraries": [{"id": "x", "name": "X", "exts": []}, {"id": "", "name": "Y", "exts": ["a"]}, {"id": "z", "name": "Z", "exts": ["A"]}, {"id": "z", "name": "Z2", "exts": ["b"]}]});
        let got = from_json(&v).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].exts, vec!["a"]);
        assert!(from_json(&json!({})).is_none());
        assert_eq!(missing_defaults(&all).iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), vec!["videos"]);
        // a built-in one removed by an older version comes back, turned off, in its place
        let back = with_defaults(all.clone());
        assert_eq!(back.iter().map(|l| (l.id.as_str(), l.hidden)).collect::<Vec<_>>(), vec![("videos", true), ("music", false), ("pictures", false), ("mp3", false)]);
        assert!(back[0].built_in() && !back[3].built_in());
        let mut h = defaults();
        h[1].hidden = true;
        assert!(from_json(&to_json(&h)).unwrap()[1].hidden);
    }

    #[test]
    fn junk_places_are_skipped() {
        for p in [
            r"C:\Windows\Web\Wallpaper",
            r"C:\Program Files\App\res",
            r"C:\Users\S\AppData\Local\Temp\x",
            r"D:\SteamLibrary\steamapps\common\Game",
            r"E:\code\app\node_modules\pkg\img",
            r"E:\code\app\.git\objects",
            r"C:\Users\S\.vscode\ext",
            r"D:\$RECYCLE.BIN\S-1-5",
            r"E:\proj\target\release\build",
        ] {
            assert!(skipped(p), "{p}");
        }
        for p in [r"C:\Users\S\Music\Album", r"D:\Movies", r"E:\Photos\2024\Trip", r"C:\Users\S\Videos\Windows tips", r"D:\"] {
            assert!(!skipped(p), "{p}");
        }
        let q = defaults()[1].query();
        assert!(q.starts_with("file: ext:mp3;flac;"), "{q}");
        assert!(q.contains("!\\appdata\\") && q.contains("!\\."), "{q}");
    }

    #[test]
    fn files_group_into_folders_newest_first() {
        let files = [
            (r"D:\Music\A", Some(10), 5),
            (r"D:\Music\A", Some(20), 9),
            (r"D:\Music\B", None, 3),
            (r"C:\Program Files\X", Some(1), 99),
            (r"d:\music\a", Some(1), 1),
        ];
        let g = group(files.iter().map(|(p, s, m)| (*p, *s, *m)));
        assert_eq!(g.len(), 2);
        assert_eq!(g[0], Folder { path: r"D:\Music\A".into(), files: 3, bytes: 31, newest: 9 });
        assert_eq!(g[1].files, 1);
        assert_eq!(g[1].bytes, 0);
    }

    /// A reply in Everything's QUERY2 layout (REQ_PATH | REQ_SIZE | REQ_MODIFIED), for the raw walker.
    fn fake_reply(rows: &[(&str, u64, u64, bool)], total: u32) -> Vec<u8> {
        use crate::evipc::*;
        let req = REQ_PATH | REQ_SIZE | REQ_MODIFIED;
        let mut head = vec![];
        for v in [total, rows.len() as u32, 0, req, SORT_PATH_ASC] {
            head.extend_from_slice(&v.to_le_bytes());
        }
        let data_at = 20 + rows.len() * 8;
        let mut data = vec![];
        let mut table = vec![];
        for (p, size, m, dir) in rows {
            table.extend_from_slice(&(if *dir { 1u32 } else { 0 }).to_le_bytes());
            table.extend_from_slice(&((data_at + data.len()) as u32).to_le_bytes());
            let w: Vec<u16> = p.encode_utf16().collect();
            data.extend_from_slice(&(w.len() as u32).to_le_bytes());
            for c in &w {
                data.extend_from_slice(&c.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0]);
            data.extend_from_slice(&size.to_le_bytes());
            data.extend_from_slice(&m.to_le_bytes());
        }
        [head, table, data].concat()
    }

    #[test]
    fn raw_reply_walks_without_a_result_list() {
        let b = fake_reply(&[(r"D:\Music\آلبوم", 5, 7, false), (r"D:\Music\آلبوم", u64::MAX, 8, false), (r"D:\Music", 0, 0, true)], 9);
        let mut seen = vec![];
        let (total, num) = crate::evipc::visit(&b, |e| seen.push((crate::evipc::utf16le(e.path), e.size, e.modified, e.is_dir))).unwrap();
        assert_eq!((total, num), (9, 3));
        assert_eq!(seen[0], (r"D:\Music\آلبوم".to_string(), Some(5), 7, false));
        assert_eq!(seen[1].1, None);
        assert!(seen[2].3);
        // a cut or foreign reply is refused, never read past its end
        assert!(crate::evipc::visit(&b[..b.len() - 5], |_| {}).is_none());
        assert!(crate::evipc::visit(b"error: Everything is not running\r\n", |_| {}).is_none());
    }

    #[test]
    fn folders_and_all_types() {
        assert_eq!(parse_exts("*.*").unwrap(), vec!["*"]);
        assert_eq!(parse_exts("mp3 *").unwrap(), vec!["*"]);
        assert_eq!(exts_text(&["*".to_string()]), "*.*");
        assert_eq!(exts_short(&["*".to_string()], 6), "All files");
        let all = defaults();
        // every type needs a folder
        assert!(validate_in(&all, None, "Work", "*.*", &[]).unwrap_err().contains("folder"));
        let (_, e, p) = validate_in(&all, None, "Work", "*.*", &[r"E:\Docs\".into(), r"e:\docs\2024".into(), r"D:\X".into(), r"d:\x".into(), "F:".into()]).unwrap();
        assert_eq!(e, vec!["*"]);
        assert_eq!(p, vec![r"E:\Docs".to_string(), r"D:\X".into(), r"F:\".into()]);
        assert!(validate_in(&all, None, "Work", "pdf", &["Docs".into()]).is_err());
        let l = Library { id: "w".into(), name: "Work".into(), kind: String::new(), exts: vec!["*".into()], paths: vec![r"E:\Docs".into()], icon: String::new(), excluded: vec![], hidden: false, files: false, shelves: false };
        assert!(l.matches("anything.xyz") && l.matches("README"));
        let q = l.query();
        assert!(q.starts_with(r#"file: <"E:\Docs\">"#), "{q}");
        // inside the chosen folders only; junk below them still skipped; a folder picked inside AppData is kept
        assert!(l.keeps(r"E:\Docs\2024"));
        assert!(!l.keeps(r"E:\Docsx"));
        assert!(!l.keeps(r"D:\Docs"));
        assert!(!l.keeps(r"E:\Docs\app\node_modules\x"));
        let a = Library { paths: vec![r"C:\Users\S\AppData\Roaming\Telegram Desktop".into(), r"C:\".into()], ..l.clone() };
        assert!(a.keeps(r"C:\Users\S\AppData\Roaming\Telegram Desktop\media"));
        assert!(!a.keeps(r"C:\Users\S\AppData\Local\x"));
        assert!(!a.keeps(r"C:\Windows\Web"));
        assert!(!a.keeps(r"C:\Program Files\x"));
        assert!(a.keeps(r"C:\Users\S\Documents"));
        let q = a.query();
        assert!(!q.contains(r"!\appdata\") && q.contains(r"!c:\windows\"), "{q}");
        // add and exclude folders
        let b = without_folders(l.clone(), &[r"E:\Docs\Old".into(), r"E:\Docs\Old\x".into()]).unwrap();
        assert_eq!(b.excluded, vec![r"E:\Docs\Old".to_string()]);
        assert!(!b.keeps(r"E:\Docs\Old\2020") && b.keeps(r"E:\Docs\New"));
        assert!(b.query().contains(r#"!"E:\Docs\Old\""#), "{}", b.query());
        assert!(without_folders(l.clone(), &[r"E:\Docs".into()]).unwrap_err().contains("only folder"));
        let c = with_folder(b.clone(), r"E:\Docs\Old").unwrap();
        assert!(c.excluded.is_empty());
        let c = with_folder(c, r"D:\More").unwrap();
        assert_eq!(c.paths.len(), 2);
        let d = without_folders(c, &[r"d:\more\".into()]).unwrap();
        assert_eq!(d.paths, vec![r"E:\Docs".to_string()]);
        let v = defaults()[0].clone();
        assert!(with_folder(v.clone(), r"D:\Films").unwrap().paths.is_empty());
        assert!(with_folder(v.clone(), r"C:\Users\S\AppData\x").is_err());
        // .ts: only big files are videos
        assert!(v.matches_file("clip.TS", Some(5 << 20)) && !v.matches_file("index.ts", Some(900)) && v.matches_file("a.mp4", Some(1)));
        assert!(v.query().contains("|<ext:ts size:>1mb>>"), "{}", v.query());
        // a saved "*" library without folders is dropped
        assert!(from_json(&json!({"libraries": [{"id": "x", "name": "X", "exts": ["*"]}]})).unwrap().is_empty());
    }

    #[test]
    fn view_is_saved_and_old_files_load_as_folders() {
        // a file from before the File view: no "view" / "layout" keys
        let old = json!({"libraries": [{"id": "books", "name": "Books", "exts": ["pdf"], "paths": [r"D:\eBook"]}]});
        let l = &from_json(&old).unwrap()[0];
        assert!(!l.files && !l.shelves);
        assert!(defaults().iter().all(|d| !d.files));
        let mut all = defaults();
        all[0].files = true;
        all[1].files = true;
        all[1].shelves = true;
        let v = to_json(&all);
        assert_eq!(v["libraries"][0]["view"], "files");
        assert_eq!(v["libraries"][0]["layout"], "plain");
        assert_eq!(v["libraries"][2]["view"], "folders");
        assert_eq!(from_json(&v).unwrap(), all);
        // a stray value reads as the default
        let odd = json!({"libraries": [{"id": "x", "name": "X", "exts": ["a"], "view": "tiles", "layout": 3}]});
        let x = &from_json(&odd).unwrap()[0];
        assert!(!x.files && !x.shelves);
    }

    #[test]
    fn shelf_is_the_first_folder_under_the_chosen_one() {
        let roots = vec![r"D:\eBook".to_string(), r"E:\Docs\".to_string()];
        assert_eq!(shelf_of(&roots, r"D:\eBook\Programming\Python"), r"D:\eBook\Programming");
        assert_eq!(shelf_of(&roots, r"d:\EBOOK\Programming"), r"d:\EBOOK\Programming");
        // a file right in the chosen folder: that folder is its shelf
        assert_eq!(shelf_of(&roots, r"D:\eBook"), r"D:\eBook");
        assert_eq!(shelf_of(&roots, r"D:\eBook\"), r"D:\eBook");
        assert_eq!(shelf_of(&roots, r"E:\Docs\کتاب ها\فصل ۱"), r"E:\Docs\کتاب ها");
        // the deepest chosen folder wins
        let nested = vec![r"D:\eBook".to_string(), r"D:\eBook\Novels".to_string()];
        assert_eq!(shelf_of(&nested, r"D:\eBook\Novels\Tolstoy\War"), r"D:\eBook\Novels\Tolstoy");
        // a drive as the chosen folder
        assert_eq!(shelf_of(&[r"F:\".to_string()], r"F:\Comics\2024"), r"F:\Comics");
        assert_eq!(shelf_of(&[r"F:".to_string()], r"F:\"), r"F:\");
        // no chosen folders: the file's own folder
        assert_eq!(shelf_of(&[], r"C:\Users\S\Music\Album\CD1"), r"C:\Users\S\Music\Album\CD1");
        assert_eq!(shelf_name(r"D:\eBook\Programming"), "Programming");
        assert_eq!(shelf_name(r"F:\"), "F:");
    }

    #[test]
    fn shelves_and_their_files_go_a_to_z() {
        let roots = vec![r"D:\eBook".to_string()];
        let files = [
            (r"D:\eBook\Programming\Python", "b.pdf"),
            (r"D:\eBook\history", "Rome.pdf"),
            (r"D:\eBook", "loose.pdf"),
            (r"D:\eBook\Programming", "a10.pdf"),
            (r"D:\eBook\Programming", "a9.pdf"),
            (r"D:\eBook\Art", "x.pdf"),
            (r"D:\eBook\history\old", "Athens.pdf"),
        ];
        let items: Vec<(String, String)> = files.iter().map(|(f, n)| (f.to_string(), n.to_string())).collect();
        let (out, shelves) = shelve(items, &roots, |x| x.0.clone(), |x| x.1.clone());
        let names: Vec<&str> = shelves.iter().map(|s| s.name.as_str()).collect();
        // A-Z by title, case aside ("history" between "eBook" and "Programming")
        assert_eq!(names, vec!["Art", "eBook", "history", "Programming"]);
        assert_eq!(shelves.iter().map(|s| (s.start, s.count)).collect::<Vec<_>>(), vec![(0, 1), (1, 1), (2, 2), (4, 3)]);
        assert_eq!(shelves[3].path, r"D:\eBook\Programming");
        // inside a shelf: by name, numbers in natural order, sub-folders mixed in
        let order: Vec<&str> = out.iter().map(|x| x.1.as_str()).collect();
        assert_eq!(order, vec!["x.pdf", "loose.pdf", "Athens.pdf", "Rome.pdf", "a9.pdf", "a10.pdf", "b.pdf"]);
        let (none, s) = shelve(Vec::<(String, String)>::new(), &roots, |x| x.0.clone(), |x| x.1.clone());
        assert!(none.is_empty() && s.is_empty());
    }

    /// Live: the real index on this PC (`cargo test libraries_live -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn libraries_live() {
        for lib in defaults() {
            let r = folders(&lib, Duration::from_secs(5)).unwrap();
            println!("{}: {} folders, {} files, cut {}, {:.0} ms", lib.name, r.folders.len(), r.files, r.cut, r.ms);
            for f in r.folders.iter().take(5) {
                println!("   {:>5}  {}", f.files, f.path);
            }
            assert!(r.folders.iter().all(|f| !skipped(&f.path)));
        }
    }
}
