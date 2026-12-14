//! Settings > Personalize: how the window looks. Kept in its own file, `look.json`, next to fm.json
//! (%LOCALAPPDATA%\WinTools, or WFM_DATA_DIR). Every value applies live.
use crate::cols::{self, ColId, ColView};
use fmcore::libraries::LibProfile;
use serde_json::{Value, json};
use std::collections::HashMap;

pub const BACKDROPS: [&str; 4] = ["Mica", "Mica Alt", "Acrylic", "Solid"];
pub const TRANSPARENCY: [&str; 4] = ["Off", "Low", "Medium", "High"];
/// How strongly the accent tints the whole window (the chroma of the panel tones).
pub const STRENGTHS: [&str; 3] = ["Subtle", "Medium", "Strong"];
pub const THEMES: [&str; 3] = ["Same as Windows", "Light", "Dark"];
pub const DENSITY: [&str; 2] = ["Comfortable", "Compact"];
pub const SIZES3: [&str; 3] = ["Small", "Medium", "Large"];
pub const CORNERS: [&str; 2] = ["Rounded", "Square"];
/// Settings > Layout > Toolbar: New / Sort / View at the right of the address bar, or Explorer's command bar under it
pub const TOOLBARS: [&str; 2] = ["Compact", "Command bar"];

/// The kinds of item Recent can show (settings switches, glyph, label), bit i = RECENT_KINDS[i].
pub const RECENT_KINDS: [(u32, &str); 6] =
    [(0xE8B7, "Folders"), (0xE8A5, "Documents"), (0xEB9F, "Pictures"), (0xE714, "Videos"), (0xE8D6, "Music"), (0xE7C3, "Other files")];
/// Everything but folders: Windows adds a folder each time a file in it is opened.
pub const RECENT_KINDS_DEFAULT: u8 = 0b11_1110;

