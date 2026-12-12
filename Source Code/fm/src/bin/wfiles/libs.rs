//! Libraries in the window: the sidebar group, the This PC tiles, the editor (new / edit), the Settings list, the
//! sidebar menu and the pipe commands. The model and the Everything query are `fmcore::libraries`.
use crate::app::*;
use crate::fmt::Field;
use crate::gfx::{Align, C, Font, Rect};
use crate::model::*;
use crate::paint::Btn;
use crate::theme::{R_CTRL, R_MENU, Theme};
use fmcore::libraries::{self as libs, Library};
use serde_json::json;
use std::path::PathBuf;
use std::time::Instant;

/// Folder rows the editor shows at once (the list scrolls past them).
pub const LIB_ROWS: usize = 6;

/// Is the library in the editor the user's own (it may be removed)? A new one counts as own.
fn e_id_own(e: Option<&LibEdit>) -> bool {
    e.and_then(|e| e.id.as_deref()).and_then(libs::get).is_none_or(|l| !l.built_in())
}

/// Rows of the editor's folder list: the chosen folders (or the one "All drives" row) and the excluded ones.
pub fn lib_rows(e: &LibEdit) -> usize {
    e.paths.len().max(1) + e.excluded.len()
}

pub struct LibEdit {
    /// None: a new library
    pub id: Option<String>,
    pub name: Field,
    pub exts: Field,
    /// the folders it looks in (none = every drive)
    pub paths: Vec<String>,
    /// the picked icon (one of libs::ICONS)
    pub icon: String,
    /// folders left out (shown under the chosen ones; x brings one back)
    pub excluded: Vec<String>,
    /// the first folder row shown (the list scrolls past 6 rows), and where the list was drawn (for the wheel)
    pub first: usize,
    pub list_r: Rect,
    /// 0 name, 1 file types
    pub focus: u8,
    /// its view: 0 Folders, 1 Files (one run), 2 Files on shelves
    pub view: u8,
    pub err: Option<String>,
    pub at: Instant,
}

/// A library's glyph colour, a little lighter on a dark window (as the sidebar's coloured places).
pub fn lib_color(kind: &str, t: &Theme) -> C {
    let c = C::hex(lib_glyph(kind).1);
    if t.dark { c.mix(C::hex(0xFFFFFF), 0.25) } else { c }
}

/// The This PC tile of a library.
pub fn lib_tile(l: &Library) -> Item {
    Item {
        name: l.name.clone(),
        path: PathBuf::from(format!("{LIB_TILE}{}", l.id)),
        is_dir: true,
        size: None,
        modified: 0,
        attrs: 0,
        kind: crate::ficons::Kind::Folder,
        folder: libs::exts_short(&l.exts, 6),
        hl: vec![],
        recycled: None,
        empty: false,
        count: 0,
    }
}

impl App {
    // ------------------------------------------------------------------ editor
    /// Open the editor for a new library (None) or for library `id`.
    pub fn lib_edit_open(&mut self, id: Option<String>) {
        let lib = id.as_deref().and_then(libs::get);
        let (name, exts, paths) = lib.as_ref().map(|l| (l.name.clone(), libs::exts_text(&l.exts), l.paths.clone())).unwrap_or_default();
        let excluded = lib.as_ref().map(|l| l.excluded.clone()).unwrap_or_default();
        let icon = lib.as_ref().map(|l| l.look().to_string()).filter(|i| libs::ICONS.contains(&i.as_str())).unwrap_or_else(|| "library".into());
        let view = lib.as_ref().map(|l| if !l.files { 0 } else if l.shelves { 2 } else { 1 }).unwrap_or(0);
        let mut nf = Field::new(&name);
        nf.select_all();
        self.close_popups();
        self.search_focus = false;
        self.path_edit = None;
        self.lib_edit = Some(LibEdit { id: lib.map(|l| l.id), name: nf, exts: Field::new(&exts), paths, icon, excluded, first: 0, list_r: Rect::new(0.0, 0.0, 0.0, 0.0), focus: 0, view, err: None, at: Instant::now() });
        self.invalidate();
    }

    pub fn lib_save(&mut self) {
        let Some(mut e) = self.lib_edit.take() else { return };
        let mut all = libs::all();
        match libs::validate_in(&all, e.id.as_deref(), &e.name.text, &e.exts.text, &e.paths) {
            Err(m) => {
                e.err = Some(m);
                self.lib_edit = Some(e);
            }
            Ok((name, exts, paths)) => {
                match e.id.clone().and_then(|id| all.iter_mut().find(|l| l.id == id)) {
                    Some(l) => {
                        l.name = name.clone();
                        l.exts = exts;
                        l.paths = paths;
                        l.excluded = e.excluded.clone();
                        l.files = e.view > 0;
                        if e.view > 0 {
                            l.shelves = e.view == 2;
                        }
                        // the kind's own icon is kept as "" (it follows the kind)
                        l.icon = if e.icon == l.kind || (l.kind.is_empty() && e.icon == "library") { String::new() } else { e.icon.clone() };
                    }
                    None => {
                        let id = libs::new_id(&name, &all);
                        let icon = if e.icon == "library" { String::new() } else { e.icon.clone() };
                        all.push(Library { id, name: name.clone(), kind: String::new(), exts, paths, icon, excluded: e.excluded.clone(), hidden: false, files: e.view > 0, shelves: e.view == 2 });
                    }
                }
                match libs::save_all(&all) {
                    Ok(()) => {
                        let new = e.id.is_none();
                        self.libs_changed();
                        self.toast(if new { "Library added: " } else { "Library saved: " }, &name, false);
                    }
                    Err(m) => {
                        e.err = Some(m);
                        self.lib_edit = Some(e);
                    }
                }
            }
        }
        self.invalidate();
    }

