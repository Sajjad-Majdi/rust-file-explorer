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

pub struct LibEdit {
    /// None: a new library
    pub id: Option<String>,
    pub name: Field,
    pub exts: Field,
    /// 0 name, 1 file types
    pub focus: u8,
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
        let (name, exts) = lib.as_ref().map(|l| (l.name.clone(), libs::exts_text(&l.exts))).unwrap_or_default();
        let mut nf = Field::new(&name);
        nf.select_all();
        self.close_popups();
        self.search_focus = false;
        self.path_edit = None;
        self.lib_edit = Some(LibEdit { id: lib.map(|l| l.id), name: nf, exts: Field::new(&exts), focus: 0, err: None, at: Instant::now() });
        self.invalidate();
    }

    pub fn lib_save(&mut self) {
        let Some(mut e) = self.lib_edit.take() else { return };
        let mut all = libs::all();
        match libs::validate(&all, e.id.as_deref(), &e.name.text, &e.exts.text) {
            Err(m) => {
                e.err = Some(m);
                self.lib_edit = Some(e);
            }
            Ok((name, exts)) => {
                match e.id.clone().and_then(|id| all.iter_mut().find(|l| l.id == id)) {
                    Some(l) => {
                        l.name = name.clone();
                        l.exts = exts;
                    }
                    None => {
                        let id = libs::new_id(&name, &all);
                        all.push(Library { id, name: name.clone(), kind: String::new(), exts });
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

    /// Ask before a library goes (its files stay where they are).
    pub fn lib_remove_ask(&mut self, id: String) {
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
            10 | 11 => {
                if let Some(e) = self.lib_edit.as_mut() {
                    e.focus = k - 10;
                }
            }
            _ => {}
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
        let (editing, name, exts, focus, err) = (e.id.is_some(), e.name.clone(), e.exts.clone(), e.focus, e.err.clone());
        self.gfx.fill(Rect::new(0.0, 0.0, self.w, self.h), t.scrim.a(t.scrim.3 * k));
        self.hit(Rect::new(0.0, 0.0, self.w, self.h), Hit::Block);
        let w = 480.0f32.min(self.w - 40.0);
        let err_h = if err.is_some() { 28.0 } else { 0.0 };
        let h = 20.0 + 28.0 + 20.0 + (24.0 + 34.0) * 2.0 + 14.0 + err_h + 20.0 + 68.0;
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
        if editing {
            let rw = self.gfx.measure("Remove", Font::Ui, 13.0, 400) + 14.0 + 8.0 + 28.0;
            self.button(Rect::new(fr.x + 24.0, fr.y + 18.0, rw, 32.0), "Remove", 0xE74D, Btn::Std, Hit::LibDlg(2), t);
        }
        self.gfx.pop_layer();
        if k != 1.0 {
            self.anim();
        }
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
            let (g, _) = lib_glyph(&l.kind);
            self.gfx.glyph(g, Rect::new(r.x + 16.0, ry, 20.0, 60.0), 18.0, lib_color(&l.kind, t));
            let bx = r.r() - 16.0 - 32.0 * 2.0 - 4.0;
            let tw = bx - 12.0 - (r.x + 50.0);
            self.gfx.text(&l.name, Rect::new(r.x + 50.0, ry + 11.0, tw, 20.0), Font::Ui, 13.0, 400, Align::Left, t.text);
            self.gfx.text(&libs::exts_short(&l.exts, 12), Rect::new(r.x + 50.0, ry + 31.0, tw, 18.0), Font::Ui, 12.0, 400, Align::Left, t.text2);
            self.icon_btn(Rect::new(bx, ry + 14.0, 32.0, 32.0), 0xE70F, 14.0, t.text2, Hit::LibSet(0, i), R_CTRL, t);
            self.icon_btn(Rect::new(bx + 36.0, ry + 14.0, 32.0, 32.0), 0xE74D, 14.0, t.text2, Hit::LibSet(1, i), R_CTRL, t);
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
            _ => self.lib_restore(),
        }
    }

    // ------------------------------------------------------------------ sidebar
    /// The sidebar's Libraries group (rows like the pinned places). Returns the y below it.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_side_libs(&mut self, x: f32, mut y: f32, w: f32, area: Rect, reveal: &mut Option<Rect>, fs: f32, t: &Theme) -> f32 {
        let all = libs::all();
        if !self.look.show_libs || all.is_empty() {
            return y;
        }
        self.gfx.text("Libraries", Rect::new(x + 12.0, y + 10.0, w, 18.0), Font::Ui, 12.0, 600, Align::Left, t.text3);
        y += 30.0;
        let here = match &self.pane().loc {
            Loc::Lib(id, _) => Some(id.clone()),
            _ => None,
        };
        for (i, l) in all.iter().enumerate() {
            let r = Rect::new(x, y, w, 32.0);
            let sel = here.as_deref() == Some(l.id.as_str());
            if sel {
                *reveal = Some(r);
            }
            self.nav_bg(r, sel, Hit::SideLib(i), t);
            let (g, _) = lib_glyph(&l.kind);
            self.gfx.glyph(g, Rect::new(r.x + 10.0, r.y, 16.0, r.h), 16.0, lib_color(&l.kind, t));
            self.gfx.text(&l.name, Rect::new(r.x + 38.0, r.y, r.w - 46.0, r.h), Font::Ui, fs, 400, Align::Left, t.text);
            if r.b() > area.y + 1.0 && r.y < area.b() - 1.0 {
                self.hit(r, Hit::SideLib(i));
            }
            y += 32.0;
        }
        y + 6.0
    }

    /// Rows the rail (icons-only sidebar) gives the libraries.
    pub fn rail_libs(&self) -> usize {
        if self.look.show_libs { libs::all().len() } else { 0 }
    }

    /// The libraries on the rail: one icon each, then a divider. Returns the y below.
    pub fn paint_rail_libs(&mut self, x: f32, mut y: f32, area: Rect, t: &Theme) -> f32 {
        if self.rail_libs() == 0 {
            return y;
        }
        let here = match &self.pane().loc {
            Loc::Lib(id, _) => Some(id.clone()),
            _ => None,
        };
        for (i, l) in libs::all().iter().enumerate() {
            let r = Rect::new(x, y, 40.0, 36.0);
            let f = ((r.b().min(area.b()) - r.y.max(area.y)) / r.h).clamp(0.0, 1.0);
            if f > 0.02 {
                if f < 0.99 {
                    self.gfx.opacity_layer(r.inset(-2.0, -2.0), f * f);
                }
                self.nav_bg(r, here.as_deref() == Some(l.id.as_str()), Hit::SideLib(i), t);
                self.gfx.glyph(lib_glyph(&l.kind).0, r, 16.0, lib_color(&l.kind, t));
                if f < 0.99 {
                    self.gfx.pop_layer();
                }
            }
            if r.y >= area.y - 1.0 && r.b() <= area.b() + 1.0 {
                self.hit(r, Hit::SideLib(i));
            }
            y += 38.0;
        }
        y += 6.0;
        self.gfx.fill(Rect::new(x + 8.0, y, 24.0, 1.0), t.divider);
        y + 10.0
    }

    pub fn lib_side_click(&mut self, i: usize) {
        self.side_open = false;
        if let Some(l) = libs::all().get(i) {
            self.go(Loc::Lib(l.id.clone(), None));
        }
    }

    /// The menu of a library (sidebar row or This PC tile): Open, Open in new tab, Edit, Remove.
    pub fn lib_menu(&mut self, id: &str, x: f32, y: f32) {
        self.menu_gen += 1;
        let mut o = MItem::new("Open", 0xE8E5, Act::SideOpen);
        o.bold = true;
        let items = vec![o, MItem::new("Open in new tab", 0xE8A7, Act::SideNewTab), MItem::new("Edit library", 0xE70F, Act::LibEdit).sep(), MItem::new("Remove library", 0xE74D, Act::LibRemove)];
        self.menu_side = Some(Loc::Lib(id.to_string(), None));
        self.menu = Some(CtxMenu { x, y, items, paths: vec![], bg: true, seq: self.menu_gen, loading: false, shell: vec![], apps: vec![], at: Instant::now() });
    }

    // ------------------------------------------------------------------ This PC
    /// One library tile of the This PC page: its icon, name and file types.
    pub fn paint_lib_tile(&mut self, r: Rect, it: &Item, t: &Theme) {
        let kind = lib_tile_id(&it.path).and_then(|id| libs::get(&id)).map(|l| l.kind).unwrap_or_default();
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
            // save NAME|TYPES: fill the open editor and press Save (errors show in it, as for a person)
            "save" | "add" => {
                let (n, e) = rest.split_once('|').unwrap_or((rest, ""));
                if cmd == "add" || self.lib_edit.is_none() {
                    self.lib_edit_open(None);
                }
                if let Some(ed) = self.lib_edit.as_mut() {
                    ed.name = Field::new(n.trim());
                    ed.exts = Field::new(e.trim());
                }
                self.lib_save();
            }
            "remove" => match id_of(rest) {
                Some(id) => {
                    self.lib_remove = Some(id);
                    self.lib_remove_now();
                }
                None => return err("no such library"),
            },
            "restore" => self.lib_restore(),
            _ => return err("lib [list | open ID | edit ID | new | add NAME|TYPES | save NAME|TYPES | remove ID | restore]"),
        }
        json!({"ok": true, "libraries": lib_json(), "editor": self.lib_edit.as_ref().map(|e| json!({"name": e.name.text, "types": e.exts.text, "error": e.err}))}).to_string()
    }
}

pub fn lib_json() -> serde_json::Value {
    json!(libs::all().iter().map(|l| json!({"id": l.id, "name": l.name, "kind": l.kind, "exts": l.exts})).collect::<Vec<_>>())
}