/// The RECENT_KINDS bit of a recent item.
pub fn recent_kind(is_dir: bool, target: &str) -> u8 {
    if is_dir {
        return 0;
    }
    let ext = std::path::Path::new(target).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "rtf" | "txt" | "md" | "csv" | "epub" => 1,
        "jpg" | "jpeg" | "jfif" | "png" | "gif" | "bmp" | "webp" | "heic" | "heif" | "avif" | "tif" | "tiff" | "ico" | "svg" | "dng" | "raw" => 2,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "3gp" | "flv" | "ts" => 3,
        "mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "wma" | "opus" => 4,
        _ => 5,
    }
}
/// Accent presets (name, colour). The first entry of the picker is "Windows accent".
pub const ACCENTS: [(&str, u32); 9] = [
    ("Blue", 0x2563EB),
    ("Teal", 0x00897B),
    ("Green", 0x2E8B3A),
    ("Purple", 0x7B4FC9),
    ("Pink", 0xC2389A),
    ("Red", 0xC8323C),
    ("Orange", 0xD9661A),
    ("Gold", 0xB8860B),
    ("Graphite", 0x5D6B7E),
];
/// sidebar width presets (the edge can also be dragged)
pub const SIDEBAR_WIDTHS: [(&str, f32); 5] = [("Icons only", 0.0), ("Narrow", 200.0), ("Default", 232.0), ("Wide", 280.0), ("Wider", 330.0)];
pub const SIDE_MIN: f32 = 180.0;
/// Panel opacity per Transparency step (Off, Low, Medium, High).
/// High enough that the window always reads as the accent's hue, whatever the wallpaper behind Mica is.
pub const PANEL_ALPHA: [f32; 4] = [1.0, 0.85, 0.75, 0.65];
pub const SIDE_MAX: f32 = 380.0;
/// column width limits; the Name column keeps at least NAME_MIN
pub const COL_MIN: f32 = 48.0;
pub const COL_MAX: f32 = 900.0;
/// Grid view tile size (Quick settings slider): 1.0 = the standard 128 x 96 picture.
pub const GRID_MIN: f32 = 0.5;
pub const GRID_MAX: f32 = 3.0;
/// Details view size (rows, icons, text), its own setting
pub const LIST_MIN: f32 = 0.8;
pub const LIST_MAX: f32 = 1.8;
/// Spacing between items (Grid and Details apart), 1.0 = standard
pub const GAP_MIN: f32 = 0.0;
pub const GAP_MAX: f32 = 3.0;
pub const NAME_MIN: f32 = 120.0;
pub const NAME_MAX: f32 = 3000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// 0 Mica, 1 Mica Alt, 2 Acrylic, 3 Solid
    pub backdrop: u8,
    /// how much of the backdrop shows through every panel: 0 Off, 1 Low, 2 Medium, 3 High (Mica / Acrylic only)
    pub transparency: u8,
    /// colour strength of the accent-tinted palette: 0 Subtle, 1 Medium (default), 2 Strong
    pub strength: u8,
    /// 0 system, 1 light, 2 dark
    pub theme: u8,
    /// None = the Windows accent
    pub accent: Option<u32>,
    /// Accent = "Follow desktop": the wallpaper's colour behind the window (refreshed when the wallpaper changes)
    pub desktop: bool,
    pub density: u8,
    pub font: u8,
    pub icons: u8,
    /// sidebar width; 0 = icons only (the rail)
    pub side_w: f32,
    /// the user collapsed the sidebar to icons with its menu button (stays so at any width)
    pub side_collapsed: bool,
    pub square: bool,
    pub show_pinned: bool,
    pub show_drives: bool,
    pub show_recent: bool,
    /// how many recent items the sidebar and This PC show (4..=16)
    pub recent_n: u8,
    /// which kinds Recent shows, one bit each in RECENT_KINDS order (folders off by default; Sajjad, 2026-12-05)
    pub recent_kinds: u8,
    /// the Libraries group of the sidebar
    pub show_libs: bool,
    /// the Frequent group of the sidebar (off by default; Sajjad, 2026-12-08)
    pub show_frequent: bool,
    /// the sidebar is a card with a small margin from the window's edges (Personalize > Layout)
    pub side_float: bool,
    /// sidebar groups folded to their header ("drives", "libraries", "pinned", "recent")
    pub side_folded: Vec<String>,
    /// the groups of the This PC page
    pub pc_drives: bool,
    pub pc_libs: bool,
    pub pc_pinned: bool,
    pub pc_recent: bool,
    pub pc_frequent: bool,
    /// the tab shown on This PC: 0 Recent, 1 Frequent, 2 Pinned, 3 Libraries (Sajjad, 2026-12-08: side by side in one
    /// segmented button, like Explorer; Libraries joined them the same day)
    pub pc_tab: u8,
    pub col_date: bool,
    pub col_size: bool,
    pub col_type: bool,
    /// column widths per kind of view (`cols::VIEWS`; drag the header dividers, double-click fits)
    pub col_views: HashMap<String, ColView>,
    /// custom column order for general folders (empty = legacy col_date/col_type/col_size)
    pub columns: Vec<String>,
    /// per-library-profile column overrides ("music", "videos", "pictures", "documents", "general")
    pub lib_columns: HashMap<String, Vec<String>>,
    /// "thispc", "last" or a folder path
    pub start: String,
    /// the folder open when the window last closed
    pub last: String,
    /// the window's normal place (GetWindowPlacement: left, top, right, bottom) and 1 when it was maximised
    pub win: Option<[i32; 5]>,
    /// the tabs open when the window last closed (folders, "::thispc", "::bin") and the current one
    pub tabs: Vec<String>,
    pub tab_cur: usize,
    /// 0 compact (buttons at the right of the address bar), 1 command bar (a row under it, as in Explorer)
    pub toolbar: u8,
    /// the Details pane is shown (Alt+Shift+P)
    pub details: bool,
    /// Grid view tile size, GRID_MIN..=GRID_MAX (1.0 = standard)
    pub grid: f32,
    /// Details view size, LIST_MIN..=LIST_MAX (1.0 = standard), separate from the Grid size
    pub list: f32,
    /// Grid spacing and Details row spacing, GAP_MIN..=GAP_MAX (1.0 = standard)
    pub grid_gap: f32,
    pub list_gap: f32,
}