    /// Turn a library off or on (off: not in the sidebar or on This PC; its tabs stay open).
    pub fn lib_set_hidden(&mut self, id: &str, hidden: bool) {
        let mut all = libs::all();
        let Some(l) = all.iter_mut().find(|l| l.id == id) else { return };
        l.hidden = hidden;
        let name = l.name.clone();
        match libs::save_all(&all) {
            Ok(()) => {
                self.libs_changed();
                self.toast(if hidden { "Library turned off: " } else { "Library turned on: " }, &name, false);
            }
            Err(e) => self.toast_err(&e),
        }
    }

    /// Ask before a library goes (its files stay where they are). The built-in ones are only turned off.
    pub fn lib_remove_ask(&mut self, id: String) {
        if libs::get(&id).is_some_and(|l| l.built_in()) {
            return self.lib_set_hidden(&id, true);
        }
        let name = lib_name(&id);
        self.lib_remove = Some(id);
        self.confirm = Some((format!("Remove the library {name}? Its files stay where they are."), Act::LibRemove));
        self.invalidate();
    }

    pub fn lib_remove_now(&mut self) {
        let Some(id) = self.lib_remove.take() else { return };
        let name = lib_name(&id);
        let mut all = libs::all();
        all.retain(|l| l.id != id);
        match libs::save_all(&all) {
            Ok(()) => {
                if self.lib_edit.as_ref().is_some_and(|e| e.id.as_deref() == Some(id.as_str())) {
                    self.lib_edit = None;
                }
                self.libs_changed();
                self.toast("Library removed: ", &name, false);
            }
            Err(e) => self.toast_err(&e),
        }
    }

    /// Bring back the built-in libraries that were removed (first, in their own order; the user's own stay after).
    pub fn lib_restore(&mut self) {
        let all = libs::all();
        if libs::missing_defaults(&all).is_empty() {
            return;
        }
        let defaults = libs::defaults();
        let mut out: Vec<Library> = defaults.iter().map(|d| all.iter().find(|l| l.id == d.id).cloned().unwrap_or_else(|| d.clone())).collect();
        out.extend(all.into_iter().filter(|l| !defaults.iter().any(|d| d.id == l.id)));
        match libs::save_all(&out) {
            Ok(()) => {
                self.libs_changed();
                self.toast("Default libraries are back", "", false);
            }
            Err(e) => self.toast_err(&e),
        }
    }

    /// After a library changed: its open lists and folders show the new types; a removed one's tabs go to This PC.
    pub fn libs_changed(&mut self) {
        let ids: Vec<String> = libs::all().into_iter().map(|l| l.id).collect();
        for t in 0..self.tabs.len() {
            for p in 0..self.tabs[t].panes.len() {
                match self.tabs[t].panes[p].loc.clone() {
                    Loc::Lib(id, _) if !ids.contains(&id) => self.go_in(t, p, Loc::ThisPc, false),
                    Loc::Lib(..) | Loc::ThisPc => self.load(t, p, true),
                    _ => {}
                }
            }
        }
        self.invalidate();
    }

    pub fn lib_dlg_click(&mut self, k: u8) {
        match k {
            0 => self.lib_edit = None,
            1 => self.lib_save(),
            2 => {
                if let Some(id) = self.lib_edit.as_ref().and_then(|e| e.id.clone()) {
                    self.lib_remove_ask(id);
                }
            }
            // Add folder: Windows' folder picker is modal, so it runs on its own thread
            3 => {
                if self.lib_edit.as_ref().is_some_and(|e| e.paths.len() < libs::MAX_PATHS) {
                    let hw = self.hwnd.0 as isize;
                    self.spawn(move || match crate::input::pick_folder(hw, "Add a folder to the library") {
                        Some(p) => Msg::LibFolder(p),
                        None => Msg::Refresh,
                    });
                }
            }
            10 | 11 => {
                if let Some(e) = self.lib_edit.as_mut() {
                    e.focus = k - 10;
                }
            }
            // View: Folders / Files / Shelves
            20..=22 => {
                if let Some(e) = self.lib_edit.as_mut() {
                    e.view = k - 20;
                }
            }
            // x on a row: a chosen folder goes, an excluded one comes back (rows: chosen first, then excluded)
            60.. => {
                if let Some(e) = self.lib_edit.as_mut() {
                    let i = (k - 60) as usize;
                    if i < e.paths.len() {
                        e.paths.remove(i);
                    } else if i - e.paths.len() < e.excluded.len() {
                        let j = i - e.paths.len();
                        e.excluded.remove(j);
                    }
                    e.first = e.first.min(lib_rows(e).saturating_sub(LIB_ROWS));
                    e.err = None;
                }
            }
            40.. => {
                if let Some(e) = self.lib_edit.as_mut()
                    && let Some(i) = libs::ICONS.get((k - 40) as usize)
                {
                    e.icon = i.to_string();
                }
            }
            _ => {}
        }
        self.invalidate();
    }