impl Default for Look {
    fn default() -> Self {
        Look {
            backdrop: 0,
            transparency: 1,
            strength: 1,
            theme: 0,
            accent: None,
            desktop: false,
            density: 0,
            font: 1,
            icons: 1,
            side_w: 232.0,
            side_collapsed: false,
            square: false,
            show_pinned: true,
            show_drives: true,
            show_recent: true,
            recent_n: 8,
            recent_kinds: RECENT_KINDS_DEFAULT,
            show_libs: true,
            show_frequent: false,
            side_float: true,
            side_folded: vec![],
            pc_drives: true,
            pc_libs: true,
            pc_pinned: true,
            pc_recent: true,
            pc_frequent: true,
            pc_tab: 0,
            col_date: true,
            col_size: true,
            col_type: false,
            col_views: HashMap::new(),
            columns: vec![],
            lib_columns: HashMap::new(),
            start: "thispc".into(),
            last: String::new(),
            win: None,
            tabs: vec![],
            tab_cur: 0,
            toolbar: 0,
            details: false,
            grid: 1.0,
            list: 1.0,
            grid_gap: 1.0,
            list_gap: 1.0,
        }
    }
}

fn path() -> std::path::PathBuf {
    fmcore::util::data_dir().join("look.json")
}

/// The column widths per view. Files up to 2.6.0 had one width per column for every view ("col_widths", before that
/// "width_date" ...): each view starts with those, but Name fills the list again.
fn load_views(v: &Value) -> HashMap<String, ColView> {
    if let Some(m) = v["col_views"].as_object() {
        return m.iter().filter(|(k, _)| cols::VIEWS.contains(&k.as_str())).map(|(k, x)| (k.clone(), ColView::from_json(k, x))).collect();
    }
    let mut old = serde_json::Map::new();
    for (key, k, def) in [("width_date", "date", 150.0), ("width_size", "size", 92.0), ("width_type", "type", 130.0)] {
        if let Some(w) = v[key].as_f64().filter(|w| *w != def) {
            old.insert(k.into(), w.into());
        }
    }
    for (k, w) in v["col_widths"].as_object().into_iter().flatten().filter(|(k, _)| *k != "name") {
        old.insert(k.clone(), w.clone());
    }
    if old.is_empty() {
        return HashMap::new();
    }
    let old = Value::Object(old);
    cols::VIEWS.iter().map(|k| (k.to_string(), ColView::from_json(k, &old))).collect()
}