    /// The wheel over the folder list moves it one row per notch. True when the editor took the wheel.
    pub fn lib_wheel(&mut self, x: f32, y: f32, d: f32) -> bool {
        let Some(e) = self.lib_edit.as_mut() else { return false };
        if e.list_r.has(x, y) && lib_rows(e) > LIB_ROWS {
            let steps = (-d / 120.0).round() as i64;
            let max = (lib_rows(e) - LIB_ROWS) as i64;
            e.first = (e.first as i64 + if steps == 0 { -d.signum() as i64 } else { steps }).clamp(0, max) as usize;
            self.invalidate();
        }
        true
    }

    /// A folder chosen in the picker joins the open editor (once; one inside a chosen folder is already covered).
    pub fn lib_folder_add(&mut self, p: PathBuf) {
        if let Some(e) = self.lib_edit.as_mut() {
            let mut v = e.paths.clone();
            v.push(p.to_string_lossy().into_owned());
            match libs::clean_paths(&v) {
                Ok(c) => {
                    e.paths = c;
                    // the new folder comes into view
                    e.first = e.paths.len().saturating_sub(LIB_ROWS);
                    // and is no longer excluded (nor anything inside it)
                    let added = vec![p.to_string_lossy().into_owned()];
                    e.excluded.retain(|x| !libs::under_any(x, &added) && !libs::under_any(&added[0], std::slice::from_ref(x)));
                    e.err = None;
                }
                Err(m) => e.err = Some(m),
            }
        }
        self.invalidate();
    }

    pub fn lib_key(&mut self, vk: u16, ctrl: bool, shift: bool) {
        match vk {
            0x1B => self.lib_edit = None,
            0x0D => self.lib_save(),
            0x09 => {
                if let Some(e) = self.lib_edit.as_mut() {
                    e.focus = 1 - e.focus.min(1);
                }
            }
            _ => {
                let hwnd = self.hwnd;
                if let Some(e) = self.lib_edit.as_mut() {
                    let f = if e.focus == 0 { &mut e.name } else { &mut e.exts };
                    let before = f.text.clone();
                    crate::input::edit_key(hwnd, f, vk, ctrl, shift, "");
                    if f.text != before {
                        e.err = None;
                    }
                }
            }
        }
        self.invalidate();
    }

    pub fn lib_char(&mut self, s: &str) {
        if let Some(e) = self.lib_edit.as_mut() {
            if e.focus == 0 { e.name.insert(s) } else { e.exts.insert(s) }
            e.err = None;
        }
        self.invalidate();
    }

    pub fn lib_field(&mut self, k: u8) -> Option<&mut Field> {
        self.lib_edit.as_mut().map(|e| if k == 0 { &mut e.name } else { &mut e.exts })
    }

    pub fn paint_lib_edit(&mut self, t: &Theme) {
        let Some(e) = self.lib_edit.as_ref() else { return };
        let k = crate::paint::prog(e.at, 180.0, self.shooting);
        let (editing, name, exts, focus, err, paths, icon, first, excluded, view) = (e.id.is_some(), e.name.clone(), e.exts.clone(), e.focus, e.err.clone(), e.paths.clone(), e.icon.clone(), e.first, e.excluded.clone(), e.view);
        // the rows of the folder list: the chosen folders (or "All drives"), then the excluded ones
        let total = paths.len().max(1) + excluded.len();
        self.gfx.fill(Rect::new(0.0, 0.0, self.w, self.h), t.scrim.a(t.scrim.3 * k));
        self.hit(Rect::new(0.0, 0.0, self.w, self.h), Hit::Block);
        let w = 480.0f32.min(self.w - 40.0);
        let err_h = if err.is_some() { 28.0 } else { 0.0 };
        // the folders: one 36 px row each (or one "All drives" row), then Add folder
        let rows = total.min(LIB_ROWS) as f32;
        let folders_h = 18.0 + 24.0 + rows * 36.0 + 8.0 + 32.0;
        let icons_h = 14.0 + 24.0 + 36.0 * 2.0 + 4.0;
        let view_h = 14.0 + 24.0 + 32.0;
        let h = 20.0 + 28.0 + 20.0 + (24.0 + 34.0) * 2.0 + icons_h + view_h + 14.0 + folders_h + err_h + 20.0 + 68.0;
        let r = Rect::new((self.w - w) / 2.0, (self.h - h) / 2.0 + (1.0 - k) * 8.0, w, h);
        self.gfx.opacity_layer(r.inset(-60.0, -60.0), k.clamp(0.05, 1.0));
        self.card(r, R_MENU, t, true);
        self.hit(r, Hit::Block);
        self.gfx.text(if editing { "Edit library" } else { "New library" }, Rect::new(r.x + 24.0, r.y + 20.0, r.w - 48.0, 28.0), Font::Display, 20.0, 600, Align::Left, t.text);
        let fx = r.x + 24.0;
        let fw = r.w - 48.0;
        let mut y = r.y + 20.0 + 28.0 + 20.0;
        for (i, (label, f)) in [("Name", &name), ("File types", &exts)].into_iter().enumerate() {
            self.gfx.text(label, Rect::new(fx, y, fw, 18.0), Font::Ui, 12.0, 400, Align::Left, t.text2);
            y += 24.0;
            let fr = Rect::new(fx, y, fw, 34.0);
            let on = focus == i as u8;
            self.field_box(fr, on, t);
            self.field_text(FieldId::Lib(i as u8), f, Rect::new(fr.x + 10.0, fr.y, fr.w - 20.0, fr.h), 13.0, on, t, &[]);
            self.hit(fr, Hit::LibDlg(10 + i as u8));
            y += 34.0 + if i == 0 { 14.0 } else { 0.0 };
        }
        // Icon: one row of choices, the picked one marked
        y += 14.0;
        self.gfx.text("Icon", Rect::new(fx, y, fw, 18.0), Font::Ui, 12.0, 400, Align::Left, t.text2);
        y += 24.0;
        // two rows of 12; an icon another library shows already is left out (the plain library icon stays)
        let per = libs::ICONS.len().div_ceil(2);
        let step = ((fw + 4.0) / per as f32).min(40.0);
        let me = self.lib_edit.as_ref().and_then(|e| e.id.clone());
        let taken: Vec<String> = libs::all().iter().filter(|l| Some(&l.id) != me.as_ref()).map(|l| l.look().to_string()).collect();
        let free: Vec<(usize, &&str)> = libs::ICONS.iter().enumerate().filter(|(_, k)| **k == "library" || **k == icon || !taken.iter().any(|x| x == **k)).collect();
        for (n, (i, key)) in free.into_iter().enumerate() {
            let br = Rect::new(fx + step * (n % per) as f32, y + 40.0 * (n / per) as f32, step - 4.0, 36.0);
            let hit = Hit::LibDlg(40 + i as u8);
            let on = *key == icon;
            if on {
                self.gfx.fill_round(br, R_CTRL, t.accent.a(0.16));
                self.gfx.stroke_round(br, R_CTRL, t.accent, 1.5);
            } else if self.hov(hit) {
                self.gfx.fill_round(br, R_CTRL, t.text.a(0.06));
            }
            self.gfx.glyph(lib_glyph(key).0, br, 17.0, lib_color(key, t));
            self.hit(br, hit);
        }
        y += 36.0 * 2.0 + 4.0;
        // View: its folders, or only its files (in one run, or on shelves: one titled section per folder)
        y += 14.0;
        self.gfx.text("View", Rect::new(fx, y, fw, 18.0), Font::Ui, 12.0, 400, Align::Left, t.text2);
        y += 24.0;
        let seg = Rect::new(fx, y, fw, 32.0);
        self.gfx.fill_round(seg, R_CTRL, t.field);
        self.gfx.stroke_round(seg, R_CTRL, t.field_border, 1.0);
        let sw = seg.w / 3.0;
        for (i, label) in ["Folders", "Files", "Files on shelves"].into_iter().enumerate() {
            let sr = Rect::new(seg.x + i as f32 * sw, y, sw, 32.0).inset(3.0, 3.0);
            let h = Hit::LibDlg(20 + i as u8);
            let on = view as usize == i;
            if on {
                self.gfx.fill_round(sr, R_CTRL - 2.0, t.accent.a(0.16));
            } else if self.hov(h) {
                self.gfx.fill_round(sr, R_CTRL - 2.0, t.text.a(0.06));
            }
            self.gfx.text(label, sr, Font::Ui, 13.0, if on { 600 } else { 400 }, Align::Center, if on { t.accent_text } else { t.text });
            self.hit(sr, h);
        }
        y += 32.0;
        // Folders: where it looks (none = every drive); system places stay out by themselves
        y += 18.0;
        self.gfx.text("Folders", Rect::new(fx, y, fw, 18.0), Font::Ui, 12.0, 400, Align::Left, t.text2);
        y += 24.0;
        let lr = Rect::new(fx, y, fw, rows * 36.0);
        if let Some(e) = self.lib_edit.as_mut() {
            e.list_r = lr;
        }
        let more = total > LIB_ROWS;
        let sb = if more { 10.0 } else { 0.0 };
        self.gfx.fill_round(lr, R_CTRL, t.field);
        self.gfx.stroke_round(lr, R_CTRL, t.field_border, 1.0);
        let ex_w = self.gfx.measure("Excluded", Font::Ui, 12.0, 400);
        for row in first..(first + LIB_ROWS).min(total) {
            let ry = y + 36.0 * (row - first) as f32;
            if row > first {
                self.gfx.fill(Rect::new(fx + 1.0, ry, fw - 2.0, 1.0), t.divider);
            }
            // row -> (text, glyph, excluded?, index in the combined list for the x button)
            let all_drives = paths.is_empty() && row == 0;
            let ex = row >= paths.len().max(1);
            let k = if ex { paths.len() + row - paths.len().max(1) } else { row };
            if all_drives {
                self.gfx.glyph(0xE7F8, Rect::new(fx + 12.0, ry, 16.0, 36.0), 14.0, t.text3);
                self.gfx.text("All drives", Rect::new(fx + 38.0, ry, fw - 50.0, 36.0), Font::Ui, 13.0, 400, Align::Left, t.text3);
                continue;
            }
            let p = if ex { &excluded[row - paths.len().max(1)] } else { &paths[row] };
            let tag = if ex { ex_w + 12.0 } else { 0.0 };
            self.gfx.glyph(if ex { 0xEA39 } else { 0xE8B7 }, Rect::new(fx + 12.0, ry, 16.0, 36.0), 14.0, if ex { t.text3 } else { t.text2 });
            self.gfx.text(p, Rect::new(fx + 38.0, ry, fw - 38.0 - 40.0 - sb - tag, 36.0), Font::Ui, 13.0, 400, Align::Left, if ex { t.text2 } else { t.text });
            if ex {
                self.gfx.text("Excluded", Rect::new(fx + fw - 40.0 - sb - tag, ry, tag - 6.0, 36.0), Font::Ui, 12.0, 400, Align::Right, t.text3);
            }
            self.icon_btn(Rect::new(fx + fw - 34.0 - sb, ry + 4.0, 28.0, 28.0), 0xE711, 11.0, t.text2, Hit::LibDlg(60 + k as u8), R_CTRL, t);
        }
        // a thin scroll bar when the list holds more than it shows
        if more {
            let track = Rect::new(lr.r() - 8.0, lr.y + 4.0, 3.0, lr.h - 8.0);
            let k = LIB_ROWS as f32 / total as f32;
            let th = (track.h * k).max(18.0);
            let ty = track.y + (track.h - th) * first as f32 / (total - LIB_ROWS) as f32;
            self.gfx.fill_round(Rect::new(track.x, ty, track.w, th), 1.5, t.text3);
        }
        y += rows * 36.0 + 8.0;
        let al = "Add folder";
        let aw = self.gfx.measure(al, Font::Ui, 13.0, 400) + 14.0 + 8.0 + 28.0;
        let full = paths.len() >= libs::MAX_PATHS;
        self.button(Rect::new(fx, y, aw, 32.0), al, 0xE710, if full { Btn::Disabled } else { Btn::Std }, Hit::LibDlg(3), t);
        y += 32.0;
        if let Some(m) = &err {
            self.gfx.glyph(0xE7BA, Rect::new(fx, y + 8.0, 14.0, 20.0), 12.0, t.warn);
            self.gfx.text(m, Rect::new(fx + 22.0, y + 8.0, fw - 22.0, 20.0), Font::Ui, 12.0, 400, Align::Left, t.warn);
        }
        // footer: Remove on the left (an existing library), Cancel and Save on the right
        let fr = Rect::new(r.x, r.b() - 68.0, r.w, 68.0);
        self.gfx.clip(fr);
        self.gfx.fill_round(Rect::new(r.x, fr.y - 20.0, r.w, 88.0), 10.0, t.layer2);
        self.gfx.unclip();
        self.gfx.fill(Rect::new(fr.x, fr.y, fr.w, 1.0), t.divider);
        let bw = 96.0;
        let ok = !name.text.trim().is_empty() && !exts.text.trim().is_empty();
        self.button(Rect::new(fr.r() - 24.0 - bw, fr.y + 18.0, bw, 32.0), "Save", 0, if ok { Btn::Accent } else { Btn::Disabled }, Hit::LibDlg(1), t);
        self.button(Rect::new(fr.r() - 24.0 - 2.0 * bw - 8.0, fr.y + 18.0, bw, 32.0), "Cancel", 0, Btn::Std, Hit::LibDlg(0), t);
        let own = e_id_own(self.lib_edit.as_ref());
        if editing && own {
            let rw = self.gfx.measure("Remove", Font::Ui, 13.0, 400) + 14.0 + 8.0 + 28.0;
            self.button(Rect::new(fr.x + 24.0, fr.y + 18.0, rw, 32.0), "Remove", 0xE74D, Btn::Std, Hit::LibDlg(2), t);
        }
        self.gfx.pop_layer();
        if k != 1.0 {
            self.anim();
        }
    }