impl Look {
    /// Read look.json; the theme falls back to the older fm.json "ui.theme".
    pub fn load() -> Look {
        Look::from_json(&std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null))
    }

    pub fn from_json(v: &Value) -> Look {
        let d = Look::default();
        let u8_ = |k: &str, def: u8, max: u8| v[k].as_u64().map(|x| (x as u8).min(max)).unwrap_or(def);
        let b = |k: &str, def: bool| v[k].as_bool().unwrap_or(def);
        let theme = if v["theme"].is_u64() { u8_("theme", 0, 2) } else { fmcore::pins::config()["ui"]["theme"].as_u64().map(|x| (x as u8).min(2)).unwrap_or(0) };
        Look {
            backdrop: u8_("backdrop", d.backdrop, 3),
            transparency: u8_("transparency", d.transparency, 3),
            // (older files had "window_colour" / "hue": the palette now always comes from the accent)
            strength: u8_("colour_strength", d.strength, 2),
            theme,
            // the old Blue (0x0067C0, an azure that read as sky blue) becomes today's Blue
            accent: v["accent"].as_str().and_then(|s| u32::from_str_radix(s.trim_start_matches('#'), 16).ok()).filter(|c| *c <= 0xFFFFFF).map(|c| if c == 0x0067C0 { ACCENTS[0].1 } else { c }),
            desktop: v["accent"].as_str() == Some("desktop"),
            density: u8_("density", d.density, 1),
            font: u8_("font", d.font, 2),
            icons: u8_("icons", d.icons, 2),
            side_w: v["side_width"].as_f64().filter(|x| *x >= 1.0).map(|x| (x as f32).clamp(SIDE_MIN, SIDE_MAX)).unwrap_or(d.side_w),
            // (older files stored icons-only as "side_width": 0)
            side_collapsed: b("sidebar_collapsed", false) || v["side_width"].as_f64().map(|x| x < 1.0).unwrap_or(false),
            square: v["corners"].as_str() == Some("square"),
            show_pinned: b("show_pinned", true),
            show_drives: b("show_drives", true),
            show_recent: b("show_recent", true),
            recent_n: v["recent_count"].as_u64().map(|n| n.clamp(4, 16) as u8).unwrap_or(8),
            recent_kinds: v["recent_kinds"].as_u64().map(|n| (n & 0x3F) as u8).unwrap_or(RECENT_KINDS_DEFAULT),
            show_libs: b("show_libraries", true),
            show_frequent: b("show_frequent", false),
            side_float: b("floating_sidebar", true),
            side_folded: v["sidebar_folded"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).take(8).collect()).unwrap_or_default(),
            pc_drives: b("pc_drives", true),
            pc_libs: b("pc_libraries", true),
            // (before these switches, This PC's pinned folders followed the sidebar's Pinned switch)
            pc_pinned: v["pc_pinned"].as_bool().unwrap_or_else(|| b("show_pinned", true)),
            // the tabs came in 2.5.0: Recent shows again once (it was its own long section before, off by default)
            pc_recent: if v["pc_tab"].is_null() { true } else { b("pc_recent", true) },
            pc_frequent: b("pc_frequent", true),
            pc_tab: v["pc_tab"].as_u64().map(|n| (n % 4) as u8).unwrap_or(0),
            col_date: b("column_date", true),
            col_size: b("column_size", true),
            col_type: b("column_type", false),
            col_views: load_views(v),
            columns: v["columns"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            lib_columns: v["lib_columns"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, val)| {
                            let arr = val.as_array()?;
                            let list: Vec<String> = arr.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                            (!list.is_empty()).then_some((k.clone(), list))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            start: v["start"].as_str().filter(|s| !s.is_empty()).unwrap_or("thispc").to_string(),
            last: v["last"].as_str().unwrap_or("").to_string(),
            win: v["window"].as_array().filter(|a| a.len() == 5).map(|a| {
                let n = |i: usize| a[i].as_i64().unwrap_or(0) as i32;
                [n(0), n(1), n(2), n(3), n(4)]
            }),
            tabs: v["tabs"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).take(30).collect()).unwrap_or_default(),
            tab_cur: v["tab"].as_u64().unwrap_or(0) as usize,
            toolbar: (v["toolbar"].as_str() == Some("command")) as u8,
            details: b("details_pane", false),
            grid: v["grid_size"].as_f64().map(|x| (x as f32).clamp(GRID_MIN, GRID_MAX)).unwrap_or(d.grid),
            list: v["list_size"].as_f64().map(|x| (x as f32).clamp(LIST_MIN, LIST_MAX)).unwrap_or(d.list),
            grid_gap: v["grid_gap"].as_f64().map(|x| (x as f32).clamp(GAP_MIN, GAP_MAX)).unwrap_or(d.grid_gap),
            list_gap: v["list_gap"].as_f64().map(|x| (x as f32).clamp(GAP_MIN, GAP_MAX)).unwrap_or(d.list_gap),
        }
    }

    pub fn to_json(&self) -> Value {
        // (a second object: one json! this big hits serde_json's macro recursion limit)
        let mut v = self.to_json_main();
        let views: serde_json::Map<String, Value> = self.col_views.iter().map(|(k, w)| (k.clone(), w.to_json())).collect();
        if let (Some(o), Value::Object(more)) = (
            v.as_object_mut(),
            json!({
                "pc_frequent": self.pc_frequent,
                "pc_tab": self.pc_tab,
                "show_frequent": self.show_frequent,
                "col_views": views,
                "columns": self.columns,
                "lib_columns": self.lib_columns,
            }),
        ) {
            o.extend(more);
        }
        v
    }

    /// The column widths of a kind of view (`cols::VIEWS`).
    pub fn col_view(&self, view: &str) -> ColView {
        self.col_views.get(view).cloned().unwrap_or_else(|| ColView::new(view))
    }

    /// Show or hide one of a folder's plain columns (Settings > Columns), also once folders have their own list.
    pub fn show_col(&mut self, col: ColId, on: bool) {
        match col {
            ColId::DateModified => self.col_date = on,
            ColId::Type => self.col_type = on,
            ColId::Size => self.col_size = on,
            _ => {}
        }
        if !self.columns.is_empty() {
            self.columns.retain(|k| k != col.key());
            if on {
                self.columns.push(col.key().to_string());
            }
        }
    }

    /// Active Details columns for either a general folder (`profile == None`) or a library file view.
    pub fn active_cols(&self, profile: Option<LibProfile>) -> Vec<ColId> {
        if let Some(p) = profile {
            if let Some(saved) = self.lib_columns.get(p.key())
                && !saved.is_empty()
            {
                return cols::parse_cols(saved);
            }
            return cols::profile_defaults(Some(p));
        }
        if !self.columns.is_empty() {
            return cols::parse_cols(&self.columns);
        }
        let mut out = vec![ColId::Name];
        if self.col_date {
            out.push(ColId::DateModified);
        }
        if self.col_type {
            out.push(ColId::Type);
        }
        if self.col_size {
            out.push(ColId::Size);
        }
        out
    }

    pub fn set_active_cols(&mut self, profile: Option<LibProfile>, list: Vec<ColId>) {
        let keys: Vec<String> = list.iter().filter(|c| **c != ColId::Name).map(|c| c.key().to_string()).collect();
        if let Some(p) = profile {
            self.lib_columns.insert(p.key().to_string(), keys);
        } else {
            self.col_date = list.contains(&ColId::DateModified);
            self.col_type = list.contains(&ColId::Type);
            self.col_size = list.contains(&ColId::Size);
            self.columns = keys;
        }
    }

    pub fn reset_active_cols(&mut self, profile: Option<LibProfile>) {
        if let Some(p) = profile {
            self.lib_columns.remove(p.key());
        } else {
            self.columns.clear();
            self.col_date = true;
            self.col_type = false;
            self.col_size = true;
        }
    }

    fn to_json_main(&self) -> Value {
        json!({
            "backdrop": self.backdrop, "transparency": self.transparency, "theme": self.theme,
            "colour_strength": self.strength,
            "accent": if self.desktop { Some("desktop".to_string()) } else { self.accent.map(|c| format!("#{c:06X}")) },
            "density": self.density, "font": self.font, "icons": self.icons, "side_width": self.side_w.round(), "sidebar_collapsed": self.side_collapsed,
            "corners": if self.square { "square" } else { "rounded" },
            "show_pinned": self.show_pinned, "show_drives": self.show_drives, "show_recent": self.show_recent, "recent_count": self.recent_n, "recent_kinds": self.recent_kinds, "show_libraries": self.show_libs,
            "floating_sidebar": self.side_float, "sidebar_folded": self.side_folded,
            "pc_drives": self.pc_drives, "pc_libraries": self.pc_libs, "pc_pinned": self.pc_pinned, "pc_recent": self.pc_recent,
            "column_date": self.col_date, "column_size": self.col_size, "column_type": self.col_type,
            "start": self.start, "last": self.last,
            "window": self.win, "tabs": self.tabs, "tab": self.tab_cur,
            "toolbar": if self.toolbar == 1 { "command" } else { "compact" }, "details_pane": self.details,
            "grid_size": (self.grid as f64 * 100.0).round() / 100.0,
            "list_size": (self.list as f64 * 100.0).round() / 100.0,
            "grid_gap": (self.grid_gap as f64 * 100.0).round() / 100.0,
            "list_gap": (self.list_gap as f64 * 100.0).round() / 100.0,
        })
    }

    pub fn save(&self) {
        let p = path();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_string_pretty(&self.to_json()).unwrap()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    /// List row height for the density, the Details size and its spacing (0 = tight, 3 = very loose).
    pub fn row_h(&self) -> f32 {
        ((if self.density == 1 { 26.0 } else { 32.0 }) * self.list * (0.8 + 0.2 * self.list_gap)).round()
    }
    /// Text grows half as fast as rows and icons.
    fn list_text(&self) -> f32 {
        1.0 + (self.list - 1.0) * 0.5
    }
    /// Sidebar and page text size for the font setting.
    pub fn ui_text(&self) -> f32 {
        [12.0, 13.0, 14.5][self.font as usize % 3]
    }
    /// List text size for the font setting and the Details size.
    pub fn text(&self) -> f32 {
        self.ui_text() * self.list_text()
    }
    pub fn small_text(&self) -> f32 {
        [11.5, 12.0, 13.0][self.font as usize % 3] * self.list_text()
    }
    /// Details-view icon size.
    pub fn icon(&self) -> f32 {
        ([16.0, 20.0, 24.0][self.icons as usize % 3] * self.list).round()
    }
    /// DWMWA_SYSTEMBACKDROP_TYPE value: 2 Mica, 4 Mica Alt (tabbed), 3 Acrylic (transient), 1 none.
    pub fn dwm_backdrop(&self) -> i32 {
        [2, 4, 3, 1][self.backdrop as usize % 4]
    }
    /// The backdrop shows through the panels.
    pub fn see_through(&self) -> bool {
        self.backdrop != 3 && self.transparency > 0
    }
    /// Opacity of EVERY panel (title and tab strip, toolbar, sidebar, content, cards) over the Mica / Acrylic
    /// backdrop: Off 1.0, Low 0.85, Medium 0.75, High 0.65 (the accent's hue always wins over the wallpaper). Text is
    /// always drawn fully opaque. Solid: 1.0.
    pub fn layer_alpha(&self) -> f32 {
        if self.backdrop == 3 { 1.0 } else { PANEL_ALPHA[self.transparency as usize % 4] }
    }

    /// Set one value by name (for `wfm gui look KEY VALUE` and tests). Returns false for an unknown key or value.
    /// This PC's tabs that are on: (tab, label, glyph), in their order.
    pub fn pc_tabs(&self) -> Vec<(u8, &'static str, u32)> {
        [(3u8, "Libraries", 0xE8F1, self.pc_libs), (0, "Recent", 0xE81C, self.pc_recent), (1, "Frequent", 0xE734, self.pc_frequent), (2, "Pinned", 0xE718, self.pc_pinned)]
            .into_iter()
            .filter(|t| t.3)
            .map(|t| (t.0, t.1, t.2))
            .collect()
    }
    /// The tab This PC shows now: the chosen one, or the first that is on (None: all are off).
    pub fn pc_quick_tab(&self) -> Option<u8> {
        let tabs = self.pc_tabs();
        tabs.iter().find(|t| t.0 == self.pc_tab).or(tabs.first()).map(|t| t.0)
    }

    pub fn set(&mut self, key: &str, val: &str) -> bool {
        let pick = |list: &[&str], v: &str| list.iter().position(|x| x.eq_ignore_ascii_case(v) || x.replace(' ', "-").eq_ignore_ascii_case(v)).or_else(|| v.parse::<usize>().ok().filter(|i| *i < list.len()));
        let on = |v: &str| matches!(v, "on" | "true" | "1" | "show" | "yes");
        match key {
            "backdrop" => self.backdrop = pick(&BACKDROPS, val).map(|x| x as u8).unwrap_or(self.backdrop),
            "transparency" => self.transparency = pick(&TRANSPARENCY, val).map(|x| x as u8).unwrap_or(self.transparency),
            "colour_strength" | "strength" => self.strength = pick(&STRENGTHS, val).map(|x| x as u8).unwrap_or(self.strength),
            "theme" => self.theme = match val { "system" => 0, "light" => 1, "dark" => 2, _ => return false },
            "accent" if val == "desktop" => {
                self.desktop = true;
                self.accent = None;
            }
            "accent" => {
                self.desktop = false;
                self.accent = if val == "system" || val == "windows" {
                    None
                } else if let Some((_, c)) = ACCENTS.iter().find(|(n, _)| n.eq_ignore_ascii_case(val)) {
                    Some(*c)
                } else {
                    match u32::from_str_radix(val.trim_start_matches('#'), 16) {
                        Ok(c) if val.trim_start_matches('#').len() == 6 => Some(c),
                        _ => return false,
                    }
                }
            }
            "density" => self.density = pick(&DENSITY, val).map(|x| x as u8).unwrap_or(self.density),
            "font" => self.font = pick(&SIZES3, val).map(|x| x as u8).unwrap_or(self.font),
            "icons" => self.icons = pick(&SIZES3, val).map(|x| x as u8).unwrap_or(self.icons),
            "sidebar" | "side_width" => match val.parse::<f32>() {
                Ok(w) if w < 1.0 => self.side_collapsed = true,
                Ok(w) => {
                    self.side_w = w.clamp(SIDE_MIN, SIDE_MAX);
                    self.side_collapsed = false;
                }
                Err(_) if val == "collapsed" => self.side_collapsed = true,
                Err(_) if val == "expanded" => self.side_collapsed = false,
                Err(_) => return false,
            },
            "corners" => self.square = val == "square",
            "pinned" => self.show_pinned = on(val),
            "drives" => self.show_drives = on(val),
            "recent" => self.show_recent = on(val),
            "recent_count" => match val.parse::<u8>() {
                Ok(n) if (4..=16).contains(&n) => self.recent_n = n,
                _ => return false,
            },
            "libraries" => self.show_libs = on(val),
            "frequent" => self.show_frequent = on(val),
            "float" | "floating_sidebar" => self.side_float = on(val),
            "pc_drives" => self.pc_drives = on(val),
            "pc_libraries" => self.pc_libs = on(val),
            "pc_pinned" => self.pc_pinned = on(val),
            "pc_recent" => self.pc_recent = on(val),
            "pc_frequent" => self.pc_frequent = on(val),
            "pc_tab" => match ["recent", "frequent", "pinned", "libraries"].iter().position(|x| *x == val) {
                Some(k) => self.pc_tab = k as u8,
                None => return false,
            },
            // "fold drives" / "unfold drives"
            "fold" | "unfold" => {
                if !["drives", "libraries", "pinned", "recent", "frequent"].contains(&val) {
                    return false;
                }
                self.side_folded.retain(|g| g != val);
                if key == "fold" {
                    self.side_folded.push(val.to_string());
                }
            }
            "date" => self.show_col(ColId::DateModified, on(val)),
            "size" => self.show_col(ColId::Size, on(val)),
            "type" => self.show_col(ColId::Type, on(val)),
            "start" => self.start = val.to_string(),
            "toolbar" => self.toolbar = match val { "compact" | "0" => 0, "command" | "command-bar" | "1" => 1, _ => return false },
            "details" | "details_pane" => self.details = on(val),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_widths_are_kept_per_view() {
        let cs = [ColId::Name, ColId::DateModified, ColId::Size];
        let mut l = Look::default();
        for (view, w) in [("folder", 140.0), ("pictures", 60.5)] {
            let mut c = l.col_view(view);
            c.set_w(&cs, 1000.0, ColId::Size, w);
            l.col_views.insert(view.into(), c);
        }
        let back = Look::from_json(&serde_json::from_str(&l.to_json().to_string()).unwrap());
        assert_eq!(back.col_views, l.col_views);
        assert_eq!(back.col_view("folder").w[&ColId::Size], 140.0);
        assert_eq!(back.col_view("pictures").w[&ColId::Size], 60.5);
        // the others never heard of it
        assert_eq!(back.col_view("music"), ColView::new("music"));
    }

    #[test]
    fn older_settings_files_still_load() {
        // 2.6.0: one width per column for every view
        let v = json!({"theme": 2, "width_date": 150, "width_size": 92, "col_widths": {"name": 500, "size": 200, "artist": 120, "nonsense": 3}, "columns": ["size", "date"]});
        let l = Look::from_json(&v);
        for view in cols::VIEWS {
            let c = l.col_view(view);
            assert_eq!((c.w[&ColId::Size], c.w[&ColId::Artist], c.name), (200.0, 120.0, None));
            assert!(!c.w.contains_key(&ColId::DateModified));
        }
        assert_eq!(l.active_cols(None), [ColId::Name, ColId::Size, ColId::DateModified]);
        // before that: three widths, the old defaults are not a choice
        let l = Look::from_json(&json!({"theme": 0, "width_date": 150, "width_size": 110, "width_type": 130}));
        assert_eq!(l.col_view("music").w, HashMap::from([(ColId::Size, 110.0)]));
        assert!(Look::from_json(&json!({"theme": 0, "width_date": 150, "width_size": 92})).col_views.is_empty());
        // broken values do no harm
        let l = Look::from_json(&json!({"theme": 0, "col_views": {"folder": {"size": -5, "name": [1]}, "zzz": {"size": 70}, "bin": 3}}));
        assert_eq!((l.col_view("folder").w[&ColId::Size], l.col_view("folder").name), (COL_MIN, None));
        assert!(!l.col_views.contains_key("zzz"));
    }

    #[test]
    fn settings_switches_work_with_an_own_column_list() {
        let mut l = Look::default();
        l.set_active_cols(None, vec![ColId::Name, ColId::Size, ColId::DateModified]);
        assert!(l.set("type", "on") && l.set("size", "off"));
        assert_eq!(l.active_cols(None), [ColId::Name, ColId::DateModified, ColId::Type]);
    }

    #[test]
    fn toolbar_and_details_pane_are_kept() {
        let mut l = Look::default();
        assert_eq!((l.toolbar, l.details), (0, false));
        assert!(l.set("toolbar", "command") && l.set("details", "on"));
        assert!(!l.set("toolbar", "ribbon"));
        let v = l.to_json();
        assert_eq!(v["toolbar"], "command");
        assert_eq!(v["details_pane"], true);
        assert!(l.set("toolbar", "compact"));
        assert_eq!(l.to_json()["toolbar"], "compact");
    }

    #[test]
    fn sidebar_and_this_pc_switches_are_kept() {
        let mut l = Look::default();
        assert!(l.side_float && l.pc_drives && l.pc_libs && l.pc_pinned && l.pc_recent && l.pc_frequent);
        // This PC's tabs: the chosen one, or the first that is on
        assert_eq!(l.pc_tabs().iter().map(|t| t.1).collect::<Vec<_>>(), ["Libraries", "Recent", "Frequent", "Pinned"]);
        assert_eq!(l.pc_quick_tab(), Some(0));
        assert!(l.set("pc_tab", "pinned") && !l.set("pc_tab", "nope"));
        assert_eq!(l.pc_quick_tab(), Some(2));
        assert!(l.set("pc_pinned", "off"));
        assert_eq!(l.pc_quick_tab(), Some(3));
        assert!(l.set("pc_libraries", "off") && l.set("pc_recent", "off") && l.set("pc_frequent", "off"));
        assert_eq!(l.pc_quick_tab(), None);
        assert_eq!(l.to_json()["pc_tab"], 2);
        assert!(l.set("pc_pinned", "on"));
        assert!(l.set("fold", "libraries") && l.set("fold", "recent") && l.set("fold", "libraries"));
        assert_eq!(l.side_folded, vec!["recent".to_string(), "libraries".to_string()]);
        assert!(l.set("unfold", "recent") && !l.set("fold", "nothing"));
        assert!(l.set("float", "off") && l.set("pc_recent", "on") && l.set("pc_drives", "off"));
        let v = l.to_json();
        assert_eq!((v["floating_sidebar"].as_bool(), v["pc_recent"].as_bool(), v["pc_drives"].as_bool()), (Some(false), Some(true), Some(false)));
        assert_eq!(v["sidebar_folded"], serde_json::json!(["libraries"]));
    }
}