    /// "Add to library" > library i: the selected folders join it (a library on every drive has them already).
    pub fn lib_add_folders(&mut self, i: usize, folders: Vec<PathBuf>) {
        let mut all = libs::all();
        let Some(mut lib) = all.get(i).cloned() else { return };
        for f in &folders {
            match libs::with_folder(lib.clone(), &f.to_string_lossy()) {
                Ok(l) => lib = l,
                Err(e) => return self.toast_err(&e),
            }
        }
        let name = lib.name.clone();
        all[i] = lib;
        match libs::save_all(&all) {
            Ok(()) => {
                self.libs_changed();
                self.toast("Added to library: ", &name, false);
            }
            Err(e) => self.toast_err(&e),
        }
    }

    /// "Exclude from library" (inside a library): the selected folders leave it.
    pub fn lib_exclude(&mut self, folders: Vec<PathBuf>) {
        let Some(id) = (match &self.pane().loc {
            Loc::Lib(id, _) => Some(id.clone()),
            _ => None,
        }) else {
            return;
        };
        let mut all = libs::all();
        let Some(i) = all.iter().position(|l| l.id == id) else { return };
        let list: Vec<String> = folders.iter().map(|f| f.to_string_lossy().into_owned()).collect();
        match libs::without_folders(all[i].clone(), &list) {
            Ok(l) => {
                let name = l.name.clone();
                all[i] = l;
                match libs::save_all(&all) {
                    Ok(()) => {
                        self.libs_changed();
                        self.toast("Excluded from library: ", &name, false);
                    }
                    Err(e) => self.toast_err(&e),
                }
            }
            Err(e) => self.toast_err(&e),
        }
    }

    /// The "Add to library" submenu: every library (ticked and dimmed when it has the folders already), then
    /// "New library" with these folders.
    pub fn lib_add_items(&self, folders: &[PathBuf]) -> Vec<MItem> {
        let mut v: Vec<MItem> = vec![];
        for (i, l) in libs::all().iter().enumerate() {
            let has = !folders.is_empty() && folders.iter().all(|f| l.keeps(&f.to_string_lossy()));
            let mut m = MItem::new(&l.name, lib_glyph(l.look()).0, Act::None);
            m.value = i as i64;
            m.checked = has;
            m.enabled = !has;
            v.push(m);
        }
        let mut n = MItem::new("New library", 0xE710, Act::None);
        n.value = 999;
        n.sep = !v.is_empty();
        v.push(n);
        v
    }

    /// "New library" from the context menu: the editor opens with the folders filled in.
    pub fn lib_new_with(&mut self, folders: Vec<PathBuf>) {
        self.lib_edit_open(None);
        if let Some(e) = self.lib_edit.as_mut() {
            e.paths = libs::clean_paths(&folders.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>()).unwrap_or_default();
        }
        self.invalidate();
    }

    // ------------------------------------------------------------------ Settings
    /// Settings > Libraries: one row per library (icon, name, its types; Edit and Remove), then New library and,
    /// when a built-in one was removed, Restore. Returns the y below the card.
    pub fn paint_libs_settings(&mut self, x: f32, y: f32, w: f32, t: &Theme) -> f32 {
        let all = libs::all();
        let missing = !libs::missing_defaults(&all).is_empty();
        let rows_h = 60.0 * all.len() as f32;
        let r = Rect::new(x, y, w, rows_h + 56.0);
        self.set_card(r, t);
        for (i, l) in all.iter().enumerate() {
            let ry = r.y + 60.0 * i as f32;
            if i > 0 {
                self.gfx.fill(Rect::new(r.x, ry, r.w, 1.0), t.divider);
            }
            let (g, _) = lib_glyph(l.look());
            self.gfx.glyph(g, Rect::new(r.x + 16.0, ry, 20.0, 60.0), 18.0, lib_color(l.look(), t));
            let bx = r.r() - 16.0 - 32.0 * 2.0 - 4.0;
            // the user's own libraries have one more button (Remove) left of the pencil
            let tw = bx - if l.built_in() { 12.0 } else { 56.0 } - (r.x + 50.0);
            self.gfx.text(&l.name, Rect::new(r.x + 50.0, ry + 11.0, tw, 20.0), Font::Ui, 13.0, 400, Align::Left, t.text);
            let mut sub = libs::exts_short(&l.exts, 12);
            match l.paths.len() {
                0 => {}
                1 => sub = format!("{sub}  \u{00B7}  {}", l.paths[0]),
                n => sub = format!("{sub}  \u{00B7}  {n} folders"),
            }
            self.gfx.text(&sub, Rect::new(r.x + 50.0, ry + 31.0, tw, 18.0), Font::Ui, 12.0, 400, Align::Left, t.text2);
            // every library: Edit + an on/off switch (off: kept, not shown); the user's own also have Remove
            if !l.built_in() {
                self.icon_btn(Rect::new(bx - 52.0, ry + 14.0, 32.0, 32.0), 0xE74D, 14.0, t.text2, Hit::LibSet(1, i), R_CTRL, t);
            }
            self.icon_btn(Rect::new(bx - 12.0, ry + 14.0, 32.0, 32.0), 0xE70F, 14.0, t.text2, Hit::LibSet(0, i), R_CTRL, t);
            let sr = Rect::new(bx + 28.0, ry + 14.0, 40.0, 32.0);
            self.toggle(sr, !l.hidden, Hit::LibSet(4, i), t);
            self.hit(sr, Hit::LibSet(4, i));
        }
        let by = r.y + rows_h;
        if !all.is_empty() {
            self.gfx.fill(Rect::new(r.x, by, r.w, 1.0), t.divider);
        }
        let nl = "New library";
        let nw = self.gfx.measure(nl, Font::Ui, 13.0, 400) + 14.0 + 8.0 + 28.0;
        self.button(Rect::new(r.x + 16.0, by + 12.0, nw, 32.0), nl, 0xE710, Btn::Accent, Hit::LibSet(2, 0), t);
        if missing {
            let rl = "Restore default libraries";
            let rw = (self.gfx.measure(rl, Font::Ui, 13.0, 400) + 28.0).min(r.w - nw - 16.0 - 8.0 - 16.0);
            self.button(Rect::new(r.x + 16.0 + nw + 8.0, by + 12.0, rw, 32.0), rl, 0, Btn::Std, Hit::LibSet(3, 0), t);
        }
        r.b() + 12.0
    }

    pub fn lib_settings_click(&mut self, k: u8, i: usize) {
        let all = libs::all();
        match k {
            0 => {
                if let Some(l) = all.get(i) {
                    self.lib_edit_open(Some(l.id.clone()));
                }
            }
            1 => {
                if let Some(l) = all.get(i) {
                    self.lib_remove_ask(l.id.clone());
                }
            }
            2 => self.lib_edit_open(None),
            4 => {
                if let Some(l) = all.get(i) {
                    self.lib_set_hidden(&l.id, !l.hidden);
                }
            }
            _ => self.lib_restore(),
        }
    }

    // ------------------------------------------------------------------ File view
    /// The library shown in the active pane (its page or one of its folders).
    pub fn lib_here(&self) -> Option<Library> {
        self.pane().loc.lib()
    }

    /// Set a library's view (0 Folders, 1 Files in one run, 2 Files on shelves), saved with the library; every pane
    /// showing it follows, and one inside its folder goes to the library's page.
    pub fn lib_set_view(&mut self, id: &str, view: u8) {
        let mut all = libs::all();
        let Some(l) = all.iter_mut().find(|l| l.id == id) else { return };
        let (files, shelves) = (view > 0, if view > 0 { view == 2 } else { l.shelves });
        let changed = l.files != files || l.shelves != shelves;
        l.files = files;
        l.shelves = shelves;
        if changed && let Err(e) = libs::save_all(&all) {
            return self.toast_err(&e);
        }
        if let Loc::Lib(here, Some(_)) = self.pane().loc.clone()
            && here == id
        {
            self.go(Loc::Lib(here, None));
        }
        for t in 0..self.tabs.len() {
            for p in 0..self.tabs[t].panes.len() {
                if matches!(&self.tabs[t].panes[p].loc, Loc::Lib(x, None) if x == id) {
                    self.tabs[t].panes[p].shown_at = Instant::now();
                    self.load(t, p, false);
                }
            }
        }
        self.invalidate();
    }

    /// Fold or open shelf k of pane p (its title was clicked); the selection leaves a folded shelf.
    pub fn shelf_fold(&mut self, p: usize, k: usize) {
        let t = self.cur;
        let Some(pn) = self.tabs[t].panes.get_mut(p) else { return };
        let Some(s) = pn.shelves.get(k) else { return };
        let key = s.path.to_lowercase();
        if !pn.shelf_closed.remove(&key) {
            pn.shelf_closed.insert(key);
        }
        let roots = pn.loc.lib().map(|l| l.paths).unwrap_or_default();
        pn.reshelve(&roots);
        let shown: std::collections::HashSet<PathBuf> = pn.items.iter().map(|i| i.path.clone()).collect();
        pn.sel.retain(|x| shown.contains(x));
        pn.focus = pn.focus.filter(|f| *f < pn.items.len());
        pn.anchor = pn.anchor.filter(|f| *f < pn.items.len());
        self.invalidate();
    }

    // ------------------------------------------------------------------ Recycle Bin
    /// Count the Recycle Bin's items again, off the UI thread (the sidebar's Empty button shows only when it holds some).
    pub fn refresh_bin(&mut self) {
        self.spawn(|| Msg::BinCount(fmcore::recycle::count()));
    }

    // ------------------------------------------------------------------ sidebar
    pub fn lib_side_click(&mut self, i: usize) {
        self.side_open = false;
        if let Some(l) = libs::all().get(i) {
            self.go(Loc::Lib(l.id.clone(), None));
        }
    }

    /// The menu of a library (sidebar row or This PC tile): Open, Open in new tab, Edit, Turn off, Remove.
    pub fn lib_menu(&mut self, id: &str, x: f32, y: f32) {
        self.menu_gen += 1;
        let mut o = MItem::new("Open", 0xE8E5, Act::SideOpen);
        o.bold = true;
        let mut items = vec![o, MItem::new("Open in new tab", 0xE8A7, Act::SideNewTab), MItem::new("Edit library", 0xE70F, Act::LibEdit).sep(), MItem::new("Turn off library", 0xE7E8, Act::LibHide)];
        // the user's own libraries can also be removed (a built-in one is only turned off)
        if !libs::get(id).is_some_and(|l| l.built_in()) {
            items.push(MItem::new("Remove library", 0xE74D, Act::LibRemove));
        }
        self.menu_side = Some(Loc::Lib(id.to_string(), None));
        self.menu = Some(CtxMenu { x, y, items, paths: vec![], bg: true, seq: self.menu_gen, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
    }

    // ------------------------------------------------------------------ This PC
    /// One library tile of the This PC page: its icon, name and file types.
    pub fn paint_lib_tile(&mut self, r: Rect, it: &Item, t: &Theme) {
        let kind = lib_tile_id(&it.path).and_then(|id| libs::get(&id)).map(|l| l.look().to_string()).unwrap_or_default();
        let (g, _) = lib_glyph(&kind);
        self.gfx.glyph(g, Rect::new(r.x + 12.0, r.cy() - 16.0, 32.0, 32.0), 26.0, lib_color(&kind, t));
        let (fs, fs2) = (self.look.text(), self.look.small_text());
        self.gfx.text(&it.name, Rect::new(r.x + 56.0, r.y + 9.0, r.w - 66.0, 20.0), Font::Ui, fs, 400, Align::Left, t.text);
        self.gfx.text(&it.folder, Rect::new(r.x + 56.0, r.y + 29.0, r.w - 66.0, 18.0), Font::Ui, fs2, 400, Align::Left, t.text3);
    }

    // ------------------------------------------------------------------ pipe
    /// `gui lib [open ID | edit ID | new | add NAME|TYPES | remove ID | restore | save NAME|TYPES]` (tests, agents).
    pub fn lib_ipc(&mut self, arg: &str) -> String {
        let (cmd, rest) = arg.split_once(' ').map(|(a, b)| (a, b.trim())).unwrap_or((arg, ""));
        let id_of = |s: &str| libs::all().into_iter().find(|l| l.id.eq_ignore_ascii_case(s) || l.name.eq_ignore_ascii_case(s)).map(|l| l.id);
        let err = |e: &str| json!({"ok": false, "error": e}).to_string();
        match cmd {
            "" | "list" => {}
            "open" => match id_of(rest) {
                Some(id) => self.go(Loc::Lib(id, None)),
                None => return err("no such library"),
            },
            "edit" => match id_of(rest) {
                Some(id) => self.lib_edit_open(Some(id)),
                None => return err("no such library"),
            },
            "new" => self.lib_edit_open(None),
            // save NAME|TYPES[|FOLDER;FOLDER]: fill the open editor and press Save (errors show in it, as for a person)
            "save" | "add" => {
                let mut parts = rest.splitn(3, '|');
                let (n, e) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                let folders: Option<Vec<String>> = parts.next().map(|f| f.split(';').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect());
                if cmd == "add" || self.lib_edit.is_none() {
                    self.lib_edit_open(None);
                }
                if let Some(ed) = self.lib_edit.as_mut() {
                    ed.name = Field::new(n.trim());
                    ed.exts = Field::new(e.trim());
                    if let Some(f) = folders {
                        ed.paths = f;
                    }
                }
                self.lib_save();
            }
            "remove" => match id_of(rest) {
                Some(id) if libs::get(&id).is_some_and(|l| l.built_in()) => return err("a built-in library can be turned off (lib hide ID), not removed"),
                Some(id) => {
                    self.lib_remove = Some(id);
                    self.lib_remove_now();
                }
                None => return err("no such library"),
            },
            "hide" | "show" => match id_of(rest) {
                Some(id) => self.lib_set_hidden(&id, cmd == "hide"),
                None => return err("no such library"),
            },
            "restore" => self.lib_restore(),
            // view ID folders|files|shelves: the library's view (as Quick settings sets it)
            "view" => {
                let (who, v) = rest.rsplit_once(' ').unwrap_or((rest, ""));
                let Some(id) = id_of(who.trim()) else { return err("no such library") };
                let Some(k) = ["folders", "files", "shelves"].iter().position(|x| *x == v) else { return err("lib view ID folders|files|shelves") };
                self.lib_set_view(&id, k as u8);
            }
            // shelf K: fold or open shelf K of the active pane (as a click on its title)
            "shelf" => {
                let p = self.tab().active;
                match rest.parse::<usize>() {
                    Ok(k) if k < self.pane().shelves.len() => self.shelf_fold(p, k),
                    _ => return err("no such shelf"),
                }
            }
            _ => return err("lib [list | open ID | edit ID | new | add NAME|TYPES[|FOLDERS] | save NAME|TYPES[|FOLDERS] | remove ID | restore]"),
        }
        let pn = self.pane();
        let shelves: Vec<_> = pn.shelves.iter().map(|s| json!({"name": s.name, "path": s.path, "files": s.total, "folded": s.closed})).collect();
        json!({"ok": true, "libraries": lib_json(), "editor": self.lib_edit.as_ref().map(|e| json!({"name": e.name.text, "types": e.exts.text, "folders": e.paths, "excluded": e.excluded, "icon": e.icon, "view": e.view, "error": e.err})),
            "pane": {"lib_view": pn.lib_view, "rows": pn.rows().len(), "shelves": shelves}}).to_string()
    }
}

pub fn lib_json() -> serde_json::Value {
    json!(libs::all().iter().map(|l| json!({"id": l.id, "name": l.name, "kind": l.kind, "exts": l.exts, "paths": l.paths, "icon": l.icon, "excluded": l.excluded, "hidden": l.hidden,
        "view": if l.files { if l.shelves { "shelves" } else { "files" } } else { "folders" }})).collect::<Vec<_>>())
}
