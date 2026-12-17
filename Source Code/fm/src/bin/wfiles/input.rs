//! Mouse, keyboard, actions, menus, dialogs and the `wfm gui` command set.
use crate::app::*;
use crate::fmt::Field;
use crate::gfx::Rect;
use crate::jobs;
use crate::model::*;
use crate::paint::{self, content_h, pane_geoms, row_geom};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Settings > Files and folders > Open pictures in
pub const PICTURE_OPENERS: [&str; 2] = ["Rust File Explorer viewer", "Default app"];

pub const STYLES: [&str; 4] = ["Lowercase, words joined by -", "Lowercase, words joined by _", "Title Case With Spaces", "camelCase"];

const VK_F: u16 = 0x46;

impl App {
    // ------------------------------------------------------------------ helpers
    pub fn close_popups(&mut self) -> bool {
        let any = self.menu.is_some() || self.drop.is_some() || self.sub.is_some();
        self.retire_menu();
        // the menu's app list and icons are not needed once it is gone
        self.open_with = None;
        if let Some(d) = self.sub.take() {
            self.drop_out = Some((d, true, Instant::now()));
        }
        let mut changed_scope = false;
        if let Some(d) = self.drop.take() {
            changed_scope = d.kind == DropKind::CleanupScope && self.cleanup_finish_scope();
            self.drop_out = Some((d, false, Instant::now()));
        }
        if any {
            self.anim();
            self.invalidate();
        }
        changed_scope
    }

    /// Close the context menu with its short fade-out.
    pub fn retire_menu(&mut self) {
        if let Some(m) = self.menu.take() {
            self.menu_out = Some((m, Instant::now()));
            self.anim();
        }
        if let Some(d) = self.sub.take() {
            self.drop_out = Some((d, true, Instant::now()));
        }
    }

    /// Ctrl / Shift now (a test drag can set them without touching the real keyboard).
    pub fn key_mods(&self) -> (bool, bool) {
        if let Some(m) = self.test_mods {
            return m;
        }
        let (c, s, _) = mods();
        (c, s)
    }

    /// The hovered target changed: start the hover fades.
    fn set_hover(&mut self, h: Hit) {
        self.hover = h;
        self.tip_arm();
        let key = if self.nc_hover != Hit::None { Some(self.nc_hover) } else if h == Hit::None || h == Hit::Block || matches!(h, Hit::ListBg(_)) { None } else { Some(h) };
        self.hov_f.only(key);
        self.anim();
    }

    /// Hover moved to another target: hide the tooltip and wait ~500 ms before showing the new one.
    fn tip_arm(&mut self) {
        let h = if self.nc_hover != Hit::None { self.nc_hover } else { self.hover };
        if self.tip.as_ref().map(|t| t.0) != Some(h) {
            if self.tip.take().is_some() {
                self.invalidate();
            }
            if !matches!(h, Hit::None | Hit::Block | Hit::ListBg(_)) {
                self.timer(T_TIP, 500);
            }
        }
    }

    /// The tooltip of a target: names and keys of icon-only buttons, the full text of a cut name.
    pub fn tip_text(&mut self, h: Hit) -> Option<String> {
        if let Hit::Cleanup(target) = h {
            return self.cleanup_tip(target);
        }
        let s = match h {
            Hit::Back => "Back (Alt+Left)".to_string(),
            Hit::Fwd => "Forward (Alt+Right)".to_string(),
            Hit::Up => "Up (Alt+Up)".to_string(),
            Hit::TabAdd => "New tab (Ctrl+T)".to_string(),
            Hit::TabScroll(d) => (if d < 0 { "Scroll tabs left" } else { "Scroll tabs right" }).to_string(),
            Hit::TabClose(_) => "Close tab (Ctrl+W)".to_string(),
            Hit::ViewBtn => "View".to_string(),
            Hit::QuickBtn => "Quick settings".to_string(),
            Hit::LibEditBtn => "Library settings".to_string(),
            Hit::LibAct(0) => "Play all in media player".to_string(),
            Hit::LibAct(1) => "Shuffle and play".to_string(),
            Hit::LibAct(_) => "Start fullscreen slideshow".to_string(),
            Hit::SideBinEmpty => "Empty Recycle Bin".to_string(),
            Hit::Shelf(p, k) => self.tab().panes.get(p)?.shelves.get(k)?.path.clone(),
            Hit::SortBtn => "Sort".to_string(),
            Hit::Cmd(k) => ["Cut (Ctrl+X)", "Copy (Ctrl+C)", "Paste (Ctrl+V)", "Rename (F2)", "Share", "Delete (Del)", "See more", "Details pane (Alt+Shift+P)", "Empty Recycle Bin", "Restore the selected items"][k.min(9) as usize].to_string(),
            Hit::Dp(_) => "Close (Alt+Shift+P)".to_string(),
            Hit::ViewQuick(0) => "Details (Ctrl+Shift+1)".to_string(),
            Hit::ViewQuick(_) => "Grid (Ctrl+Shift+2)".to_string(),
            Hit::New => "New (Ctrl+Shift+N: folder)".to_string(),
            Hit::OmniClear => "Clear".to_string(),
            Hit::OmniSearch => "Search (Ctrl+F)".to_string(),
            Hit::Ask => "AI Search: describe what you need in your own words, in any language (Enter)".to_string(),
            Hit::Min => "Minimize".to_string(),
            Hit::Max => if unsafe { IsZoomed(self.hwnd).as_bool() } { "Restore down".to_string() } else { "Maximize".to_string() },
            Hit::Close => "Close".to_string(),
            Hit::MenuQuick(k) => ["Cut (Ctrl+X)", "Copy (Ctrl+C)", "Rename (F2)", "Delete (Delete)"].get(k as usize)?.to_string(),
            Hit::SideSettings => "Settings (Ctrl+,)".to_string(),
            Hit::SideThisPc if self.rail() => "This PC".to_string(),
            Hit::SideLib(i) if self.rail() => fmcore::libraries::all().get(i)?.name.clone(),
            Hit::LibSet(0, _) => "Edit".to_string(),
            Hit::LibSet(1, _) => "Remove".to_string(),
            Hit::LibSet(4, _) => "Show in the sidebar and on This PC".to_string(),
            Hit::Side(usize::MAX) => if self.rail() && !self.side_open { "Expand sidebar".to_string() } else { "Collapse sidebar".to_string() },
            Hit::Side(i) if self.rail() => {
                let n = self.side.len();
                if i < n {
                    self.side[i].0.clone()
                } else {
                    let d = self.drives.get(i - n)?;
                    let letter = d.root.trim_end_matches('\\').to_string();
                    if d.label.is_empty() { letter } else { format!("{} ({letter})", d.label) }
                }
            }
            Hit::Tab(i) => {
                let w = self.name_w.iter().find(|x| x.0 == h)?.1;
                let title = self.tabs.get(i)?.title();
                if self.gfx.measure(&title, crate::gfx::Font::Ui, 12.0, 400) <= w {
                    return None;
                }
                title
            }
            Hit::Row(p, i) => {
                let w = self.name_w.iter().find(|x| x.0 == h)?.1;
                let it = self.tab().panes.get(p)?.rows().get(i)?.clone();
                let name = self.display_name(&it);
                let fs = self.look.text();
                if self.gfx.measure(&name, crate::gfx::Font::Ui, fs, 400) <= w {
                    return None;
                }
                name
            }
            _ => return None,
        };
        Some(s)
    }

    pub fn nc_hover_changed(&mut self) {
        self.tip_arm();
        // off a caption button: the client place under the pointer keeps its hover (WM_NCMOUSELEAVE comes after
        // the WM_MOUSEMOVE that lit it)
        let h = self.hover;
        let key = if self.nc_hover != Hit::None { Some(self.nc_hover) } else if matches!(h, Hit::None | Hit::Block | Hit::ListBg(_)) { None } else { Some(h) };
        self.hov_f.only(key);
        self.anim();
    }

    /// Settings: show category `k` (from the top of its page).
    pub fn set_category(&mut self, k: u8) {
        let k = k % crate::app::SET_CATS.len() as u8;
        if self.set_cat != k {
            self.set_cat = k;
            self.key_focus = false;
            self.accent_field = None;
            let p = self.tab().active;
            let pane = &mut self.tab_mut().panes[p];
            pane.scroll = 0.0;
            pane.sf.set(0.0);
            pane.sf_written = 0.0;
            pane.shown_at = Instant::now();
        }
        self.invalidate();
    }

    fn sel_items(&self) -> Vec<Item> {
        self.pane().selected()
    }

    fn sel_paths(&self) -> Vec<PathBuf> {
        self.pane().selected_paths()
    }

    pub fn jobs_changed(&mut self) {
        // finished jobs: refresh the folders they touched, show a toast once
        let (done, asking): (Vec<jobs::Job>, Vec<u64>) = {
            let q = self.jobs.0.lock().unwrap();
            (q.jobs.iter().filter(|j| !j.active()).cloned().collect(), q.jobs.iter().filter(|j| j.active() && j.open_clashes() > 0).map(|j| j.id).collect())
        };
        // a job waits for an answer (Skip / Replace / Keep both): show the question at once, once per job
        for id in asking {
            if self.asked_jobs.insert(id) {
                self.xfer_open = true;
                self.tip = None;
            }
        }
        let mut refresh = false;
        for j in done {
            if self.seen_done(j.id) {
                continue;
            }
            refresh = true;
            if let Some(a) = j.arc.clone() {
                match &j.state {
                    jobs::State::Done => {
                        let out = j.results.first().cloned().unwrap_or_default();
                        let renamed = if j.renamed > 0 { format!(" ({} name{} changed for Windows)", j.renamed, if j.renamed == 1 { "" } else { "s" }) } else { String::new() };
                        if j.kind == jobs::Kind::Compress {
                            self.toast("Compressed into ", &format!("{}{renamed}", fmcore::archive::file_name(&out)), true);
                        } else if !j.errors.is_empty() {
                            self.toast_err(&format!("Extracted to {}, but {} item{} could not be read: {}", folder_title(&out), j.errors.len(), if j.errors.len() == 1 { "" } else { "s" }, j.errors[0]));
                        } else {
                            self.toast("Extracted to ", &format!("{}{renamed}", folder_title(&out)), true);
                        }
                        self.toast_job = Some(j.id);
                    }
                    jobs::State::Failed(_) if j.need_pw.is_some() => {
                        self.toast = None;
                        let name = fmcore::archive::file_name(&a.archive);
                        self.pw_ask = Some(crate::app::PwAsk { name, then: crate::app::PwThen::Job(a), field: Field::default(), wrong: j.need_pw == Some(true), show: false });
                    }
                    jobs::State::Failed(e) => self.toast_err(&format!("Could not finish: {e}")),
                    _ => {}
                }
                continue;
            }
            if j.state == jobs::State::Done {
                let verb = if j.kind == jobs::Kind::Move { "Moved" } else { "Copied" };
                // only what was really done counts: identical items that were skipped (a move into its own folder, a
                // copy over the same file) are not "copied"
                let n = j.srcs.len().saturating_sub(j.identical);
                let place = folder_title(&j.dest);
                if n == 0 {
                    let what = if j.srcs.len() == 1 { "it is" } else { "they are" };
                    self.toast(&format!("Nothing {}: {what} already in ", verb.to_lowercase()), &place, false);
                } else {
                    let skipped = if j.identical > 0 { format!(" ({} identical skipped)", j.identical) } else { String::new() };
                    self.toast(&format!("{verb} {n} item{} to ", if n == 1 { "" } else { "s" }), &format!("{place}{skipped}"), !j.journal.is_empty());
                }
                // a copy made next to its original ("name - Copy") is the new selection
                if j.kind == jobs::Kind::Copy
                    && let Some(first) = j.results.first()
                    && self.pane().dir().is_some_and(|d| fmcore::util::path_eq(&d, &j.dest))
                    && j.srcs.iter().any(|s| s.parent().is_some_and(|p| fmcore::util::path_eq(p, &j.dest)))
                {
                    self.pane_mut().want = Some(first.clone());
                }
                self.toast_job = Some(j.id);
            } else if let jobs::State::Failed(e) = &j.state {
                self.toast_err(&format!("Could not finish: {e}"));
            }
        }
        if refresh {
            self.refresh_all();
            // free space on the drives changed (This PC's bars)
            self.drives_changed();
        }
        self.invalidate();
    }

    fn seen_done(&mut self, id: u64) -> bool {
        if self.done_seen.contains(&id) {
            return true;
        }
        self.done_seen.insert(id);
        false
    }

    pub fn on_timer(&mut self, id: usize) {
        unsafe {
            match id {
                T_ANIM => {
                    let _ = KillTimer(Some(self.hwnd), T_ANIM);
                    self.invalidate();
                }
                T_RELIST => {
                    let _ = KillTimer(Some(self.hwnd), T_RELIST);
                    self.refresh_all();
                }
                crate::app::T_LIBS => {
                    let _ = KillTimer(Some(self.hwnd), id);
                    self.refresh_libs();
                }
                crate::drives::T_DRIVES | crate::drives::T_DRIVES2 => self.drives_timer(id),
                crate::drives::T_HOLD => self.hold_timer(),
                crate::drives::T_WATCH => {
                    let _ = KillTimer(Some(self.hwnd), id);
                    self.drives_watch_start();
                }
                T_RECENT => {
                    let _ = KillTimer(Some(self.hwnd), T_RECENT);
                    self.recent_reload();
                }
                T_SEARCH => {
                    let _ = KillTimer(Some(self.hwnd), T_SEARCH);
                    self.search_due();
                }
                T_RENAME => {
                    let _ = KillTimer(Some(self.hwnd), T_RENAME);
                    // the slow second click was not part of a double-click: rename, if that item is still the one
                    // selected and nothing else took the keys meanwhile
                    if let Some(path) = self.rename_due.take()
                        && self.inline.is_none()
                        && self.rename.is_none()
                        && self.menu.is_none()
                        && self.drag_in.is_none()
                        && self.pane().sel.len() == 1
                        && self.pane().sel.contains(&path)
                    {
                        self.inline_rename(path);
                        self.invalidate();
                    }
                }
                T_DRAGTAB => {
                    let _ = KillTimer(Some(self.hwnd), T_DRAGTAB);
                    self.drag_rest_on_tab();
                }
                T_TOAST => {
                    if let Some(t) = &self.toast {
                        if !t.hover && t.at.elapsed() > Duration::from_secs(6) {
                            self.toast = None;
                            let _ = KillTimer(Some(self.hwnd), T_TOAST);
                        }
                    } else {
                        let _ = KillTimer(Some(self.hwnd), T_TOAST);
                    }
                    self.invalidate();
                }
                T_CARET => {
                    self.caret_on = !self.caret_on;
                    if self.pw_ask.is_some() || self.comp.is_some() || self.path_edit.is_some() || self.search_focus || self.inline.is_some() || self.palette.is_some() || self.rename.is_some() || self.key_focus || self.accent_field.is_some() || self.dp.edit.is_some() || self.lib_edit.is_some() {
                        self.invalidate();
                    } else {
                        // nothing to blink: no timer at all while idle
                        let _ = KillTimer(Some(self.hwnd), T_CARET);
                        self.caret_timer = false;
                    }
                }
                T_MARQ => self.marquee_tick(),
                T_FIELD => self.field_tick(),
                T_TRIM => {
                    let _ = KillTimer(Some(self.hwnd), T_TRIM);
                    // wait while things still move (a list loading, an animation): try again a bit later
                    if self.sizes_busy.is_empty() && self.tabs.iter().all(|t| t.panes.iter().all(|p| !p.loading)) {
                        crate::app::trim_memory();
                    } else {
                        self.timer(T_TRIM, 1500);
                    }
                }
                T_TIP => {
                    let _ = KillTimer(Some(self.hwnd), T_TIP);
                    let h = if self.nc_hover != Hit::None { self.nc_hover } else { self.hover };
                    // (no tooltip of the cut name over the box that name is being edited in)
                    if self.menu.is_none() && self.drop.is_none() && self.pressed == Hit::None
                        && !(self.inline.is_some() && self.inline_rect.has(self.mx, self.my))
                        && let Some(s) = self.tip_text(h)
                    {
                        self.tip = Some((h, s, self.mx, self.my));
                        self.invalidate();
                    }
                }
                _ => {}
            }
        }
    }

    fn the_dir(&self) -> Option<PathBuf> {
        self.pane().dir()
    }

    /// Open a search marker row: "N more in ..." unfolds its group; "N hidden ..." turns on Include system & temp.
    fn search_marker(&mut self, p: usize, path: &str) {
        let t = self.cur;
        if let Some(s) = self.tabs[t].panes[p].search.as_mut() {
            if let Some(key) = path.strip_prefix(crate::rank::MORE) {
                s.open.insert(key.to_string());
            } else if path == crate::rank::HIDDEN {
                s.junk = true;
            }
            s.rearrange();
        }
        self.tabs[t].panes[p].sel.clear();
        self.invalidate();
    }

    pub fn open_item(&mut self, it: &Item, new_tab: bool) {
        if it.recycled.is_some() {
            return;
        }
        if it.kind == crate::ficons::Kind::Drive && self.unlock_instead(&it.path) {
            return;
        }
        // a library tile of This PC
        if let Some(id) = lib_tile_id(&it.path) {
            if new_tab { self.new_tab(Loc::Lib(id, None)) } else { self.go(Loc::Lib(id, None)) }
            return;
        }
        if it.path.to_string_lossy().starts_with("::") {
            let p = self.tab().active;
            let path = it.path.to_string_lossy().into_owned();
            self.search_marker(p, &path);
            return;
        }
        // on a phone: folders go deeper, a file is copied to the temp folder and opened there
        if fmcore::phone::is(&it.path) {
            if it.is_dir {
                let l = Loc::Folder(it.path.clone());
                if new_tab { self.new_tab(l) } else { self.go(l) }
            } else {
                let p = it.path.clone();
                self.toast("Opening...", "", false);
                self.spawn(move || match fmcore::phone::fetch(&p) {
                    Ok(p) => Msg::OpenTemp(p),
                    Err(e) => Msg::ToastErr(e),
                });
            }
            return;
        }
        // inside an archive: folders go deeper, files are taken out to the temp folder and opened
        if let Loc::Archive(archive, _) = self.pane().loc.clone()
            && let Some(inside) = crate::arcview::inside_of(&archive, &it.path)
        {
            if it.is_dir {
                let l = Loc::Archive(archive, inside);
                if new_tab { self.new_tab(l) } else { self.go(l) }
            } else {
                self.arc_open(archive, inside, None);
            }
            return;
        }
        // an archive opens like a folder (our own engine reads it)
        if !it.is_dir && it.is_archive() && fmcore::archive::detect(&it.path).is_some() {
            let l = Loc::Archive(it.path.clone(), String::new());
            if new_tab { self.new_tab(l) } else { self.go(l) }
            return;
        }
        if it.is_dir {
            // a folder of a library's list opens inside the library (only its kind of file)
            if let Loc::Lib(id, None) = self.pane().loc.clone() {
                let l = Loc::Lib(id, Some(it.path.clone()));
                if new_tab { self.new_tab(l) } else { self.go(l) }
                return;
            }
            if new_tab {
                self.new_tab(Loc::Folder(it.path.clone()));
            } else {
                self.go(Loc::Folder(it.path.clone()));
            }
            return;
        }
        // shortcuts to folders open here
        if it.ext() == "lnk"
            && let Some(l) = fmcore::info::read_shortcut(&it.path)
            && Path::new(&l.target).is_dir()
        {
            self.go(Loc::Folder(PathBuf::from(l.target)));
            return;
        }
        // pictures: the built-in viewer, stepping through this list's pictures in the order shown (Settings can send
        // them to the Windows default app instead)
        if self.ui.viewer && fmcore::picture::is_picture(&it.ext()) {
            let (list, idx) = self.picture_list(&it.path);
            crate::viewer::open(self, list, idx);
            return;
        }
        // a disc image whose default action is Windows' "Mount": mount it here (off the UI thread) and open the new
        // drive in a new tab, as Explorer opens it after mounting; This PC shows it at once
        if fmcore::volume::mounts_by_default(&it.ext()) {
            self.mount_and_open(it.path.clone());
            return;
        }
        let p = it.path.clone();
        // pictures, videos and songs get their folder neighbours in the list's order (arrow keys in Photos)
        let (col, desc) = self.pane().sort;
        let prop = match col {
            SortCol::Name => "System.ItemNameDisplay",
            SortCol::Date => "System.DateModified",
            SortCol::Size => "System.Size",
            SortCol::Type => "System.ItemTypeText",
            SortCol::Meta(c) => c.prop_key().unwrap_or("System.ItemNameDisplay"),
        };
        let r = if fmcore::shell::neighbor_kinds(&it.ext()).is_some() && matches!(self.pane().loc, Loc::Folder(_)) {
            fmcore::shell::open_with_neighbors(&p, prop, desc)
        } else {
            fmcore::shell::open_file(&p)
        };
        if let Err(e) = r {
            self.toast_err(&e);
        }
    }

    fn open_selection(&mut self, new_tab: bool) {
        let sel = self.sel_items();
        if sel.len() == 1 || (new_tab && !sel.is_empty()) {
            for it in sel {
                self.open_item(&it, new_tab);
            }
        } else {
            // several pictures: one viewer that steps through just them (in the list's order)
            let pics: Vec<PathBuf> = if self.ui.viewer { sel.iter().filter(|i| !i.is_dir && i.recycled.is_none() && fmcore::picture::is_picture(&i.ext())).map(|i| i.path.clone()).collect() } else { vec![] };
            if !pics.is_empty() {
                crate::viewer::open(self, pics.clone(), 0);
            }
            for it in sel.into_iter().filter(|i| !i.is_dir && !pics.contains(&i.path)).take(20) {
                self.open_item(&it, false);
            }
        }
    }

    /// The pictures the viewer steps through when `path` is opened: the active pane's pictures in the order they are
    /// shown (sort, filter, search results) when `path` is one of its rows, else the pictures of its folder by name.
    pub fn picture_list(&self, path: &Path) -> (Vec<PathBuf>, usize) {
        let ok = |i: &Item| !i.is_dir && i.recycled.is_none() && !i.path.to_string_lossy().starts_with("::") && fmcore::picture::is_picture(&i.ext());
        let rows: Vec<PathBuf> = self.pane().rows().iter().filter(|i| ok(i)).map(|i| i.path.clone()).collect();
        if let Some(i) = rows.iter().position(|p| fmcore::util::path_eq(p, path)) {
            return (rows, i);
        }
        let mut list: Vec<(String, PathBuf)> = path
            .parent()
            .and_then(|d| fmcore::list::list_dir(d, self.ui.hidden).ok().map(|v| (d.to_path_buf(), v)))
            .map(|(d, v)| v.into_iter().filter(|e| !e.is_dir() && fmcore::picture::is_picture(&e.ext())).map(|e| (e.name.clone(), d.join(&e.name))).collect())
            .unwrap_or_default();
        list.sort_by(|a, b| fmcore::list::natural_cmp(&a.0, &b.0));
        let list: Vec<PathBuf> = list.into_iter().map(|x| x.1).collect();
        match list.iter().position(|p| fmcore::util::path_eq(p, path)) {
            Some(i) => (list, i),
            None => (vec![path.to_path_buf()], 0),
        }
    }

    /// The viewer's "Show in folder": the picture's folder in this window with the picture selected, window in front.
    pub fn reveal_picture(&mut self, p: &Path) {
        let dir = if fmcore::phone::is(p) { fmcore::phone::parent(p) } else { p.parent().map(|d| d.to_path_buf()) };
        let Some(dir) = dir else { return };
        let here = self.pane().dir().is_some_and(|d| fmcore::util::path_eq(&d, &dir)) && !self.pane().searching();
        if here && self.pane().rows().iter().any(|r| fmcore::util::path_eq(&r.path, p)) {
            self.select_path(p);
            let (t, pn) = (self.cur, self.tab().active);
            if let Some(i) = self.pane().focus {
                self.scroll_to(t, pn, i);
            }
        } else {
            if self.pane().searching() {
                self.end_search();
            }
            self.go(Loc::Folder(dir));
            self.pane_mut().want = Some(p.to_path_buf());
        }
        unsafe {
            let h = self.hwnd;
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, if self.offscreen || std::env::var("WFILES_TEST").is_ok() { SW_SHOWNOACTIVATE } else { SW_RESTORE });
            }
            if !self.offscreen && std::env::var("WFILES_TEST").is_err() {
                let _ = SetForegroundWindow(h);
            }
        }
        self.invalidate();
    }

    /// Run an action on the current selection (pill, menu, keys, palette, IPC).
    pub fn act(&mut self, a: Act) {
        // inside an archive nothing can be changed or copied out by the clipboard: Extract does it
        if matches!(self.pane().loc, Loc::Archive(..))
            && matches!(a, Act::Cut | Act::Copy | Act::Paste | Act::PasteInto | Act::Rename | Act::Delete | Act::DeleteForGood | Act::NewFolder | Act::NewMenu | Act::NewDocument(..) | Act::Zip | Act::CompressDlg | Act::CompressRar | Act::ExtractTo | Act::ExtractHere)
        {
            return self.toast("Inside an archive nothing can be changed: use Extract selected", "", false);
        }
        let sel = self.sel_items();
        let paths: Vec<PathBuf> = sel.iter().map(|i| i.path.clone()).collect();
        let dir = self.the_dir();
        // on a phone: copy from it and paste into it; everything that changes or needs a real file stays off
        let on_phone = dir.as_deref().is_some_and(fmcore::phone::is) || paths.iter().any(|p| fmcore::phone::is(p));
        if on_phone
            && matches!(
                a,
                Act::Cut | Act::Rename | Act::BatchRename | Act::Delete | Act::DeleteForGood | Act::NewFolder | Act::NewMenu | Act::NewDocument(..) | Act::Zip | Act::CompressDlg | Act::CompressRar | Act::ExtractTo | Act::ExtractHere | Act::MoveToMenu | Act::MoveOther | Act::Pin | Act::Properties | Act::OpenInExplorer | Act::Preview
            )
        {
            return self.toast("On a phone, files can be opened and copied", "", false);
        }
        if matches!(a, Act::Paste | Act::PasteInto) && dir.as_deref().is_some_and(|d| fmcore::phone::is(d) && fmcore::phone::parts(d).len() < 2) {
            return self.toast("Open the phone's storage first, then paste", "", false);
        }
        // a DVD, a mounted ISO or a write-protected card: nothing is cut, renamed, deleted, made or pasted there
        // (the menus and the toolbar do not offer it; a key press says why)
        let into_dir = matches!(a, Act::Paste | Act::NewFolder | Act::NewDocument(..) | Act::NewMenu | Act::Zip)
            || (a == Act::PasteInto && sel.len() != 1);
        let on_sel = matches!(a, Act::Cut | Act::Rename | Act::BatchRename | Act::Delete | Act::DeleteForGood | Act::MoveToMenu | Act::PasteInto);
        let ro = if into_dir { dir.as_deref().filter(|d| self.read_only_at(d)) } else if on_sel { paths.iter().map(|p| p.as_path()).find(|p| self.read_only_at(p)) } else { None };
        if let Some(p) = ro {
            let name = crate::drives::cached_name(&p.to_string_lossy()).unwrap_or_else(|| p.display().to_string());
            return self.toast_err(&format!("{name} is read-only: nothing can be changed there"));
        }
        match a {
            Act::Cleanup(crate::cleanup_page::Command::SideDrive) => self.side_act(a),
            Act::Cleanup(cmd) => self.cleanup_action(cmd, paths.first().cloned()),
            Act::Open => self.open_selection(false),
            Act::OpenNewTab => self.open_selection(true),
            Act::OpenInExplorer => {
                let dirs: Vec<PathBuf> = sel.iter().filter(|i| i.is_dir || i.kind == crate::ficons::Kind::Drive).map(|i| i.path.clone()).collect();
                let dirs = if dirs.is_empty() { dir.into_iter().collect() } else { dirs };
                for d in dirs.into_iter().take(8) {
                    if let Err(e) = fmcore::explorer::open_in_explorer(&d.display().to_string()) {
                        self.toast_err(&e);
                    }
                }
            }
            Act::Preview => self.preview_open(),
            Act::OpenLocation => {
                if let Some(p) = paths.first().cloned() {
                    self.reveal_picture(&p);
                }
            }
            Act::WhatIs => self.whatis_open(),
            Act::CopyPath => {
                let s = if paths.is_empty() { dir.map(|d| d.display().to_string()).unwrap_or_default() } else { paths.iter().map(|p| format!("\"{}\"", p.display())).collect::<Vec<_>>().join("\r\n") };
                crate::dnd::set_clipboard_text(self.hwnd, &s);
                self.toast("Path copied", "", false);
            }
            Act::Copy | Act::Cut => {
                if !paths.is_empty() && crate::dnd::set_clipboard_files(self.hwnd, &paths, a == Act::Cut) {
                    let n = paths.len();
                    // the clipboard only: the copy itself happens on Paste
                    let pl = if n == 1 { "" } else { "s" };
                    let msg = if a == Act::Cut { format!("{n} item{pl} cut: Paste moves them") } else { format!("{n} item{pl} ready to paste") };
                    self.toast(&msg, "", false);
                }
            }
            Act::Paste | Act::PasteInto => {
                let (files, cut) = crate::dnd::clipboard_files();
                // on This PC (no folder of its own) Ctrl+V goes into the one selected drive or folder, as in Explorer
                let one_dir = (sel.len() == 1 && sel[0].is_dir && lib_tile_id(&sel[0].path).is_none()).then(|| sel[0].path.clone());
                let dest = if a == Act::PasteInto { one_dir.or(dir) } else { dir.or(one_dir) };
                match dest {
                    Some(d) if self.read_only_at(&d) => {
                        let name = crate::drives::cached_name(&d.to_string_lossy()).unwrap_or_else(|| d.display().to_string());
                        self.toast_err(&format!("{name} is read-only: nothing can be changed there"));
                    }
                    Some(d) if !files.is_empty() => {
                        jobs::add(&self.jobs, if cut { jobs::Kind::Move } else { jobs::Kind::Copy }, files, d);
                    }
                    _ => self.toast("Nothing to paste", "", false),
                }
            }
            Act::Rename => {
                if sel.len() > 1 {
                    self.rename_open();
                } else if let Some(it) = sel.first() {
                    self.inline_rename(it.path.clone());
                }
            }
            Act::BatchRename => self.rename_open(),
            Act::Delete | Act::DeleteForGood => {
                // the dialog names the item (or the count); deleting for good always asks first
                let what = if sel.len() == 1 { format!("\u{201C}{}\u{201D}", sel[0].name) } else { format!("{} items", sel.len()) };
                if self.pane().loc == Loc::RecycleBin {
                    if !sel.is_empty() {
                        self.confirm = Some((format!("Delete {what} for good? This cannot be undone."), Act::DeleteForGood));
                    }
                } else if !paths.is_empty() {
                    if a == Act::DeleteForGood {
                        self.confirm = Some((format!("Delete {what} for good? This cannot be undone."), Act::DeleteForGood));
                    } else if self.ui.ask_delete {
                        self.confirm = Some((format!("Move {what} to the Recycle Bin?"), Act::Delete));
                    } else {
                        self.delete_now(paths, false);
                    }
                }
            }
            Act::Zip => {
                if paths.is_empty() {
                    return;
                }
                if sel.len() == 1 && sel[0].is_archive() {
                    return self.act(Act::ExtractTo);
                }
                // a library view has no folder of its own: the zip goes next to the first item
                let Some(d) = dir.or_else(|| paths[0].parent().map(|p| p.to_path_buf())) else { return };
                if self.read_only_at(&d) {
                    return self.toast_err("This place is read-only: nothing can be changed there");
                }
                let stem = if paths.len() == 1 { sel[0].name.rsplit_once('.').filter(|_| !sel[0].is_dir).map(|x| x.0.to_string()).unwrap_or(sel[0].name.clone()) } else { folder_title(&d) };
                let mut out = d.join(format!("{stem}.zip"));
                if out.exists() {
                    out = fmcore::ops::unique_name(&out);
                }
                self.toast("Zipping...", "", false);
                self.spawn(move || match fmcore::zip::zip(&paths, &out) {
                    Ok(p) => Msg::Toast { text: format!("Zipped to {}", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()), undo: true },
                    Err(e) => Msg::ToastErr(e),
                });
            }
            Act::ExtractTo | Act::ExtractHere => {
                // next to the archive itself: a library or a search lists files from many folders (and a library
                // view has no folder of its own, so this did nothing there)
                let Some(it) = sel.first().cloned() else { return };
                let Some(d) = it.path.parent().map(|p| p.to_path_buf()).filter(|p| !p.as_os_str().is_empty()).or(dir) else { return };
                if self.read_only_at(&d) {
                    let name = crate::drives::cached_name(&d.to_string_lossy()).unwrap_or_else(|| d.display().to_string());
                    return self.toast_err(&format!("{name} is read-only: nothing can be changed there"));
                }
                // never overwrites: a taken name gets "name (2)", and one undo removes only what this run made
                let here = a == Act::ExtractHere;
                let stem = archive_stem(&it.name);
                let password = crate::arcview::password(&it.path);
                crate::jobs::add_arc(&self.jobs, crate::jobs::Kind::Extract, crate::jobs::ArcJob { archive: it.path.clone(), sources: vec![], out: d, stem, here, select: None, strip: String::new(), password, create: None, split: None });
            }
            Act::ArcExtractSel => {
                // inside an archive: the picked items (or everything, from the background menu) into a new folder
                // next to the archive, keeping their folders below the folder shown now
                let Loc::Archive(archive, inner) = self.pane().loc.clone() else { return };
                let Some(d) = archive.parent().map(|p| p.to_path_buf()) else { return };
                if self.read_only_at(&d) {
                    return self.toast_err("The archive's folder is read-only: nothing can be extracted there");
                }
                let picked: Vec<String> = sel.iter().filter_map(|i| crate::arcview::inside_of(&archive, &i.path)).collect();
                let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let stem = archive_stem(&name);
                let password = crate::arcview::password(&archive);
                let select = (!picked.is_empty()).then_some(picked);
                crate::jobs::add_arc(&self.jobs, crate::jobs::Kind::Extract, crate::jobs::ArcJob { archive, sources: vec![], out: d, stem, here: false, select, strip: inner, password, create: None, split: None });
            }
            Act::CompressRar => {
                if !paths.is_empty()
                    && let Err(e) = fmcore::zip::winrar_add_dialog(&paths)
                {
                    self.toast_err(&e);
                }
            }
            Act::CompressDlg => {
                if paths.is_empty() {
                    return;
                }
                let Some(d) = dir.clone().or_else(|| paths[0].parent().map(|p| p.to_path_buf())) else { return };
                if self.read_only_at(&d) {
                    return self.toast_err("This place is read-only: nothing can be changed there");
                }
                let stem = if paths.len() == 1 { sel[0].name.rsplit_once('.').filter(|_| !sel[0].is_dir).map(|x| x.0.to_string()).unwrap_or(sel[0].name.clone()) } else { folder_title(&d) };
                let mut name = Field::new(&stem);
                name.caret = name.text.chars().count();
                name.anchor = 0;
                self.comp_out = None;
                self.comp = Some(crate::app::CompDlg { at: Instant::now(), srcs: paths.clone(), dir: d, name, fmt: 0, level: 2, pw: Field::default(), pw2: Field::default(), show: false, names: true, split: 0, focus: 0 });
            }
            Act::NewFolder => {
                let Some(d) = dir else { return self.toast("New items can only be made inside a folder", "", false) };
                let mut p = d.join("New folder");
                if p.exists() {
                    p = fmcore::ops::unique_name(&p);
                }
                match fmcore::ops::mkdir(&p) {
                    Ok(p) => {
                        self.pending_rename = Some(p.clone());
                        self.pane_mut().want = Some(p);
                        let (t, pi) = (self.cur, self.tab().active);
                        self.load(t, pi, true);
                    }
                    Err(e) => self.toast_err(&e),
                }
            }
            Act::NewDocument(ext, file) => {
                let Some(d) = dir else { return self.toast("New items can only be made inside a folder", "", false) };
                let created = fmcore::menu::shell_new(ext).ok_or_else(|| format!("ShellNew is no longer available for {ext}"))
                    .and_then(|entry| entry.create(&d.join(file)));
                match created {
                    Ok(p) => {
                        self.pending_rename = Some(p.clone());
                        self.pane_mut().want = Some(p);
                        let (t, pi) = (self.cur, self.tab().active);
                        self.load(t, pi, true);
                    }
                    Err(e) => self.toast_err(&e),
                }
            }
            Act::NewMenu => {
                let r = self.hits.iter().find(|h| h.1 == Hit::New).map(|h| h.0).unwrap_or(Rect::new(self.w - 140.0, TITLE_H + 8.0, 70.0, 32.0));
                self.open_drop(DropKind::New, r, 250.0);
            }
            Act::Properties => {
                let p = paths.first().cloned().or(dir);
                if let Some(p) = p {
                    let w = fmcore::util::wide(p.as_os_str());
                    unsafe {
                        let _ = windows::Win32::UI::Shell::SHObjectProperties(Some(self.hwnd), windows::Win32::UI::Shell::SHOP_FILEPATH, windows::core::PCWSTR(w.as_ptr()), None);
                    }
                }
            }
            Act::RunAsAdmin => {
                // the same shell verb "More options" ran, in wfm.exe (the UAC prompt is Windows' own)
                let ps = paths.clone();
                self.spawn(move || match crate::outproc::invoke(&ps, "runas") {
                    Ok(()) => Msg::Refresh,
                    Err(e) => Msg::ToastErr(e),
                });
            }
            Act::SelectAll => {
                let pane = self.pane_mut();
                let all: Vec<PathBuf> = pane.rows().iter().map(|i| i.path.clone()).collect();
                pane.sel = all.into_iter().collect();
            }
            Act::Terminal => {
                let d = if sel.len() == 1 && sel[0].is_dir { Some(sel[0].path.clone()) } else { dir };
                if let Some(d) = d {
                    let ok = std::process::Command::new("wt.exe").arg("-d").arg(&d).spawn().is_ok();
                    if !ok {
                        let _ = std::process::Command::new("powershell.exe").current_dir(&d).spawn();
                    }
                }
            }
            Act::AddToLibMenu => {
                let r = Rect::new(self.mx, self.my, 1.0, 1.0);
                self.open_drop(DropKind::AddToLib, r, 240.0);
            }
            Act::LibExclude => {
                let dirs: Vec<PathBuf> = sel.iter().filter(|i| i.is_dir).map(|i| i.path.clone()).collect();
                self.lib_exclude(dirs);
            }
            Act::CopyToMenu | Act::MoveToMenu => {
                let r = Rect::new(self.mx, self.my, 1.0, 1.0);
                self.open_drop(if a == Act::CopyToMenu { DropKind::CopyTo } else { DropKind::MoveTo }, r, 260.0);
            }
            Act::CopyOther | Act::MoveOther => {
                let tab = self.tab();
                if !tab.split() || paths.is_empty() {
                    return;
                }
                let other = 1 - tab.active;
                if let Some(d) = tab.panes[other].dir() {
                    jobs::add(&self.jobs, if a == Act::MoveOther { jobs::Kind::Move } else { jobs::Kind::Copy }, paths, d);
                }
            }
            Act::Split => self.toggle_split(),
            Act::Settings => self.open_settings(),
            Act::Undo => self.undo(),
            Act::CreateShortcut => {
                let Some(it) = sel.first().cloned() else { return };
                match fmcore::startmenu::create_shortcut_next_to(&it.path) {
                    Ok(lnk) => {
                        let place = lnk.parent().map(folder_title).unwrap_or_default();
                        self.toast(&format!("Shortcut made in {place}: "), &lnk.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), true);
                        if dir.as_deref().is_some_and(|d| lnk.parent().is_some_and(|p| fmcore::util::path_eq(p, d))) {
                            self.pane_mut().want = Some(lnk);
                            let (t, pi) = (self.cur, self.tab().active);
                            self.load(t, pi, true);
                        }
                    }
                    Err(e) => self.toast_err(&e),
                }
            }
            Act::StartMenu => {
                let Some(it) = sel.first().cloned() else { return };
                let name = fmcore::startmenu::entry_name(&it.path);
                if let Some(lnk) = fmcore::startmenu::find(&it.path) {
                    // off Start's pinned grid first (while the shortcut is still there), then the shortcut itself
                    let target = it.path.clone();
                    self.spawn(move || {
                        let _ = crate::outproc::invoke(&[lnk], "unpinfromstartscreen");
                        match fmcore::startmenu::remove(&target) {
                            Ok(_) => Msg::Toast { text: format!("Removed from the Start menu: {name}"), undo: false },
                            Err(e) => Msg::ToastErr(e),
                        }
                    });
                } else {
                    match fmcore::startmenu::add(&it.path) {
                        Ok(lnk) => {
                            self.toast("Added to the Start menu (All apps and search): ", &name, true);
                            // and to Start's pinned grid where Windows allows it (best effort, out of process)
                            std::thread::spawn(move || {
                                let _ = crate::outproc::invoke(&[lnk], "pintostartscreen");
                            });
                        }
                        Err(e) => self.toast_err(&e),
                    }
                }
            }
            Act::Pin => {
                let p = if sel.len() == 1 && sel[0].is_dir { Some(sel[0].path.clone()) } else { dir };
                if let Some(p) = p {
                    let pinned = fmcore::pins::pins().iter().any(|x| fmcore::util::path_eq(Path::new(&x.path), &p));
                    let r = if pinned { fmcore::pins::unpin(&p.to_string_lossy()) } else { fmcore::pins::pin(&p, None) };
                    match r {
                        Ok(_) => {
                            self.build_side();
                            refresh_jump_list();
                            self.toast(if pinned { "Removed from the sidebar: " } else { "Pinned: " }, &folder_title(&p), false);
                        }
                        Err(e) => self.toast_err(&e),
                    }
                }
            }
            Act::Restore => {
                let recs: Vec<fmcore::recycle::Recycled> = sel.iter().filter_map(|i| i.recycled.and_then(|k| self.recycle.get(k).cloned())).collect();
                let n = recs.len();
                let mut err = None;
                for r in recs {
                    if let Err(e) = fmcore::recycle::restore(&r) {
                        err = Some(e);
                    }
                }
                match err {
                    Some(e) => self.toast_err(&e),
                    None => self.toast(&format!("Restored {n} item{}", if n == 1 { "" } else { "s" }), "", false),
                }
                self.refresh_all();
            }
            Act::ViewMenu => {
                let r = self.hits.iter().find(|h| h.1 == Hit::ViewBtn).map(|h| h.0).unwrap_or(Rect::new(self.w - 60.0, TITLE_H + 8.0, 53.0, 32.0));
                self.open_drop(DropKind::View, r, 220.0);
            }
            Act::SortMenu => {
                let r = Rect::new(self.mx, self.my, 1.0, 1.0);
                self.open_drop(DropKind::Sort, r, 200.0);
            }
            Act::Transfers => self.xfer_open = !self.xfer_open,
            Act::DetailsPane => {
                self.dp_commit();
                self.look.details = !self.look.details;
                self.save_look();
            }
            Act::Share => {
                // Windows' own Share sheet (the shell's verb, run in wfm.exe like the other shell entries)
                let files: Vec<PathBuf> = sel.iter().filter(|i| !i.is_dir).map(|i| i.path.clone()).collect();
                if !files.is_empty() {
                    self.spawn(move || match crate::outproc::invoke(&files, "Windows.ModernShare") {
                        Ok(()) => Msg::Refresh,
                        Err(e) => Msg::ToastErr(e),
                    });
                }
            }
            Act::Palette => self.palette_open(""),
            Act::Refresh => {
                self.refresh_all();
                // F5 reads the drives again too (This PC's free space, a drive Windows did not announce)
                self.refresh_drives();
                if self.assoc_changed() {
                    self.refresh_type_icons();
                }
            }
            Act::ToggleHidden => {
                self.ui.hidden = !self.ui.hidden;
                self.save_ui();
                self.refresh_all();
            }
            Act::OpenWith => {
                if let Some(it) = sel.first().cloned().filter(|i| !i.is_dir) {
                    let p = it.path.clone();
                    let ext = it.ext();
                    self.spawn(move || Msg::OpenWith { path: p, apps: fmcore::shell::open_with_list(&ext, false).unwrap_or_default() });
                }
            }
            Act::Bde(n) => {
                if let Some(it) = sel.first() {
                    let p = it.path.clone();
                    self.bde_act(&p, n);
                }
            }
            Act::Eject => {
                if let Some(it) = sel.first() {
                    let root = it.path.clone();
                    self.eject_drive(&root);
                }
            }
            Act::FormatDrive => {
                if let Some(it) = sel.first() {
                    let root = it.path.clone();
                    self.format_drive(&root);
                }
            }
            Act::ColToggle(cid) => {
                if let Some(col) = crate::cols::ColId::from_u8(cid)
                    && col != crate::cols::ColId::Name
                {
                    let prof = self.lib_profile_of(self.tab().active);
                    let mut list = self.look.active_cols(prof);
                    if let Some(i) = list.iter().position(|c| *c == col) {
                        list.remove(i);
                    } else {
                        list.push(col);
                    }
                    self.col_set(prof, list);
                }
            }
            Act::ColFitOne(cid) => {
                if let Some(col) = crate::cols::ColId::from_u8(cid) {
                    let p = self.tab().active;
                    self.col_fit(p, vec![col]);
                }
            }
            Act::ColFitAll => {
                let p = self.tab().active;
                let cols = self.pane_cols(p);
                self.col_fit(p, cols);
            }
            Act::ColReset => self.col_reset(),
            Act::ColMore => {
                let p = self.tab().active;
                let prof = self.lib_profile_of(p);
                let active = self.look.active_cols(prof);
                self.close_popups();
                self.col_chooser = Some(crate::cols::ColChooser::open(prof, &active));
            }
            Act::EmptyBin => {
                self.confirm = Some(("Empty the Recycle Bin? Everything in it is deleted for good.".into(), Act::EmptyBin));
            }
            Act::TabNew | Act::TabClose | Act::TabCloseOthers | Act::TabCloseRight | Act::TabDuplicate => self.tab_act(a),
            Act::SideOpen | Act::SideNewTab | Act::SideUnpin | Act::SideEject | Act::SideFormatDrive | Act::SideBde(_) | Act::SideCopyPath | Act::SideProps | Act::SideEmptyBin | Act::LibEdit | Act::LibRemove | Act::LibHide => self.side_act(a),
            Act::EditUndo | Act::EditCut | Act::EditCopy | Act::EditPaste | Act::EditDelete | Act::EditSelectAll => self.edit_act(a),
            Act::MoreMenu | Act::None => {}
        }
        self.invalidate();
    }

    /// The tab menu: new, duplicate, close, close the others, close the ones to the right.
    pub fn tab_menu(&mut self, i: usize, x: f32, y: f32) {
        self.menu_gen += 1;
        self.menu_tab = Some(i);
        let n = self.tabs.len();
        let mut items = vec![MItem::new("New tab", 0xE710, Act::TabNew).keys("Ctrl+T"), MItem::new("Duplicate tab", 0xE8C8, Act::TabDuplicate)];
        items.push(MItem::new("Close tab", 0xE711, Act::TabClose).keys("Ctrl+W").sep());
        let mut o = MItem::new("Close other tabs", 0xE711, Act::TabCloseOthers);
        o.enabled = n > 1;
        items.push(o);
        let mut r = MItem::new("Close tabs to the right", 0xE711, Act::TabCloseRight);
        r.enabled = i + 1 < n;
        items.push(r);
        self.menu = Some(CtxMenu { x, y, items, paths: vec![], bg: true, seq: self.menu_gen, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
    }

    fn tab_act(&mut self, a: Act) {
        let i = self.menu_tab.take().unwrap_or(self.cur).min(self.tabs.len().saturating_sub(1));
        match a {
            Act::TabNew => {
                self.new_tab(Loc::ThisPc); // a new tab starts at This PC (Sajjad, 2026-11-19)
            }
            Act::TabDuplicate => {
                let loc = self.tabs[i].pane().loc.clone();
                if loc == Loc::Cleanup {
                    self.select_tab(i);
                    return;
                }
                let view = self.tabs[i].view;
                self.new_tab(loc);
                // the copy sits right after its tab and keeps its view
                let t = self.tabs.pop().unwrap();
                let at = (i + 1).min(self.tabs.len());
                self.tabs.insert(at, t);
                self.tabs[at].view = view;
                self.select_tab(at);
            }
            Act::TabClose => self.close_tab(i),
            Act::TabCloseOthers => {
                if self.cleanup.moving() && self.tabs[i].pane().loc != Loc::Cleanup {
                    return;
                }
                let keep = self.tabs.remove(i);
                self.tabs = vec![keep];
                self.select_tab(0);
                self.whatis = None;
                self.cleanup_tabs_changed();
            }
            Act::TabCloseRight => {
                if self.cleanup.moving() && self.tabs[i + 1..].iter().any(|t| t.pane().loc == Loc::Cleanup) {
                    return;
                }
                self.tabs.truncate(i + 1);
                self.select_tab(self.cur.min(i));
                self.whatis = None;
                self.cleanup_tabs_changed();
            }
            _ => {}
        }
    }

    /// The sidebar menu of one item: open (here / new tab), unpin (own pins), eject (removable drives), copy path,
    /// properties; Empty Recycle Bin on the bin.
    pub fn side_menu(&mut self, i: usize, x: f32, y: f32) {
        let side_n = self.side.len();
        let loc = if i < side_n {
            self.side[i].3.clone()
        } else if i < side_n + self.drives.len() {
            Loc::Folder(PathBuf::from(&self.drives[i - side_n].root))
        } else if let Some(r) = self.recent.get(i - side_n - self.drives.len()) {
            Loc::Folder(PathBuf::from(&r.target))
        } else if let Some(p) = self.frequent.get(i - side_n - self.drives.len() - self.recent.len()) {
            Loc::Folder(p.clone())
        } else {
            return;
        };
        self.menu_gen += 1;
        let mut items = vec![];
        let mut o = MItem::new("Open", 0xE8E5, Act::SideOpen);
        o.bold = true;
        items.push(o);
        items.push(MItem::new("Open in new tab", 0xE8A7, Act::SideNewTab));
        match &loc {
            Loc::RecycleBin => {
                let mut e = MItem::new("Empty Recycle Bin", 0xE74D, Act::SideEmptyBin).sep();
                e.enabled = !self.recycle.is_empty() || self.pane().loc != Loc::RecycleBin;
                items.push(e);
            }
            Loc::Folder(p) if fmcore::phone::is(p) => {}
            Loc::Folder(p) => {
                let is_drive = i >= side_n && i < side_n + self.drives.len();
                if is_drive {
                    // mounted ISO / VHD, USB stick or disk, DVD, card: Eject, as in Explorer (never internal disks)
                    if !self.eject_kind_of(p).is_empty() {
                        let mut e = MItem::new("Eject", 0xF847, Act::SideEject).sep();
                        e.enabled = !self.is_ejecting(p);
                        items.push(e);
                    }
                    if self.can_format_drive(p) {
                        items.push(MItem::new("Format", 0xEDA2, Act::SideFormatDrive).sep());
                    }
                } else if i < side_n && fmcore::pins::pins().iter().any(|x| fmcore::util::path_eq(Path::new(&x.path), p)) {
                    items.push(MItem::new("Unpin from sidebar", 0xE77A, Act::SideUnpin).sep());
                }
                items.push(MItem::new("Copy path", 0xE71B, Act::SideCopyPath).sep());
                if is_drive {
                    items.extend(self.bde_items(p, true));
                }
                if is_drive && !self.is_disc(p) {
                    items.push(MItem::new("Clean up", crate::cleanup_page::BROOM, Act::Cleanup(crate::cleanup_page::Command::SideDrive)).sep());
                }
                let mut props = MItem::new("Properties", 0xE946, Act::SideProps);
                props.sep = is_drive;
                items.push(props);
            }
            _ => {}
        }
        self.menu_side = Some(loc);
        self.menu = Some(CtxMenu { x, y, items, paths: vec![], bg: true, seq: self.menu_gen, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
    }

    fn side_act(&mut self, a: Act) {
        let Some(loc) = self.menu_side.take() else { return };
        let path = loc.path().map(|p| p.to_path_buf());
        match a {
            Act::SideOpen => {
                if !path.as_deref().is_some_and(|p| self.unlock_instead(p)) {
                    self.go(loc);
                }
            }
            Act::Cleanup(cmd) => self.cleanup_action(cmd, path),
            Act::SideNewTab => self.new_tab(loc),
            Act::SideEmptyBin => self.confirm = Some(("Empty the Recycle Bin? Everything in it is deleted for good.".into(), Act::EmptyBin)),
            Act::LibEdit => {
                if let Loc::Lib(id, _) = loc {
                    self.lib_edit_open(Some(id));
                }
            }
            Act::LibRemove => {
                if let Loc::Lib(id, _) = loc {
                    self.lib_remove_ask(id);
                }
            }
            Act::LibHide => {
                if let Loc::Lib(id, _) = loc {
                    self.lib_set_hidden(&id, true);
                }
            }
            Act::SideUnpin => {
                if let Some(p) = path {
                    match fmcore::pins::unpin(&p.to_string_lossy()) {
                        Ok(_) => {
                            self.build_side();
                            refresh_jump_list();
                            self.toast("Removed from the sidebar: ", &folder_title(&p), false);
                        }
                        Err(e) => self.toast_err(&e),
                    }
                }
            }
            Act::SideEject => {
                if let Some(p) = path {
                    self.eject_drive(&p);
                }
            }
            Act::SideFormatDrive => {
                if let Some(p) = path {
                    self.format_drive(&p);
                }
            }
            Act::SideBde(n) => {
                if let Some(p) = path {
                    self.bde_act(&p, n);
                }
            }
            Act::SideCopyPath => {
                if let Some(p) = path {
                    crate::dnd::set_clipboard_text(self.hwnd, &p.display().to_string());
                    self.toast("Path copied", "", false);
                }
            }
            Act::SideProps => {
                if let Some(p) = path {
                    let w = fmcore::util::wide(p.as_os_str());
                    unsafe {
                        let _ = windows::Win32::UI::Shell::SHObjectProperties(Some(self.hwnd), windows::Win32::UI::Shell::SHOP_FILEPATH, windows::core::PCWSTR(w.as_ptr()), None);
                    }
                }
            }
            _ => {}
        }
    }

    fn delete_now(&mut self, paths: Vec<PathBuf>, permanent: bool) {
        let n = paths.len();
        // the item after the deleted ones gets the selection (keyboard flow goes on)
        let next = {
            let pane = self.pane();
            let rows = pane.rows();
            let last = rows.iter().rposition(|r| pane.sel.contains(&r.path));
            last.and_then(|l| rows[l + 1..].iter().find(|r| !pane.sel.contains(&r.path)).or_else(|| rows[..l].iter().rev().find(|r| !pane.sel.contains(&r.path)))).map(|r| r.path.clone())
        };
        self.pane_mut().want = next;
        self.spawn(move || match fmcore::ops::delete(&paths, permanent) {
            Ok(_) => Msg::Toast { text: format!("{} {n} item{}", if permanent { "Deleted" } else { "Moved to the Recycle Bin:" }, if n == 1 { "" } else { "s" }), undo: !permanent },
            Err(e) => Msg::ToastErr(e),
        });
        if permanent {
            // free space comes back (This PC's bars)
            self.drives_changed();
        }
    }

    fn empty_bin(&mut self) {
        match fmcore::recycle::empty_all() {
            Ok(()) => self.toast("The Recycle Bin is empty", "", false),
            Err(e) => self.toast_err(&e),
        }
        self.refresh_all();
        self.drives_changed();
        self.refresh_bin();
    }

    fn purge_selected(&mut self) {
        let recs: Vec<fmcore::recycle::Recycled> = self.sel_items().iter().filter_map(|i| i.recycled.and_then(|k| self.recycle.get(k).cloned())).collect();
        let mut failed = None;
        for r in &recs {
            if let Err(e) = fmcore::recycle::purge(r) {
                failed = Some(e);
            }
        }
        match failed {
            Some(e) => self.toast_err(&e),
            None => self.toast(&format!("Deleted {} item{} for good", recs.len(), if recs.len() == 1 { "" } else { "s" }), "", false),
        }
        self.refresh_all();
        self.drives_changed();
    }

    pub fn undo(&mut self) {
        self.spawn(|| match fmcore::journal::undo_last() {
            Ok(op) => {
                let n = op.created.len().max(op.moved.len()).max(op.recycled.len()).max(1);
                let what = match op.kind.as_str() {
                    "rename" | "batch-rename" => "rename",
                    "delete" | "trash" => "delete",
                    "mkdir" | "new-file" => "new item",
                    k => k,
                };
                Msg::Toast { text: format!("Undone: {what} of {n} item{}", if n == 1 { "" } else { "s" }), undo: false }
            }
            Err(e) => Msg::ToastErr(e),
        });
        self.toast = None;
        self.timer(T_RELIST, 400);
    }

    pub fn save_ui(&self) {
        let mut cfg = fmcore::pins::config();
        cfg["ui"] = json!({"theme": self.look.theme, "folder_sizes": self.ui.sizes, "extensions": self.ui.ext, "hidden": self.ui.hidden, "ask_delete": self.ui.ask_delete, "scope_pc": self.ui.scope_pc, "picture_viewer": self.ui.viewer});
        let _ = fmcore::pins::save_config(&cfg);
        crate::viewer::sync(self);
    }

    /// The default-app button on an "Open with" row: Windows' own dialog, where "Always" makes the Windows default
    /// (Windows lets no app set it silently; the choice stays Windows' only one).
    fn pin_default(&mut self, i: usize) {
        let Some(it) = self.sub.as_ref().and_then(|s| s.items.get(i)).cloned() else { return };
        if it.pin.is_none() {
            return;
        }
        let Some(path) = self.menu.as_ref().and_then(|m| m.paths.first().cloned()) else { return };
        self.retire_menu();
        self.assoc_stale = true;
        if let Err(e) = fmcore::shell::open_with_dialog(&path, self.hwnd.0 as isize) {
            self.toast_err(&e);
        }
    }

    /// Rebuild an open "Open with" submenu (the Default mark moved).
    fn refresh_open_with(&mut self) {
        if let Some(m) = self.menu.as_ref() {
            let items = open_with_items(m);
            if let Some(s) = self.sub.as_mut()
                && s.kind == DropKind::OpenWith
            {
                s.items = items;
            }
        }
    }

    fn open_settings(&mut self) {
        if let Some(i) = self.tabs.iter().position(|t| t.pane().loc == Loc::Settings) {
            self.select_tab(i);
        } else {
            self.new_tab(Loc::Settings);
        }
        self.refresh_ai_flags();
    }

    pub fn toggle_split(&mut self) {
        let tab = self.tab_mut();
        if tab.split() {
            let keep = tab.active;
            let p = tab.panes.remove(keep);
            tab.panes = vec![p];
            tab.active = 0;
        } else {
            let loc = tab.pane().loc.clone();
            let loc = if loc == Loc::Settings { known("Downloads").map(Loc::Folder).unwrap_or(Loc::ThisPc) } else { loc };
            tab.panes.push(Pane::new(loc));
            tab.active = 1;
            tab.split_at = Instant::now();
            let t = self.cur;
            self.load(t, 1, false);
        }
        self.whatis = None;
        self.anim();
    }

    // ------------------------------------------------------------------ selection
    pub fn select_row(&mut self, p: usize, i: usize, ctrl: bool, shift: bool) {
        let tab = self.tab_mut();
        tab.active = p;
        let pane = &mut tab.panes[p];
        let Some(path) = pane.rows().get(i).map(|x| x.path.clone()) else { return };
        if shift {
            let a = pane.anchor.unwrap_or(i);
            let (lo, hi) = (a.min(i), a.max(i));
            if !ctrl {
                pane.sel.clear();
            }
            let paths: Vec<PathBuf> = pane.rows()[lo..=hi].iter().map(|x| x.path.clone()).collect();
            pane.sel.extend(paths);
        } else if ctrl {
            if !pane.sel.remove(&path) {
                pane.sel.insert(path);
            }
            pane.anchor = Some(i);
        } else {
            pane.sel.clear();
            pane.sel.insert(path);
            pane.anchor = Some(i);
        }
        pane.focus = Some(i);
        if let Some(w) = self.whatis.as_ref()
            && w.item.path != self.pane().rows()[i].path
            && self.pane().sel.len() == 1
        {
            self.whatis_open();
        }
    }

    fn move_focus(&mut self, d: i32, shift: bool, ctrl: bool) {
        let (t, p) = (self.cur, self.tab().active);
        let grid = self.tab().view == View::Grid && !self.pane().searching();
        let cols = if grid { paint::grid_cols(pane_geoms(self, t)[p].list, self.look.grid, self.look.grid_gap) as i32 } else { 1 };
        // PageUp / PageDown: the rows on screen less one (the last one stays in view), as in Explorer
        let page = {
            let (_, h, view_h) = paint::row_geom(self, t, p, 0);
            if h > 1.0 { (((view_h / h).floor() as i32 - 1).max(1)) * cols } else { 10 }
        };
        let pane = self.pane_mut();
        let n = pane.rows().len() as i32;
        if n == 0 {
            return;
        }
        let step = match d {
            100 => -n,
            200 => n,
            300 => -page,
            400 => page,
            -2 => -cols,
            2 => cols,
            x => x,
        };
        let cur = pane.focus.map(|f| f as i32).unwrap_or(-1);
        let next = if cur < 0 { 0 } else { (cur + step).clamp(0, n - 1) } as usize;
        pane.kb = true;
        if ctrl && !shift {
            pane.focus = Some(next);
        } else {
            self.select_row(p, next, false, shift);
        }
        self.scroll_to(t, p, next);
    }

    // ------------------------------------------------------------------ mouse
    pub fn mouse_move(&mut self, x: f32, y: f32, down: bool) {
        self.mx = x;
        self.my = y;
        if let Some(k) = self.qs_drag {
            if k == crate::quick::Q_RECENT {
                self.recent_at(x);
            } else {
                self.slider_at(k, x);
            }
            return;
        }
        // a press on a sidebar row or header: past the drag distance it moves (no hover changes meanwhile)
        if self.sb.drag.is_some() {
            if down {
                self.side_drag_move(x, y);
                return;
            }
            // the button came up somewhere we did not hear of: the block goes back
            self.side_cancel();
        }
        if let Some((x0, w0)) = self.side_drag {
            self.look.side_w = (w0 + x - x0).clamp(crate::look::SIDE_MIN, crate::look::SIDE_MAX);
            self.invalidate();
            return;
        }
        if self.col_pointer(x, down) {
            return;
        }
        if let Some((p, x0, hs0)) = self.hscroll_drag {
            let t = self.cur;
            let g = pane_geoms(self, t)[p];
            let rr = Rect::new(g.list.x + 6.0, g.list.y, g.list.w - 12.0, 32.0);
            let hl = crate::paint::col_layout(self, p, rr, self.look.icon());
            if hl.max_hscroll > 0.5 {
                let track_w = (g.list.w - 20.0).max(1.0);
                let tw = (track_w * rr.w / hl.total_w).max(36.0).min(track_w);
                let nh = (hs0 + (x - x0) * hl.max_hscroll / (track_w - tw).max(1.0)).clamp(0.0, hl.max_hscroll);
                self.tabs[t].panes[p].hscroll = nh;
            }
            self.invalidate();
            return;
        }
        if down && self.pressed == Hit::Set(53) {
            self.pick_at(x, y);
            return;
        }
        // a press that began in a text box selects text until the button comes up
        if self.text_drag.is_some() {
            if down {
                self.field_drag(x);
                return;
            }
            self.field_drag_end();
        }
        if self.marquee.is_some() {
            if let Some(m) = self.marquee.as_mut() {
                m.x1 = x;
                m.y1 = y;
            }
            self.marquee_update();
            self.marquee_edge();
            self.invalidate();
            return;
        }
        if down
            && self.press_ws
            && let Some((x0, y0, p, _)) = self.press
            && ((x - x0).abs() > 4.0 || (y - y0).abs() > 4.0)
        {
            self.marquee_start(p, x0, y0);
            self.mouse_move(x, y, down);
            return;
        }
        if let Some((p, y0, s0)) = self.drag_scroll {
            let t = self.cur;
            let g = pane_geoms(self, t)[p];
            let ch = content_h(self, t, p);
            let th = (g.list.h * g.list.h / ch).max(30.0);
            let pane = &mut self.tabs[t].panes[p];
            pane.scroll = (s0 + (y - y0) * (ch - g.list.h) / (g.list.h - th).max(1.0)).max(0.0);
            self.invalidate();
            return;
        }
        // a test drag (`wfm gui drag`) in progress: the same drop logic as a real drag, inside this window
        if down && self.drag_in.as_ref().map(|d| d.internal).unwrap_or(false) {
            let keys = self.test_keys();
            self.drag_move(x, y, keys, 3);
            return;
        }
        // the drag starts after the system's drag distance (4 px by default), as in Explorer
        let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDRAG).max(2) as f32 / self.scale(), GetSystemMetrics(SM_CYDRAG).max(2) as f32 / self.scale()) };
        if down
            && !self.press_ws
            && let Some((x0, y0, p, i)) = self.press
            && ((x - x0).abs() > dx || (y - y0).abs() > dy)
        {
            self.press = None;
            self.slow_click = None;
            self.press_collapse = false;
            let pane = &self.tab().panes[p];
            let it = pane.rows().get(i).cloned();
            if let Some(it) = it {
                let paths = if pane.sel.contains(&it.path) { pane.selected_paths() } else { vec![it.path.clone()] };
                if !paths.is_empty() && it.recycled.is_none() && !it.path.to_string_lossy().starts_with("::") {
                    self.tip = None;
                    if self.synthetic {
                        // no OLE for a test: it would follow the real mouse button and cursor
                        self.dragging_out = true;
                        self.drag_in = Some(DragIn { paths, x, y, target: None, dest: None, effect: 0, image: false, hl: Hit::None, hl_at: Instant::now(), internal: true });
                        let keys = self.test_keys();
                        self.drag_move(x, y, keys, 3);
                        return;
                    }
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.pressed = Hit::None;
                    self.press_f.only(None);
                    self.dragging_out = true;
                    let _ = crate::dnd::drag_out(self.hwnd, &paths);
                    self.dragging_out = false;
                    self.drag_in = None;
                    self.pressed = Hit::None;
                    self.press_f.only(None);
                    self.drop_f.only(None);
                    self.anim();
                    self.timer(T_RELIST, 300);
                }
            }
            return;
        }
        if self.nc_hover != Hit::None {
            self.nc_hover = Hit::None;
            self.nc_hover_changed();
        }
        let h = self.hit_at(x, y);
        if h != self.hover {
            self.set_hover(h);
            // submenus open on hover
            if let Hit::MenuItem(i) = h
                && let Some(m) = &self.menu
                && m.items.get(i).map(|it| it.sub).unwrap_or(false)
            {
                self.open_sub(i);
            } else if let Hit::MenuItem(_) = h
                && let Some(d) = self.sub.take()
            {
                self.drop_out = Some((d, true, Instant::now()));
            }
            if let Some(t) = self.toast.as_mut() {
                t.hover = matches!(h, Hit::Toast(_)) || matches!(h, Hit::Block) && t.hover;
            }
            // (a test's synthetic mouse is not over the window: no leave tracking, or it would end the hover at once)
            if !self.synthetic {
                unsafe {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            self.invalidate();
        }
    }

    pub fn mouse_up(&mut self, x: f32, y: f32) {
        self.side_release(x, y);
        self.hscroll_drag = None;
        if self.side_drag.take().is_some() {
            self.save_look();
        }
        self.col_release();
        if let Some(k) = std::mem::take(&mut self.qs_drag) {
            if k == crate::quick::Q_RECENT {
                self.look_changed();
                self.recent_reload();
            } else {
                self.grid_size_done();
            }
            self.invalidate();
        }
        self.field_drag_end();
        // a test drag ends: drop here (OLE does this for a real drag)
        if self.drag_in.as_ref().map(|d| d.internal).unwrap_or(false) {
            let keys = self.test_keys();
            self.drag_drop(x, y, keys, 3);
            self.dragging_out = false;
        }
        // a slow second click on the selected item's name, released where it was pressed: rename once the
        // double-click time has passed without a second click (a real double-click opens instead)
        if let Some((path, x0, y0)) = self.slow_click.take()
            && self.press.is_some()
            && (x - x0).abs() <= 3.0
            && (y - y0).abs() <= 3.0
        {
            self.rename_due = Some(path);
            self.timer(T_RENAME, unsafe { GetDoubleClickTime() } + 20);
        }
        // a click (no drag) on one item of several selected leaves only that item selected (Explorer)
        if std::mem::take(&mut self.press_collapse)
            && !self.press_ws
            && let Some((_, _, p, i)) = self.press
        {
            self.select_row(p, i, false, false);
        }
        if self.marquee.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_MARQ);
            }
        } else if self.press_ws
            && let Some((_, _, p, i)) = self.press
            && i != usize::MAX
        {
            // a click (no drag) on the empty part of a row selects that row
            let (c, sh) = self.key_mods();
            self.select_row(p, i, c, sh);
        }
        self.press_ws = false;
        self.press = None;
        self.drag_scroll = None;
        self.pressed = Hit::None;
        self.press_f.only(None);
        self.anim();
        self.invalidate();
    }

    // ------------------------------------------------------------------ rubber-band selection
    fn marquee_start(&mut self, p: usize, x0: f32, y0: f32) {
        let t = self.cur;
        let g = pane_geoms(self, t)[p];
        let (c, sh) = self.key_mods();
        let pane = &mut self.tabs[t].panes[p];
        let base = if c || sh { pane.sel.clone() } else { Default::default() };
        if !(c || sh) {
            pane.sel.clear();
        }
        pane.kb = false;
        let scroll = pane.scroll;
        self.marquee = Some(Marquee { pane: p, x0, y0: y0 - g.list.y + scroll, x1: x0, y1: y0, base, ctrl: c, shift: sh });
        self.press = None;
        self.press_ws = false;
        self.close_popups();
    }

    /// Select what the rectangle touches: Ctrl toggles against the old selection, Shift adds to it.
    fn marquee_update(&mut self) {
        let Some(m) = self.marquee.as_ref() else { return };
        let (p, t) = (m.pane, self.cur);
        if p >= self.tabs[t].panes.len() {
            return;
        }
        let g = pane_geoms(self, t)[p];
        let scroll = self.tabs[t].panes[p].scroll;
        let (ax, ay, bx, by) = (m.x0, m.y0, m.x1, m.y1 - g.list.y + scroll);
        let r = Rect::new(ax.min(bx), ay.min(by), (ax - bx).abs().max(1.0), (ay - by).abs().max(1.0));
        let n = self.tabs[t].panes[p].rows().len();
        let mut touched = vec![];
        for i in 0..n {
            let ir = crate::paint::item_rect(self, t, p, i);
            if ir.intersects(&r) {
                touched.push(i);
            }
        }
        let (base, ctrl) = (m.base.clone(), m.ctrl);
        let pane = &mut self.tabs[t].panes[p];
        let paths: Vec<PathBuf> = touched.iter().filter_map(|i| pane.rows().get(*i).map(|x| x.path.clone())).collect();
        let mut sel = base.clone();
        for path in paths {
            if ctrl && base.contains(&path) {
                sel.remove(&path);
            } else {
                sel.insert(path);
            }
        }
        pane.sel = sel;
        if let Some(&f) = touched.last() {
            pane.focus = Some(f);
            if pane.anchor.is_none() || !m.shift {
                pane.anchor = touched.first().copied();
            }
        }
    }

    /// Auto-scroll while the pointer is near or past the top / bottom of the list.
    fn marquee_edge(&mut self) {
        let Some(m) = self.marquee.as_ref() else { return };
        let g = pane_geoms(self, self.cur)[m.pane];
        let near = m.y1 < g.list.y + 24.0 || m.y1 > g.list.b() - 24.0;
        if near {
            self.timer(T_MARQ, 16);
        } else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_MARQ);
            }
        }
    }

    fn marquee_tick(&mut self) {
        let Some(m) = self.marquee.as_ref() else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_MARQ);
            }
            return;
        };
        let (p, t) = (m.pane, self.cur);
        let g = pane_geoms(self, t)[p];
        let y = m.y1;
        // speed grows with the distance past the edge band
        let v = if y < g.list.y + 24.0 { -((g.list.y + 24.0 - y) * 0.6).clamp(2.0, 40.0) } else if y > g.list.b() - 24.0 { ((y - g.list.b() + 24.0) * 0.6).clamp(2.0, 40.0) } else { 0.0 };
        if v == 0.0 {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_MARQ);
            }
            return;
        }
        let max = (content_h(self, t, p) - g.list.h).max(0.0);
        let pane = &mut self.tabs[t].panes[p];
        pane.scroll = (pane.scroll + v).clamp(0.0, max);
        pane.sf.set(pane.scroll);
        pane.sf_written = pane.scroll;
        self.marquee_update();
        self.invalidate();
    }

    pub fn middle_click(&mut self, x: f32, y: f32) {
        match self.hit_at(x, y) {
            Hit::Tab(i) | Hit::TabClose(i) => self.close_tab(i),
            Hit::Row(p, i) => {
                if let Some(it) = self.tab().panes[p].rows().get(i).cloned()
                    && it.is_dir
                {
                    self.new_tab(Loc::Folder(it.path));
                }
            }
            _ => {}
        }
        self.invalidate();
    }

    /// Move a too-long tab strip by `dx` pixels (arrows, wheel over the tabs).
    pub fn scroll_tabs(&mut self, dx: f32) {
        self.tab_scroll = (self.tab_scroll + dx).clamp(0.0, self.tab_max);
        self.invalidate();
    }

    pub fn hwheel(&mut self, x: f32, y: f32, d: f32) {
        self.tip = None;
        if self.menu.is_some() || self.drop.is_some() || self.col_chooser.is_some() || self.lib_edit.is_some() {
            return;
        }
        let t = self.cur;
        if self.tabs[t].view != View::Details {
            return;
        }
        let geoms = pane_geoms(self, t);
        for (p, g) in geoms.iter().enumerate() {
            if g.all.has(x, y) {
                let rr = Rect::new(g.list.x + 6.0, g.list.y, g.list.w - 12.0, 32.0);
                let hl = crate::paint::col_layout(self, p, rr, self.look.icon());
                if hl.max_hscroll > 0.5 {
                    self.tabs[t].panes[p].hscroll = (hl.hscroll + d / 120.0 * 96.0).clamp(0.0, hl.max_hscroll);
                    self.invalidate();
                }
                break;
            }
        }
    }

    pub fn wheel(&mut self, x: f32, y: f32, d: f32) {
        self.tip = None;
        if let Some(cc) = self.col_chooser.as_mut() {
            let step: i32 = if d > 0.0 { -2 } else { 2 };
            cc.scroll = (cc.scroll as i32 + step).max(0) as usize;
            self.invalidate();
            return;
        }
        // Shift+Wheel scrolls Details columns horizontally
        let (_, shift, _) = mods();
        if shift && self.menu.is_none() && self.drop.is_none() && self.tab().view == View::Details {
            self.hwheel(x, y, -d);
            return;
        }
        // the library editor is modal: the wheel moves its folder list, nothing behind it
        if self.menu.is_none() && self.lib_wheel(x, y, d) {
            return;
        }
        // the wheel over a tab strip that does not fit moves the tabs
        if self.tab_max > 0.0 && self.tab_strip.has(x, y) && self.menu.is_none() && self.drop.is_none() {
            self.scroll_tabs(-d / 120.0 * 72.0);
            return;
        }
        // the icon rail scrolls on a short window
        // the sidebar (expanded, rail or overlay) scrolls with momentum when it is taller than the window
        if self.side_area.has(x, y) && self.rail_max > 0.0 && self.menu.is_none() && self.drop.is_none() {
            let from = if self.side_sf.settled() { self.rail_scroll } else { self.side_sf.target };
            if self.side_sf.settled() {
                self.side_sf.set(self.rail_scroll);
            }
            self.side_sf.to((from - d / 120.0 * 76.0).clamp(0.0, self.rail_max));
            self.anim();
            self.invalidate();
            return;
        }
        // a menu or dropdown taller than the window scrolls under the pointer
        for k in 0..3 {
            let r = match k {
                0 => self.menu_rect(),
                1 => self.drop_rect(false),
                _ => self.drop_rect(true),
            };
            if let Some(r) = r
                && r.has(x, y)
            {
                let (at, s, max) = self.pop_scroll[k];
                if max > 0.0 {
                    self.pop_scroll[k] = (at, (s - d / 120.0 * 64.0).clamp(0.0, max), max);
                    self.invalidate();
                }
                return;
            }
        }
        if self.menu.is_some() || self.drop.is_some() {
            return;
        }
        // the Details pane scrolls on its own (paint keeps the scroll inside what it has)
        if self.details_shown() && x >= self.w - DETAILS_W && y >= self.top() {
            self.dp.scroll = (self.dp.scroll - d / 120.0 * 48.0).max(0.0);
            self.invalidate();
            return;
        }
        if self.pane().loc == Loc::Cleanup && self.cleanup_wheel(x, y, d) {
            return;
        }
        if let Some(pv) = self.pv.as_mut() {
            pv.scroll = (pv.scroll - d / 120.0 * 63.0).max(0.0);
            self.invalidate();
            return;
        }
        let t = self.cur;
        let geoms = pane_geoms(self, t);
        for (p, g) in geoms.iter().enumerate() {
            if g.all.has(x, y) || self.pane().loc == Loc::Settings {
                let max = if self.pane().loc == Loc::Settings { (self.settings_h - crate::paint::content_rect(self).h).max(0.0) } else { (content_h(self, t, p) - g.list.h).max(0.0) };
                let pane = &mut self.tabs[t].panes[p];
                // each notch adds to where the list is heading, so fast wheeling builds speed; it eases into place
                let from = if pane.sf.settled() { pane.scroll } else { pane.sf.target };
                if pane.sf.settled() {
                    pane.sf.set(pane.scroll);
                }
                pane.sf.to((from - d / 120.0 * 110.0).clamp(0.0, max));
                pane.sf_written = pane.scroll;
                break;
            }
        }
        self.anim();
        self.invalidate();
    }

    pub fn right_click(&mut self, x: f32, y: f32) {
        self.tip = None;
        if self.drop.take().is_some_and(|d| d.kind == DropKind::CleanupScope) {
            self.cleanup_finish_scope();
        }
        self.sub = None;
        if self.side_cancel() {
            return;
        }
        if self.pv.is_some() || self.rename.is_some() || self.palette.is_some() || self.lib_edit.is_some() || self.col_chooser.is_some() {
            return;
        }
        let h = self.hit_at(x, y);
        // the Compress and password boxes: only their fields have a menu (nothing behind the box opens one)
        if self.comp.is_some() || self.pw_ask.is_some() {
            if let Some(g) = self.field_under(x, y, h) {
                if let (Some(c), FieldId::Comp(k)) = (self.comp.as_mut(), g.id) {
                    c.focus = k;
                }
                self.edit_menu(g.id, x, y);
            }
            self.invalidate();
            return;
        }
        // inside an open text box: its own menu (Undo, Cut, Copy, Paste, Delete, Select all), as in Explorer. The
        // caret and the selection stay as they are.
        if let Some(g) = self.field_under(x, y, h)
            && matches!(g.id, FieldId::Inline | FieldId::Path | FieldId::Search)
        {
            if g.id == FieldId::Search {
                self.search_focus = true;
            }
            self.edit_menu(g.id, x, y);
            self.invalidate();
            return;
        }
        // anywhere else the rename ends first (a failed rename keeps the box and the click is ignored)
        if !self.inline_end_for_press(h) {
            return;
        }
        match h {
            Hit::Cleanup(crate::cleanup_page::Target::Row(i)) => self.cleanup_menu(i, x, y),
            Hit::Row(p, i) if self.tab().panes[p].rows().get(i).and_then(|x| lib_tile_id(&x.path)).is_some() => {
                let id = self.tab().panes[p].rows().get(i).and_then(|x| lib_tile_id(&x.path)).unwrap_or_default();
                self.select_row(p, i, false, false);
                self.lib_menu(&id, x, y);
            }
            Hit::SideLib(i) => {
                if let Some(l) = fmcore::libraries::all().get(i) {
                    self.lib_menu(&l.id.clone(), x, y);
                }
            }
            Hit::Row(p, i) => {
                let path = self.tab().panes[p].rows().get(i).map(|x| x.path.clone());
                if let Some(path) = path
                    && !self.tab().panes[p].sel.contains(&path)
                {
                    self.select_row(p, i, false, false);
                }
                self.tab_mut().active = p;
                self.context_menu(x, y, false);
            }
            Hit::ListBg(p) | Hit::PaneHead(p) => {
                self.tab_mut().active = p;
                self.pane_mut().sel.clear();
                if self.pane().loc != Loc::Settings {
                    self.context_menu(x, y, true);
                }
            }
            Hit::Tab(i) | Hit::TabClose(i) => self.tab_menu(i, x, y),
            Hit::Header(p, cid) => self.col_header_menu(p, crate::cols::ColId::from_u8(cid), x, y),
            Hit::ColEdge(p, cid) => self.col_header_menu(p, crate::cols::ColId::from_u8(cid), x, y),
            Hit::HeaderBg(p) => self.col_header_menu(p, None, x, y),
            Hit::Side(i) if i != usize::MAX => self.side_menu(i, x, y),
            _ => self.retire_menu(),
        }
        self.invalidate();
    }

    pub fn mouse_down(&mut self, x: f32, y: f32, ctrl: bool, shift: bool, dbl: bool) {
        self.tip = None;
        // any press cancels a slow-click rename that is still waiting (a double-click must open, not rename)
        if self.rename_due.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_RENAME);
            }
        }
        self.slow_click = None;
        self.press_collapse = false;
        // a click beside the sidebar overlay closes it
        if self.side_overlay() && (x > self.look.side_w || y < self.top()) {
            self.side_open = false;
            self.invalidate();
            if y >= self.top() {
                return;
            }
        }
        let h = self.hit_at(x, y);
        if !matches!(h, Hit::Row(..)) {
            self.last_click = None;
        }
        // a press inside the open rename box is for its text: the row behind it neither lights up nor gets the click
        let in_inline = self.field_under(x, y, h).is_some_and(|g| g.id == FieldId::Inline);
        let had_path = self.path_edit.is_some();
        if in_inline {
            self.last_click = None;
        }
        self.pressed = if in_inline { Hit::None } else { h };
        self.press_ws = false;
        if !matches!(h, Hit::None | Hit::Block | Hit::ListBg(_)) && !in_inline {
            self.press_f.only(Some(h));
            self.anim();
        }
        // Quick settings: a click outside the panel closes it (on its own button: only that)
        if self.qs.is_some() && !matches!(h, Hit::Qs(_)) && !self.qs_rect().has(x, y) {
            self.qs = None;
            self.invalidate();
            if h == Hit::QuickBtn {
                return;
            }
        }
        // clicks outside a popup close it
        let in_menu = matches!(h, Hit::MenuItem(_) | Hit::MenuQuick(_) | Hit::SubItem(_) | Hit::SubPin(_) | Hit::Drop(_) | Hit::Qs(_)) || (matches!(h, Hit::Block) && (self.menu_rect().map(|r| r.has(x, y)).unwrap_or(false) || self.drop_rect(false).map(|r| r.has(x, y)).unwrap_or(false) || self.drop_rect(true).map(|r| r.has(x, y)).unwrap_or(false)));
        if !in_menu && (self.menu.is_some() || self.drop.is_some()) {
            let drop_was = self.drop.as_ref().map(|d| d.kind);
            let anchor_was = self.drop.as_ref().map(|d| d.anchor);
            let by_was = self.drop.as_ref().map(|d| d.by);
            let changed_scope = self.close_popups();
            if changed_scope && matches!(h, Hit::Cleanup(_)) {
                return;
            }
            // a click on the same dropdown button just closes it: the button that opened it, or any hit drawn at
            // exactly the dropdown's anchor rectangle
            let hit_rect = self.hits.iter().rev().find(|x| x.1 == h).map(|x| x.0);
            if drop_toggle_click(h, by_was, anchor_was, hit_rect) || matches!((h, drop_was), (Hit::ViewBtn, Some(DropKind::View)) | (Hit::New, Some(DropKind::New)) | (Hit::SortBtn, Some(DropKind::Sort)) | (Hit::Cmd(6), Some(DropKind::CmdMore))) {
                return;
            }
        }
        if self.xfer_open && !matches!(h, Hit::Xfer | Hit::Job(..) | Hit::Clash(..) | Hit::SameChoice(_) | Hit::XferHead(_) | Hit::Block) {
            self.xfer_open = false;
        }
        if self.palette.is_some() && !matches!(h, Hit::Pal(_) | Hit::Block) {
            self.palette = None;
        }
        if self.cleanup.modal() {
            if let Hit::Cleanup(target) = h {
                self.cleanup_click(target, Rect::default(), dbl);
            }
            self.invalidate();
            return;
        }
        // the text menu of a field in the Compress or password box (it is drawn over the box)
        if (self.comp.is_some() || self.pw_ask.is_some()) && self.edit_menu_open() {
            if let Hit::MenuItem(i) = h {
                self.menu_click(i);
            }
            self.invalidate();
            return;
        }
        if self.comp.is_some() {
            self.comp_click(h);
            // a press in a field's text: the caret goes there, a drag selects (as in every Windows text box)
            if let Some(g) = self.field_under(x, y, h) {
                self.field_press(g, x, shift, dbl);
                self.invalidate();
            }
            return;
        }
        if self.pw_ask.is_some() {
            match h {
                Hit::Dlg(51) => self.pw_submit(),
                Hit::Dlg(50) => self.pw_ask = None,
                Hit::Dlg(52) => {
                    if let Some(a) = self.pw_ask.as_mut() {
                        a.show = !a.show;
                    }
                    self.caret_on = true;
                }
                Hit::Dlg(53) => {
                    if let Some(g) = self.field_under(x, y, h) {
                        self.field_press(g, x, shift, dbl);
                    }
                }
                _ => {}
            }
            self.invalidate();
            return;
        }
        if let Some(c) = &self.confirm {
            let act = c.1;
            match h {
                Hit::Dlg(41) if act == Act::LibRemove => {
                    self.confirm = None;
                    self.lib_remove_now();
                }
                Hit::Dlg(41) if act == Act::EmptyBin => {
                    self.confirm = None;
                    self.empty_bin();
                }
                Hit::Dlg(41) => {
                    self.confirm = None;
                    let paths = self.sel_paths();
                    if self.pane().loc == Loc::RecycleBin {
                        self.purge_selected();
                    } else {
                        self.delete_now(paths, act == Act::DeleteForGood);
                    }
                }
                Hit::Dlg(40) => {
                    self.confirm = None;
                    self.lib_remove = None;
                }
                _ => {}
            }
            self.invalidate();
            return;
        }
        // a click on the text menu of a box (Undo, Cut, Copy ...) works on that box: it neither commits nor closes it
        let edit_click = self.edit_menu_open() && (matches!(h, Hit::MenuItem(_)) || (h == Hit::Block && self.menu_rect().is_some_and(|r| r.has(x, y))));
        // leaving an edit commits it, as in Explorer: a press anywhere outside the box, the rest of its own row
        // included (a failed rename keeps the box and ignores the click)
        if !in_inline && !edit_click && !self.inline_end_for_press(h) {
            return;
        }
        if self.key_focus && h != Hit::Set(15) && h != Hit::Set(16) {
            self.key_focus = false;
        }
        if self.accent_field.is_some() && !matches!(h, Hit::Set(50) | Hit::Set(51) | Hit::Set(53)) {
            self.accent_commit();
        }
        if self.dp.edit.is_some() && !edit_click && !matches!(h, Hit::DpRow(_)) {
            self.dp_commit();
        }
        if h == Hit::Set(53) {
            self.pick_at(x, y);
        }
        if self.path_edit.is_some() && !edit_click && !matches!(h, Hit::Omni | Hit::Sug(_)) {
            self.path_edit = None;
            self.sug.clear();
        }
        // a click on a result moves the keys to the list (as in Explorer); search controls keep them in the box
        if !edit_click && !matches!(h, Hit::Omni | Hit::OmniClear | Hit::Scope(_) | Hit::Filter(_) | Hit::Ask | Hit::AiOffer | Hit::Drop(_) | Hit::Block) {
            self.search_focus = false;
        }
        match h {
            Hit::Cleanup(target) => {
                let r = self.hits.iter().rev().find(|(_, hit)| *hit == h).map_or(Rect::default(), |(r, _)| *r);
                self.cleanup_click(target, r, dbl);
            }
            Hit::Tab(i) => {
                self.select_tab(i);
                self.path_edit = None;
                self.search_focus = false;
                self.whatis = None;
            }
            Hit::TabClose(i) => self.close_tab(i),
            Hit::TabScroll(d) => self.scroll_tabs(d as f32 * (self.tab_strip.w * 0.6).max(72.0)),
            Hit::TabAdd => {
                self.new_tab(Loc::ThisPc); // a new tab starts at This PC (Sajjad, 2026-11-19)
            }
            Hit::Back => self.back(),
            Hit::Fwd => self.forward(),
            Hit::Up => self.up(),
            Hit::Crumb(i) => {
                let crumbs = self.crumbs_pub();
                if let Some((_, loc)) = crumbs.get(i) {
                    let loc = loc.clone();
                    self.go(loc);
                }
            }
            Hit::Omni => {
                // (a press in the text of an open box puts the caret there: `field_press`, after this match)
                if self.pane().search.is_some() {
                    self.search_focus = true;
                } else if self.path_edit.is_none() {
                    self.edit_path();
                }
            }
            Hit::OmniSearch => self.search_mode(""),
            Hit::OmniClear => self.end_search(),
            Hit::New if self.pane().loc.path().is_some() => self.act(Act::NewMenu),
            Hit::Sug(i) => self.sug_take(i, true),
            Hit::ViewBtn if !matches!(self.pane().loc, Loc::Settings | Loc::Cleanup) => self.act(Act::ViewMenu),
            Hit::QuickBtn => self.qs_toggle(),
            Hit::LibEditBtn => {
                if let Loc::Lib(id, _) = self.pane().loc.clone() {
                    self.lib_edit_open(Some(id));
                }
            }
            Hit::Set(59) => {
                // Settings > Recent > Items shown: follows the pointer until the button comes up
                self.qs_drag = Some(crate::quick::Q_RECENT);
                self.recent_at(x);
            }
            Hit::Qs(k @ (crate::quick::Q_SIZE | crate::quick::Q_GAP)) => {
                // the size and spacing sliders: the items follow the pointer until the button comes up
                self.qs_drag = Some(k);
                self.slider_at(k, x);
            }
            Hit::Qs(id) => self.qs_use(id),
            Hit::SortBtn => {
                let r = self.hits.iter().rev().find(|x| x.1 == h).map(|x| x.0).unwrap_or_default();
                self.open_drop(DropKind::Sort, r, 200.0);
            }
            Hit::Cmd(k) => match k {
                0 => self.act(Act::Cut),
                1 => self.act(Act::Copy),
                2 => self.act(Act::Paste),
                3 => self.act(Act::Rename),
                4 => self.act(Act::Share),
                5 => self.act(Act::Delete),
                6 => {
                    let r = self.hits.iter().rev().find(|x| x.1 == h).map(|x| x.0).unwrap_or_default();
                    self.open_drop(DropKind::CmdMore, r, 240.0);
                }
                // the Recycle Bin page (enabled only while it has something in it / something is selected)
                8 if self.pane().loc == Loc::RecycleBin && !self.pane().rows().is_empty() => self.act(Act::EmptyBin),
                9 if self.pane().loc == Loc::RecycleBin && !self.pane().sel.is_empty() => self.act(Act::Restore),
                8 | 9 => {}
                _ => self.act(Act::DetailsPane),
            },
            Hit::Dp(_) => self.act(Act::DetailsPane),
            Hit::DpRow(i) => self.dp_edit_start(i),
            Hit::ViewQuick(k) => {
                // the two view toggles at the bottom right of the status bar (Explorer's Details / Large icons)
                self.set_view(if k == 0 { View::Details } else { View::Grid });
                let p = self.tab().active;
                self.tab_mut().panes[p].shown_at = Instant::now();
            }
            // a row or group header that can be moved: it opens on release, unless the pointer moves first (a drag)
            Hit::Side(i) => {
                if !self.side_press(h, x, y) {
                    self.side_click(i);
                }
            }
            Hit::SideLib(i) => {
                if !self.side_press(h, x, y) {
                    self.lib_side_click(i);
                }
            }
            // the title opens the group's page (on release, when it did not become a drag); the chevron folds it
            Hit::SideGroup(id) => {
                if !self.side_press(h, x, y) {
                    self.side_open_group(id);
                }
            }
            Hit::SideFold(id) => self.side_fold(id),
            Hit::PcTab(k) => self.pc_set_tab(k),
            // its own place first: the button sits inside the Recycle Bin row (the row itself would open the bin)
            Hit::SideBinEmpty => self.confirm = Some(("Empty the Recycle Bin? Everything in it is deleted for good.".into(), Act::EmptyBin)),
            Hit::Shelf(p, k) => self.shelf_fold(p, k),
            Hit::LibSet(k, i) => self.lib_settings_click(k, i),
            Hit::LibDlg(k) => self.lib_dlg_click(k),
            Hit::SetCat(k) => self.set_category(k),
            Hit::SideThisPc => self.go(Loc::ThisPc),
            Hit::SideSettings => self.open_settings(),
            Hit::SideEdge => {
                if dbl {
                    self.look.side_w = 232.0;
                    self.save_look();
                } else {
                    self.side_drag = Some((x, self.look.side_w));
                }
            }
            Hit::ColEdge(p, cid) => {
                if let Some(col) = crate::cols::ColId::from_u8(cid) {
                    if dbl {
                        self.col_fit(p, vec![col]);
                    } else {
                        self.col_press(p, col, x);
                    }
                }
            }
            // it sorts on release, unless the pointer moves first (then the column goes with it)
            Hit::Header(p, cid) => {
                if let Some(c) = crate::cols::ColId::from_u8(cid) {
                    self.head_press(p, c, x);
                }
            }
            Hit::HeaderBg(_) => {}
            Hit::HScroll(p) => {
                let hs = self.tab().panes[p].hscroll;
                self.hscroll_drag = Some((p, x, hs));
            }
            Hit::LibAct(k) => self.lib_media_action(k),
            Hit::ColDlgRow(i) => {
                if let Some(cc) = self.col_chooser.as_mut()
                    && i < cc.rows.len()
                {
                    cc.selected = i;
                    cc.rows[i].1 = !cc.rows[i].1;
                }
            }
            Hit::ColDlg(k) => match k {
                0 => self.col_chooser = None,
                1 => {
                    if let Some(cc) = self.col_chooser.take() {
                        self.col_set(cc.profile, cc.result_cols());
                    }
                }
                2 => {
                    if let Some(cc) = self.col_chooser.as_mut() {
                        cc.move_selected(-1);
                    }
                }
                3 => {
                    if let Some(cc) = self.col_chooser.as_mut() {
                        cc.move_selected(1);
                    }
                }
                4 => {
                    if let Some(cc) = self.col_chooser.as_mut() {
                        let def = crate::cols::profile_defaults(cc.profile);
                        *cc = crate::cols::ColChooser::open(cc.profile, &def);
                    }
                }
                _ => {}
            },
            Hit::Row(p, i) if self.tab().panes[p].rows().get(i).map(|r| r.path.to_string_lossy().starts_with("::") && lib_tile_id(&r.path).is_none()).unwrap_or(false) => {
                // "N more in ..." / "N hidden in temp / system folders": one click shows them
                let path = self.tab().panes[p].rows()[i].path.to_string_lossy().into_owned();
                self.search_marker(p, &path);
            }
            // inside the rename box the text takes the press (`field_press`, after this match)
            Hit::Row(..) if in_inline => {}
            Hit::Row(p, i) => {
                self.tab_mut().active = p;
                if self.pane().loc == Loc::Settings {
                    return;
                }
                let path = self.tab().panes[p].rows().get(i).map(|x| x.path.clone());
                if dbl {
                    self.last_click = None;
                    if let Some(it) = self.tab().panes[p].rows().get(i).cloned() {
                        self.open_item(&it, ctrl);
                    }
                } else if self.on_whitespace(p, i, x) {
                    // the empty part of a row: a drag here draws the selection rectangle; a click selects the row
                    self.tab_mut().panes[p].kb = false;
                    self.press = Some((x, y, p, i));
                    self.press_ws = true;
                    self.last_click = path.map(|pp| (pp, Instant::now()));
                } else {
                    let already = path.as_ref().map(|x| self.tab().panes[p].sel.contains(x)).unwrap_or(false);
                    let single = self.tab().panes[p].sel.len() == 1;
                    // Explorer's slow double-click: the one selected item's name clicked again after the double-click
                    // time (and within 1.5 s of the click before) is renamed once this click ends without a drag
                    let dbl_ms = unsafe { GetDoubleClickTime() } as u128;
                    let slow = !ctrl
                        && !shift
                        && already
                        && single
                        && self.inline.is_none()
                        && self.last_click.as_ref().zip(path.as_ref()).is_some_and(|((lp, at), pp)| lp == pp && (dbl_ms..=1500).contains(&at.elapsed().as_millis()))
                        && self.on_name(p, i, x, y);
                    self.slow_click = if slow { path.clone().map(|pp| (pp, x, y)) } else { None };
                    // a plain press on one of several selected items keeps them all (for a drag); a click leaves one
                    self.press_collapse = already && !ctrl && !shift && !single;
                    if !(already && !ctrl && !shift) {
                        self.select_row(p, i, ctrl, shift);
                    } else {
                        self.tab_mut().panes[p].focus = Some(i);
                    }
                    self.tab_mut().panes[p].kb = false;
                    self.press = Some((x, y, p, i));
                    self.last_click = if ctrl || shift { None } else { path.map(|pp| (pp, Instant::now())) };
                }
            }
            Hit::ListBg(p) => {
                self.tab_mut().active = p;
                if !ctrl && !shift {
                    self.tab_mut().panes[p].sel.clear();
                }
                if self.pane().loc != Loc::Settings {
                    self.press = Some((x, y, p, usize::MAX));
                    self.press_ws = true;
                }
            }
            Hit::PaneHead(p) => self.tab_mut().active = p,
            Hit::Scroll(p) => {
                let s = self.tab().panes[p].scroll;
                self.drag_scroll = Some((p, y, s));
            }
            Hit::Xfer => self.xfer_open = !self.xfer_open,
            Hit::XferHead(_) => jobs::toggle_pause(&self.jobs, None),
            Hit::Job(id, a) => match a {
                0 => jobs::toggle_pause(&self.jobs, Some(id)),
                1 => jobs::cancel(&self.jobs, id),
                _ => match jobs::undo(&self.jobs, id) {
                    Ok(_) => {
                        self.toast("Undone", "", false);
                        self.refresh_all();
                    }
                    Err(e) => self.toast_err(&e),
                },
            },
            Hit::Clash(id, k) => {
                let choice = [fmcore::ops::Conflict::Skip, fmcore::ops::Conflict::Replace, fmcore::ops::Conflict::KeepBoth][k as usize];
                let all = self.jobs.0.lock().unwrap().jobs.iter().find(|j| j.id == id).map(|j| j.same_for_rest).unwrap_or(false);
                jobs::decide(&self.jobs, id, 0, choice, all);
            }
            Hit::SameChoice(id) => {
                let mut q = self.jobs.0.lock().unwrap();
                if let Some(j) = q.jobs.iter_mut().find(|j| j.id == id) {
                    j.same_for_rest = !j.same_for_rest;
                }
            }
            Hit::Upd(k) => self.upd_click(k),
            Hit::Toast(k) => {
                if k == 1 {
                    let job = self.toast_job.take();
                    self.toast = None;
                    match job.map(|id| jobs::undo(&self.jobs, id)) {
                        Some(Ok(_)) => {
                            self.toast("Undone", "", false);
                            self.refresh_all();
                        }
                        Some(Err(e)) => self.toast_err(&e),
                        None => self.undo(),
                    }
                } else {
                    self.toast = None;
                }
            }
            Hit::Scope(i) => {
                if let Some(s) = self.pane_mut().search.as_mut() {
                    s.pc = i == 1;
                }
                self.ui.scope_pc = i == 1;
                self.save_ui();
                self.search_focus = true;
                self.start_search();
            }
            Hit::Filter(3) => {
                // "Include system & temp": temp, caches, AppData, Windows, Program Files ... (off by default)
                if let Some(s) = self.pane_mut().search.as_mut() {
                    s.junk = !s.junk;
                    s.rearrange();
                }
            }
            Hit::Filter(i) => {
                let r = self.hits.iter().find(|h| h.1 == Hit::Filter(i)).map(|h| h.0).unwrap_or_default();
                self.open_drop([DropKind::FType, DropKind::FSize, DropKind::FDate][i as usize], r, 200.0);
            }
            Hit::AiOffer => {
                // AI features off: turn them on right here when a key exists, then search; else Settings shows where
                if crate::ai::has_backend() && crate::ai::set_enabled(true).is_ok() {
                    self.refresh_ai_flags();
                    self.toast("AI features are on (Settings > Search and AI)", "", false);
                    self.search_focus = true;
                    self.ask_search();
                } else {
                    let _ = crate::models::set_switch(crate::models::Section::Ai, true);
                    self.refresh_ai_flags();
                    self.open_settings();
                    self.toast(fmcore::ai::NEEDS_SIGN_IN, "", false);
                }
            }
            Hit::Ask => {
                self.search_focus = true;
                self.ask_search();
            }
            Hit::MenuQuick(i) => {
                self.retire_menu();
                self.act([Act::Cut, Act::Copy, Act::Rename, Act::Delete][i as usize]);
            }
            Hit::MenuItem(i) => self.menu_click(i),
            Hit::SubItem(i) => {
                let pinnable = self.sub.as_ref().and_then(|s| s.items.get(i)).map(|it| it.pin.is_some()).unwrap_or(false);
                if ctrl && pinnable {
                    self.pin_default(i);
                } else {
                    self.sub_click(i);
                }
            }
            Hit::SubPin(i) => self.pin_default(i),
            Hit::Drop(i) => self.drop_click(i),
            Hit::Pv(k) => self.preview_click(k),
            Hit::Pal(i) => {
                if let Some(p) = self.palette.as_mut() {
                    p.sel = i;
                }
                self.palette_run(false);
            }
            Hit::Dlg(k) => self.dialog_click(k, x),
            Hit::Set(k) => self.settings_click(k),
            Hit::PlaceChk(i) => {
                if let Some(p) = self.place_rows.get(i).cloned() {
                    self.sp.toggle(&p);
                    self.sp.save();
                }
            }
            Hit::PlaceExp(i) => {
                if let Some(p) = self.place_rows.get(i).cloned() {
                    if !self.place_open.remove(&p) {
                        if !self.place_kids.contains_key(&p) {
                            self.place_kids.insert(p.clone(), sub_folders(&p));
                        }
                        self.place_open.insert(p);
                    }
                }
            }
            Hit::WhatIs(k) => match k {
                0 => self.whatis = None,
                1 => {
                    if let Some(w) = &self.whatis {
                        let p = w.item.path.clone();
                        self.select_path(&p);
                        self.act(Act::ExtractHere);
                    }
                }
                2 => {
                    if let Some(w) = &self.whatis {
                        let p = w.item.path.clone();
                        self.select_path(&p);
                        self.act(Act::Delete);
                        self.whatis = None;
                    }
                }
                _ => {
                    if let Some(w) = &self.whatis {
                        let it = w.item.clone();
                        self.open_item(&it, false);
                    }
                }
            },
            _ => {}
        }
        // a press in the text of an open box: the caret goes under the pointer, Shift extends the selection, a
        // double-click takes the word, and the drag that follows selects
        if let Some(g) = self.field_under(x, y, h) {
            let open = match g.id {
                FieldId::Path => had_path,
                FieldId::Ren(k) => self.rename.as_ref().is_some_and(|r| r.focus == k % 2),
                FieldId::Lib(k) => self.lib_edit.as_ref().is_some_and(|e| e.focus == k),
                _ => true,
            };
            if open {
                self.field_press(g, x, shift, dbl);
            }
        }
        if let Some(p) = self.pending_rename.take() {
            self.pending_rename = Some(p);
        }
        self.invalidate();
    }

    pub fn select_path(&mut self, p: &Path) {
        let pane = self.pane_mut();
        if let Some(i) = pane.rows().iter().position(|r| fmcore::util::path_eq(&r.path, p)) {
            pane.sel.clear();
            pane.sel.insert(pane.rows()[i].path.clone());
            pane.focus = Some(i);
            pane.anchor = Some(i);
        }
    }

    /// Is x on the empty part of row i (past the name text) in the details / list view?
    fn on_whitespace(&mut self, p: usize, i: usize, x: f32) -> bool {
        let t = self.cur;
        if crate::paint::is_pc(self, t, p) || (self.tabs[t].view == View::Grid && !self.tabs[t].panes[p].searching()) {
            return false;
        }
        let Some(it) = self.tabs[t].panes[p].rows().get(i).cloned() else { return false };
        let r = crate::paint::item_rect(self, t, p, i);
        let isz = self.look.icon();
        let fs = self.look.text();
        let name = self.display_name(&it);
        let tw = self.gfx.measure(&name, crate::gfx::Font::Ui, fs, 400);
        let hl = crate::paint::col_layout(self, p, r, isz);
        let (nx, nw) = hl.name();
        x > nx + tw.min(nw) + 8.0
    }

    /// Is (x, y) on the name text of item i (details / list: the drawn name; grid: the label under the tile)? Drives,
    /// This PC tiles, Recycle Bin items and search markers have no name to rename.
    fn on_name(&mut self, p: usize, i: usize, x: f32, y: f32) -> bool {
        let t = self.cur;
        if crate::paint::is_pc(self, t, p) || self.tabs[t].panes[p].loc == Loc::RecycleBin {
            return false;
        }
        let Some(it) = self.tabs[t].panes[p].rows().get(i).cloned() else { return false };
        if it.recycled.is_some() || it.kind == crate::ficons::Kind::Drive || it.path.to_string_lossy().starts_with("::") {
            return false;
        }
        let g = pane_geoms(self, t)[p];
        let r0 = crate::paint::item_rect(self, t, p, i);
        let r = Rect::new(r0.x, g.list.y + r0.y - self.tabs[t].panes[p].scroll, r0.w, r0.h);
        if self.tabs[t].view == View::Grid && !self.tabs[t].panes[p].searching() {
            return Rect::new(r.x + 4.0, r.y + 8.0 + crate::paint::grid_pic(self.look.grid, self.look.grid_gap).1, r.w - 8.0, 42.0).has(x, y);
        }
        let isz = self.look.icon();
        let name = self.display_name(&it);
        let tw = self.gfx.measure(&name, crate::gfx::Font::Ui, self.look.text(), 400);
        let hl = crate::paint::col_layout(self, p, r, isz);
        let (nx, nw) = hl.name();
        x >= nx - 2.0 && x <= nx + tw.min(nw) + 2.0
    }

    /// Right-click on the Details column header strip: quick checkboxes for columns + auto-fit + "More...".
    pub fn col_header_menu(&mut self, p: usize, clicked: Option<crate::cols::ColId>, x: f32, y: f32) {
        self.tab_mut().active = p;
        let pane = &self.tab().panes[p];
        if pane.loc == Loc::RecycleBin || (pane.lib_list() && !pane.searching()) {
            return;
        }
        let prof = self.lib_profile_of(p);
        let active = self.look.active_cols(prof);
        self.menu_gen += 1;
        let mut items = vec![];
        for &c in crate::cols::quick_menu_cols(prof) {
            let mut m = MItem::new(c.label(), 0, Act::ColToggle(c.to_u8()));
            m.checked = active.contains(&c);
            items.push(m);
        }
        if let Some(c) = clicked {
            items.push(MItem::new(&format!("Size \u{201C}{}\u{201D} to fit", c.label()), 0xE76F, Act::ColFitOne(c.to_u8())).sep());
        }
        let mut fit_all = MItem::new("Size all columns to fit", 0xE76F, Act::ColFitAll);
        fit_all.sep = clicked.is_none();
        items.push(fit_all);
        items.push(MItem::new("Reset columns", 0xE72C, Act::ColReset));
        items.push(MItem::new("More columns", 0xE712, Act::ColMore).sep());
        self.menu = Some(CtxMenu { x, y, items, paths: vec![], bg: true, seq: self.menu_gen, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
    }

    pub fn side_click(&mut self, i: usize) {
        if i == usize::MAX {
            // the menu button: open / close the sidebar on a narrow window, else leave split view or switch
            // between the full sidebar and the icon rail
            // the menu button: on a window too narrow for the full sidebar it opens over the content; in split
            // view it leaves split view; otherwise it collapses / expands the sidebar, remembered at any width
            if self.side_open {
                self.side_open = false;
            } else if self.side_hidden() || (self.auto_rail() && !self.look.side_collapsed && !self.tab().split()) {
                self.side_open = true;
            } else if self.tab().split() {
                self.toggle_split();
            } else {
                self.look.side_collapsed = !self.look.side_collapsed;
                self.sb.width_kick = true;
                self.save_look();
            }
            return;
        }
        self.side_open = false;
        let side_n = self.side.len();
        let drives_n = self.drives.len();
        if i < side_n {
            let loc = self.side[i].3.clone();
            self.go(loc);
        } else if i < side_n + drives_n {
            let root = self.drives[i - side_n].root.clone();
            self.go(Loc::Folder(root.into()));
        } else if let Some(r) = self.recent.get(i - side_n - drives_n).cloned() {
            let p = PathBuf::from(&r.target);
            if p.is_dir() {
                self.go(Loc::Folder(p));
            } else if let Some(parent) = p.parent() {
                self.go(Loc::Folder(parent.to_path_buf()));
                self.pane_mut().want = Some(p);
            }
        } else if let Some(p) = self.frequent.get(i - side_n - drives_n - self.recent.len()).cloned() {
            self.go(Loc::Folder(p));
        }
    }

    pub fn crumbs_pub(&self) -> Vec<(String, Loc)> {
        let loc = &self.pane().loc;
        if let Some(v) = lib_crumbs(loc).or_else(|| phone_crumbs(loc)) {
            return v;
        }
        let mut v = vec![];
        if let Loc::Folder(p) = loc {
            let s = p.to_string_lossy().to_string();
            if s.starts_with(r"\\") {
                let parts: Vec<&str> = s.trim_start_matches('\\').split('\\').filter(|x| !x.is_empty()).collect();
                let mut cur = format!(r"\\{}", parts.first().unwrap_or(&""));
                if parts.len() > 1 {
                    cur = format!(r"{cur}\{}", parts[1]);
                }
                v.push((cur.clone(), Loc::Folder(cur.clone().into())));
                for part in parts.iter().skip(2) {
                    cur = format!(r"{cur}\{part}");
                    v.push((part.to_string(), Loc::Folder(cur.clone().into())));
                }
            } else {
                v.push(("This PC".into(), Loc::ThisPc));
                let mut acc = PathBuf::new();
                for (i, c) in p.components().enumerate() {
                    acc.push(c.as_os_str());
                    if i == 0 {
                        acc.push("\\");
                        v.push((String::new(), Loc::Folder(acc.clone())));
                    } else if let std::path::Component::Normal(n) = c {
                        v.push((n.to_string_lossy().into_owned(), Loc::Folder(acc.clone())));
                    }
                }
            }
        } else {
            v.push((loc.title(), loc.clone()));
        }
        v
    }

    // ------------------------------------------------------------------ omnibox
    pub fn edit_path(&mut self) {
        if self.pane().loc == Loc::Cleanup {
            return;
        }
        // a phone's virtual path can be typed and pasted as it is
        let at = self.pane().loc.path().filter(|p| fmcore::phone::is(p)).map(|p| p.display().to_string()).unwrap_or_else(|| self.pane().loc.display());
        let mut f = Field::new(&at);
        f.select_all();
        self.path_edit = Some(f);
        self.search_focus = false;
    }

    pub fn search_mode(&mut self, first: &str) {
        // Settings has nothing to search
        if matches!(self.pane().loc, Loc::Settings | Loc::Cleanup) {
            return;
        }
        let pc = default_scope_pc(self.ui.scope_pc, self.pane().dir().as_deref());
        let junk = self.sp.junk;
        let pane = self.pane_mut();
        if pane.search.is_none() {
            let mut s = Search::new(first, pc);
            s.junk = junk;
            pane.search = Some(s);
        } else if let Some(s) = pane.search.as_mut() {
            s.field.insert(first);
        }
        self.search_focus = true;
        self.path_edit = None;
        if !first.is_empty() {
            self.start_search();
        }
    }

    pub fn end_search(&mut self) {
        let tid = self.tab().id;
        let p = self.tab().active;
        self.cancel_search(tid, p);
        let pane = self.pane_mut();
        pane.search = None;
        pane.sel.clear();
        pane.scroll = 0.0;
        self.search_focus = false;
    }

    /// Ask (off the UI thread) for the folders that complete the typed path: "C:\\Us" -> C:\\Users ...
    fn path_suggest(&mut self) {
        self.sug_seq += 1;
        let seq = self.sug_seq;
        let text = self.path_edit.as_ref().map(|f| expand_env(f.text.trim().trim_matches('"'))).unwrap_or_default();
        let Some(cut) = text.rfind('\\') else {
            self.sug.clear();
            return;
        };
        let (parent, prefix) = (text[..=cut].to_string(), text[cut + 1..].to_lowercase());
        if parent.len() < 3 {
            self.sug.clear();
            return;
        }
        self.spawn(move || {
            let mut v: Vec<String> = if fmcore::phone::is(Path::new(&parent)) {
                let l = fmcore::phone::list(Path::new(parent.trim_end_matches('\\'))).unwrap_or_default();
                l.into_iter().filter(|e| e.is_dir && e.name.to_lowercase().starts_with(&prefix)).map(|e| e.name).collect()
            } else {
                std::fs::read_dir(&parent)
                .map(|rd| {
                    rd.flatten()
                        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .filter(|n| n.to_lowercase().starts_with(&prefix) && !n.starts_with('$'))
                        .take(400)
                        .collect()
                })
                .unwrap_or_default()
            };
            v.sort_by_key(|a| a.to_lowercase());
            v.truncate(8);
            Msg::PathSug { seq, items: v.into_iter().map(|n| format!("{parent}{n}")).collect() }
        });
    }

    /// Put suggestion `i` into the address bar; `go` opens it at once.
    fn sug_take(&mut self, i: usize, go: bool) {
        let Some(p) = self.sug.get(i).cloned() else { return };
        self.sug.clear();
        self.sug_sel = None;
        if go {
            self.path_edit = None;
            self.go(Loc::Folder(PathBuf::from(p)));
        } else {
            self.path_edit = Some(Field::new(&format!("{p}\\")));
            self.path_suggest();
        }
    }

    fn commit_path(&mut self) {
        let Some(f) = self.path_edit.take() else { return };
        let s = f.text.trim().trim_matches('"').to_string();
        if s.is_empty() {
            return;
        }
        if let Some(cmd) = s.strip_prefix('>') {
            self.palette_open(cmd.trim());
            return;
        }
        let expanded = expand_env(&s);
        let looks_path = expanded.len() >= 2 && (expanded.as_bytes()[1] == b':' || expanded.starts_with(r"\\") || expanded.starts_with('~'));
        if looks_path || Path::new(&expanded).exists() {
            let p = if let Some(rest) = expanded.strip_prefix('~') { std::env::var("USERPROFILE").map(|h| format!("{h}{rest}")).unwrap_or(expanded.clone()) } else { expanded.clone() };
            let p = PathBuf::from(p);
            if fmcore::phone::is(&p) {
                if let Some(l) = special_loc(&p.to_string_lossy()) {
                    self.go(l);
                }
            } else if p.is_dir() {
                self.go(Loc::Folder(fmcore::util::abs(&p)));
            } else if p.is_file() {
                if let Some(parent) = p.parent() {
                    self.go(Loc::Folder(parent.to_path_buf()));
                    self.pane_mut().want = Some(p.clone());
                }
            } else {
                self.toast_err(&format!("Not found: {}", p.display()));
            }
        } else if s.eq_ignore_ascii_case("this pc") {
            self.go(Loc::ThisPc);
        } else {
            self.search_mode(&s);
        }
    }

    // ------------------------------------------------------------------ inline rename
    fn inline_rename(&mut self, path: PathBuf) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut f = Field::new(&name);
        // a file: the name without its extension is selected; a folder: all of it (Explorer). Nothing scrolls: a long
        // name shows from its start.
        let stem = if path.is_dir() { name.clone() } else { name.rsplit_once('.').map(|x| x.0.to_string()).unwrap_or(name.clone()) };
        f.select(0, stem.encode_utf16().count());
        let p = self.tab().active;
        self.field_drag_end();
        self.inline_tip = None;
        self.inline = Some(Inline { pane: p, path, field: f });
        self.search_focus = false;
        self.path_edit = None;
    }

    /// Commit the inline rename. On an error the box stays open with the name selected (Esc cancels).
    fn commit_inline(&mut self) -> bool {
        let Some(inl) = self.inline.as_ref() else { return true };
        let old = inl.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let new = inl.field.text.trim().to_string();
        if new.is_empty() || new == old {
            self.inline = None;
            return true;
        }
        let (path, pane) = (inl.path.clone(), inl.pane);
        match fmcore::ops::rename(&path, &new) {
            Ok(p) => {
                self.inline = None;
                // (the pane the box was in: a click in the other pane may have ended the rename)
                let t = self.cur;
                let pi = pane.min(self.tabs[t].panes.len().saturating_sub(1));
                self.tabs[t].panes[pi].want = Some(p);
                self.toast("Renamed to ", &new, true);
                self.load(t, pi, true);
                true
            }
            Err(e) => {
                self.toast_err(&e);
                if let Some(i) = self.inline.as_mut() {
                    let stem = i.field.text.rfind('.').filter(|x| *x > 0).unwrap_or(i.field.text.len());
                    let to = i.field.text[..stem].encode_utf16().count();
                    i.field.select(0, to);
                }
                false
            }
        }
    }

    /// A press at `h`, outside the rename box, ends the rename and keeps the name (Explorer). False: the name could
    /// not be kept, so the box stays and the press is ignored.
    fn inline_end_for_press(&mut self, h: Hit) -> bool {
        let Some(pane) = self.inline.as_ref().map(|f| f.pane) else { return true };
        if !self.commit_inline() {
            self.invalidate();
            return false;
        }
        // a press on a row picks that row: the renamed item is not selected again when the folder is read anew
        if matches!(h, Hit::Row(..))
            && let Some(pn) = self.tab_mut().panes.get_mut(pane)
        {
            pn.want = None;
        }
        true
    }

    /// The window lost the keys while a name was being edited: the rename is kept (Explorer does the same).
    pub fn inline_blur(&mut self) {
        if self.inline.is_some() {
            self.field_drag_end();
            self.commit_inline();
            self.invalidate();
        }
    }

    /// Tab in the rename box: keep this name and rename the next item (Shift+Tab: the one before), as in Explorer.
    fn inline_next(&mut self, back: bool) {
        let Some(inl) = self.inline.as_ref() else { return };
        let (p, path) = (inl.pane, inl.path.clone());
        let t = self.cur;
        let next = self.tabs[t].panes.get(p).and_then(|pn| {
            let rows = pn.rows();
            let at = rows.iter().position(|r| r.path == path)?;
            let k = if back { at.checked_sub(1)? } else { at + 1 };
            rows.get(k).filter(|r| r.recycled.is_none() && r.kind != crate::ficons::Kind::Drive && !r.path.to_string_lossy().starts_with("::")).map(|r| r.path.clone())
        });
        if !self.commit_inline() {
            return;
        }
        let Some(next) = next else { return };
        self.tab_mut().active = p;
        let pane = &mut self.tabs[t].panes[p];
        pane.sel.clear();
        pane.sel.insert(next.clone());
        let at = pane.rows().iter().position(|r| r.path == next);
        pane.focus = at;
        pane.anchor = at;
        pane.kb = true;
        // (the folder is being read again after the rename: this is the item it selects when it arrives)
        if pane.want.is_some() {
            pane.want = Some(next.clone());
        }
        if let Some(k) = at {
            self.scroll_to(t, p, k);
        }
        self.inline_rename(next);
    }

    // ------------------------------------------------------------------ text boxes: mouse and menu, as the EDIT control
    /// The text of a box that takes clicks (None when that box is not open).
    pub fn field_by_id(&mut self, id: FieldId) -> Option<&mut Field> {
        match id {
            FieldId::None => None,
            FieldId::Inline => self.inline.as_mut().map(|f| &mut f.field),
            FieldId::Path => self.path_edit.as_mut(),
            FieldId::Search => self.pane_mut().search.as_mut().map(|s| &mut s.field),
            FieldId::Palette => self.palette.as_mut().map(|p| &mut p.field),
            FieldId::Ren(k) => self.rename.as_mut().map(|r| match k {
                0 => &mut r.pattern,
                1 => &mut r.start,
                2 => &mut r.find,
                _ => &mut r.repl,
            }),
            FieldId::Dp => self.dp.edit.as_mut().map(|e| &mut e.1),
            FieldId::Lib(k) => self.lib_field(k),
            FieldId::Pw => self.pw_ask.as_mut().map(|a| &mut a.field),
            FieldId::Comp(k) => self.comp.as_mut().map(|c| match k {
                0 => &mut c.name,
                1 => &mut c.pw,
                _ => &mut c.pw2,
            }),
        }
    }

    /// A password box that hides its text: it is drawn, measured and hit-tested as one dot per UTF-16 unit, so the
    /// caret indices of the dots are those of the real text.
    pub fn field_masked(&self, id: FieldId) -> bool {
        match id {
            FieldId::Pw => self.pw_ask.as_ref().is_some_and(|a| !a.show),
            FieldId::Comp(k) => k > 0 && self.comp.as_ref().is_some_and(|c| !c.show),
            _ => false,
        }
    }

    /// The text of a box as it is drawn (dots for a hidden password).
    fn field_shown(&mut self, id: FieldId) -> Option<(String, f32)> {
        let masked = self.field_masked(id);
        self.field_by_id(id).map(|f| (if masked { "\u{2022}".repeat(f.text.encode_utf16().count()) } else { f.text.clone() }, f.scroll))
    }

    /// The open text box whose text lies under (x, y), where `h` is what the pointer hits there: the place it was
    /// drawn at in the last frame. A menu or dialog over the box hits something else, so the box is not found.
    pub(crate) fn field_under(&self, x: f32, y: f32, h: Hit) -> Option<FieldGeo> {
        // (the text area, and the few pixels between it and the border)
        let g = *self.field_geo.iter().rev().find(|g| g.r.inset(-6.0, 0.0).has(x, y))?;
        let ok = match (g.id, h) {
            (FieldId::Inline, Hit::Row(p, k)) => self.inline.as_ref().is_some_and(|f| f.pane == p && self.tab().panes.get(p).and_then(|pn| pn.rows().get(k)).is_some_and(|r| r.path == f.path)),
            (FieldId::Path, Hit::Omni) => self.path_edit.is_some(),
            (FieldId::Search, Hit::Omni) => self.pane().search.is_some(),
            (FieldId::Palette, Hit::Block) => self.palette.is_some(),
            (FieldId::Ren(k), Hit::Dlg(d)) => self.rename.is_some() && d == if k % 2 == 0 { 20 } else { 22 },
            (FieldId::Dp, Hit::DpRow(i)) => self.dp.edit.as_ref().is_some_and(|e| e.0 == i),
            (FieldId::Lib(k), Hit::LibDlg(d)) => self.lib_edit.is_some() && d == 10 + k,
            (FieldId::Pw, Hit::Dlg(53)) => self.pw_ask.is_some(),
            (FieldId::Comp(k), Hit::Dlg(d)) => self.comp.is_some() && d == 71 + k,
            _ => false,
        };
        ok.then_some(g)
    }

    /// The button went down inside a text box: the caret goes under the pointer (Shift keeps the anchor), the second
    /// press of a double-click takes the word, and the box owns the mouse until the button comes up.
    fn field_press(&mut self, g: FieldGeo, x: f32, shift: bool, dbl: bool) {
        let Some((text, scroll)) = self.field_shown(g.id) else { return };
        let (at, lead) = self.gfx.hit_index(&text, crate::gfx::Font::Ui, g.size, 400, x - g.r.x + scroll);
        if let Some(f) = self.field_by_id(g.id) {
            f.click(at, shift, lead);
            if dbl {
                f.double_click(shift);
            }
        }
        self.text_drag = Some(g);
        self.caret_on = true;
        self.field_follow(g);
    }

    /// Keep the caret of a box inside it (the same rule the box is drawn with, for the moves between two frames).
    fn field_follow(&mut self, g: FieldGeo) {
        let Some((text, _)) = self.field_shown(g.id) else { return };
        let Some((caret, lead)) = self.field_by_id(g.id).map(|f| (f.caret, f.lead)) else { return };
        let cx = self.gfx.caret_pos(&text, crate::gfx::Font::Ui, g.size, 400, caret, lead);
        let tw = self.gfx.measure(&text, crate::gfx::Font::Ui, g.size, 400);
        if let Some(f) = self.field_by_id(g.id) {
            f.scroll = f.scroll_for(cx, tw, g.r.w - 2.0);
        }
    }

    /// The pointer moved with the button down after a press in a text box.
    fn field_drag(&mut self, x: f32) {
        let Some(g) = self.text_drag else { return };
        let Some((text, scroll)) = self.field_shown(g.id) else {
            self.field_drag_end();
            return;
        };
        if x < g.r.x || x > g.r.r() {
            // past an end of the box: the selection grows by one character and the text scrolls under it, on every
            // mouse move and on a timer while the pointer rests there (what the EDIT control does)
            let left = x < g.r.x;
            let edge = self.gfx.hit_index(&text, crate::gfx::Font::Ui, g.size, 400, scroll + if left { 0.0 } else { g.r.w }).0;
            if let Some(f) = self.field_by_id(g.id) {
                f.drag_out(edge, left);
            }
            self.timer(T_FIELD, 50);
        } else {
            let (at, lead) = self.gfx.hit_index(&text, crate::gfx::Font::Ui, g.size, 400, x - g.r.x + scroll);
            if let Some(f) = self.field_by_id(g.id) {
                f.drag(at, lead);
            }
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_FIELD);
            }
        }
        self.field_follow(g);
        self.caret_on = true;
        self.invalidate();
    }

    fn field_tick(&mut self) {
        match self.text_drag {
            Some(g) if self.mx < g.r.x || self.mx > g.r.r() => self.field_drag(self.mx),
            _ => unsafe {
                let _ = KillTimer(Some(self.hwnd), T_FIELD);
            },
        }
    }

    pub fn field_drag_end(&mut self) {
        if let Some(g) = self.text_drag.take() {
            if let Some(f) = self.field_by_id(g.id) {
                f.end_drag();
            }
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_FIELD);
            }
        }
    }

    fn edit_menu_open(&self) -> bool {
        self.menu.as_ref().is_some_and(|m| m.items.first().is_some_and(|it| it.act == Act::EditUndo))
    }

    /// The menu of a text box: the EDIT control's own entries, greyed the way it greys them.
    fn edit_menu(&mut self, id: FieldId, x: f32, y: f32) {
        let hwnd = self.hwnd;
        let secret = matches!(id, FieldId::Pw | FieldId::Comp(1 | 2));
        let Some(f) = self.field_by_id(id) else { return };
        let (sel, undo, all) = (f.has_sel(), f.can_undo(), f.all_selected() || f.text.is_empty());
        let paste = crate::dnd::clipboard_text(hwnd).is_some_and(|s| !s.is_empty());
        let item = |label: &str, glyph: u32, act: Act, keys: &str, on: bool, sep: bool| {
            let mut it = MItem::new(label, glyph, act).keys(keys);
            it.enabled = on;
            it.sep = sep;
            it
        };
        let items = vec![
            item("Undo", 0xE7A7, Act::EditUndo, "Ctrl+Z", undo, false),
            item("Cut", 0xE8C6, Act::EditCut, "Ctrl+X", sel && !secret, true),
            item("Copy", 0xE8C8, Act::EditCopy, "Ctrl+C", sel && !secret, false),
            item("Paste", 0xE77F, Act::EditPaste, "Ctrl+V", paste, false),
            item("Delete", 0xE74D, Act::EditDelete, "Del", sel, false),
            item("Select all", 0xE8B3, Act::EditSelectAll, "Ctrl+A", !all, true),
        ];
        self.sub = None;
        self.menu_gen += 1;
        self.menu_field = id;
        self.menu = Some(CtxMenu { x, y, items, paths: vec![], bg: true, seq: self.menu_gen, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
    }

    /// An entry of the text menu was picked.
    fn edit_act(&mut self, a: Act) {
        let (id, hwnd) = (self.menu_field, self.hwnd);
        let bad = if id == FieldId::Inline { NAME_BAD } else { "" };
        // a password never leaves its box by Cut or Copy (as in Windows' password boxes)
        if matches!(id, FieldId::Pw | FieldId::Comp(1 | 2)) && matches!(a, Act::EditCut | Act::EditCopy) {
            return;
        }
        let Some(f) = self.field_by_id(id) else { return };
        let before = f.text.clone();
        let mut refused = false;
        match a {
            Act::EditUndo => {
                f.undo();
            }
            Act::EditCut => {
                edit_key(hwnd, f, 0x58, true, false, bad);
            }
            Act::EditCopy => {
                edit_key(hwnd, f, 0x43, true, false, bad);
            }
            Act::EditPaste => refused = edit_key(hwnd, f, 0x56, true, false, bad).1,
            Act::EditDelete => f.delete_sel(),
            _ => f.select_all(),
        }
        let changed = f.text != before;
        match id {
            FieldId::Inline if refused => {
                self.inline_tip = Some(Instant::now());
                self.timer(T_ANIM, 4100);
            }
            FieldId::Path if changed => self.path_suggest(),
            FieldId::Search => {
                self.search_focus = true;
                if changed {
                    self.search_typed();
                }
            }
            _ => {}
        }
        self.caret_on = true;
        self.invalidate();
    }

    // ------------------------------------------------------------------ keyboard
    pub fn char_in(&mut self, c: char) {
        if (c as u32) < 32 || c == '\u{7f}' {
            return;
        }
        let s = c.to_string();
        if self.comp.is_some() {
            self.comp_char(&s);
            return;
        }
        if let Some(a) = self.pw_ask.as_mut() {
            a.field.insert(&s);
            self.caret_on = true;
            self.invalidate();
            return;
        }
        // a confirm box or an open menu owns the keys: letters never reach the list behind it
        if self.confirm.is_some() || self.cleanup.modal() || self.menu.is_some() || self.drop.is_some() {
            return;
        }
        if self.lib_edit.is_some() {
            self.lib_char(&s);
            self.caret_on = true;
            return;
        }
        if self.key_focus {
            self.key_field.insert(&s);
            self.invalidate();
            return;
        }
        if let Some((_, f)) = self.dp.edit.as_mut() {
            f.insert(&s);
            self.invalidate();
            return;
        }
        if let Some(f) = self.accent_field.as_mut() {
            if c.is_ascii_hexdigit() || c == '#' {
                f.insert(&s);
            }
            self.invalidate();
            return;
        }
        if let Some(r) = self.rename.as_mut() {
            match (r.mode, r.focus) {
                (0 | 2, 0) => r.pattern.insert(&s),
                (0 | 2, _) => {
                    if c.is_ascii_digit() {
                        r.start.insert(&s)
                    }
                }
                (1, 0) => r.find.insert(&s),
                (1, _) => r.repl.insert(&s),
                _ => {}
            }
            rename_preview(self);
        } else if let Some(p) = self.palette.as_mut() {
            p.field.insert(&s);
            self.palette_fill();
        } else if let Some(i) = self.inline.as_mut() {
            if !"\\/:*?\"<>|".contains(c) {
                i.field.insert(&s);
            } else {
                self.inline_tip = Some(Instant::now());
                self.timer(T_ANIM, 4100);
            }
        } else if let Some(f) = self.path_edit.as_mut() {
            f.insert(&s);
            self.path_suggest();
        } else if self.pv.is_some() || matches!(self.pane().loc, Loc::Settings | Loc::Cleanup) {
        } else if self.search_focus && self.pane().search.is_some() {
            if let Some(se) = self.pane_mut().search.as_mut() {
                se.field.insert(&s);
            }
            self.search_typed();
        } else if c != ' ' {
            // typing in the list selects the next item whose name starts with the typed letters (Ctrl+F searches)
            self.type_ahead(c);
        }
        self.caret_on = true;
        self.invalidate();
    }

    /// Explorer's type-ahead: letters typed within a second build a prefix; one letter repeated cycles.
    fn type_ahead(&mut self, c: char) {
        let now = Instant::now();
        let fresh = self.ta_at.map(|t| now.duration_since(t) > Duration::from_millis(1000)).unwrap_or(true);
        if fresh {
            self.ta_text.clear();
        }
        self.ta_at = Some(now);
        self.ta_text.push(c);
        let q = self.ta_text.to_lowercase();
        let one_letter = q.chars().count() > 1 && q.chars().all(|x| Some(x) == q.chars().next());
        let key = if one_letter { q.chars().next().unwrap().to_string() } else { q.clone() };
        let (t, p) = (self.cur, self.tab().active);
        let rows = self.tabs[t].panes[p].rows().clone();
        let n = rows.len();
        if n == 0 {
            return;
        }
        let cur = self.tabs[t].panes[p].focus.unwrap_or(n - 1);
        // a new prefix starts at the current item, a cycling letter at the next one
        let start = if key.chars().count() == 1 { cur + 1 } else { cur };
        let hit = (0..n).map(|k| (start + k) % n).find(|i| self.display_name(&rows[*i]).to_lowercase().starts_with(&key));
        if let Some(i) = hit {
            self.select_row(p, i, false, false);
            self.tabs[t].panes[p].kb = true;
            self.scroll_to(t, p, i);
        }
    }

    /// Menu key / Shift+F10: the context menu of the focused item (or of the folder) at that row.
    pub fn keyboard_menu(&mut self) {
        if self.pane().loc == Loc::Cleanup {
            self.cleanup_keyboard_menu();
            return;
        }
        // while a name is being edited the menu is the box's own (Undo, Cut, Copy ...), under the box
        if self.inline.is_some() && self.inline_rect.w > 0.0 {
            let r = self.inline_rect;
            self.edit_menu(FieldId::Inline, r.x + 12.0, r.b());
            return;
        }
        let (t, p) = (self.cur, self.tab().active);
        if self.pane().loc == Loc::Settings {
            return;
        }
        let g = pane_geoms(self, t)[p];
        let focus = self.pane().focus.filter(|f| self.pane().rows().get(*f).map(|r| self.pane().sel.contains(&r.path)).unwrap_or(false));
        match focus {
            Some(i) => {
                let r = crate::paint::item_rect(self, t, p, i);
                let y = (g.list.y + r.y - self.pane().scroll + r.h).clamp(g.list.y, g.list.b());
                self.context_menu(r.x + 40.0, y, false);
            }
            None => self.context_menu(g.list.x + 40.0, g.list.y + 8.0, true),
        }
    }

    /// Details pane: open the text box of property row `i` (only values the file's handler can change); the value
    /// being edited in another row is saved first.
    pub fn dp_edit_start(&mut self, i: usize) {
        if self.dp.edit.as_ref().is_some_and(|e| e.0 == i) {
            return;
        }
        self.dp_commit();
        let Some(p) = self.dp.props.get(i).filter(|p| p.writable) else { return };
        let mut f = Field::new(&p.raw);
        f.select_all();
        self.dp.edit = Some((i, f));
        self.search_focus = false;
        self.path_edit = None;
    }

    /// Details pane: write the edited value into the file (off the UI thread; the row shows the new text meanwhile).
    /// Unchanged text just closes the box.
    pub fn dp_commit(&mut self) {
        let Some((i, f)) = self.dp.edit.take() else { return };
        let (Some(path), Some(p)) = (self.dp.path.clone(), self.dp.props.get(i).cloned()) else { return };
        let text = f.text.trim().to_string();
        if text == p.raw.trim() {
            return;
        }
        self.dp.saving = Some((i, text.clone()));
        let key = p.key.clone();
        self.spawn(move || Msg::PropSaved { res: fmcore::props::set(&path, &key, &text), path });
    }

    fn field_mut(&mut self) -> Option<&mut Field> {
        if self.rename.is_some() {
            let r = self.rename.as_mut().unwrap();
            return Some(match (r.mode, r.focus) {
                (0 | 2, 0) => &mut r.pattern,
                (0 | 2, _) => &mut r.start,
                (1, 0) => &mut r.find,
                _ => &mut r.repl,
            });
        }
        if self.palette.is_some() {
            return self.palette.as_mut().map(|p| &mut p.field);
        }
        if self.inline.is_some() {
            return self.inline.as_mut().map(|i| &mut i.field);
        }
        if self.path_edit.is_some() {
            return self.path_edit.as_mut();
        }
        if self.search_focus {
            return self.pane_mut().search.as_mut().map(|s| &mut s.field);
        }
        None
    }

    /// Returns true when the key was handled.
    pub fn key(&mut self, vk: u16, ctrl: bool, shift: bool, alt: bool) -> bool {
        self.caret_on = true;
        self.tip = None;
        let handled = self.key_inner(vk, ctrl, shift, alt);
        self.invalidate();
        handled
    }

    fn key_inner(&mut self, vk: u16, ctrl: bool, shift: bool, alt: bool) -> bool {
        const ESC: u16 = 0x1B;
        const ENTER: u16 = 0x0D;
        const SPACE: u16 = 0x20;
        const TAB: u16 = 0x09;
        // Esc during a sidebar drag: the dragged row or group goes back; the same for a column or its divider
        if vk == ESC && (self.side_cancel() || self.col_cancel()) {
            return true;
        }
        // password box, Compress box
        if self.pw_ask.is_some() {
            return self.pw_key(vk, ctrl, shift);
        }
        if self.comp.is_some() {
            return self.comp_key(vk, ctrl, shift);
        }
        // confirm box
        if self.confirm.is_some() {
            match vk {
                ESC => self.confirm = None,
                ENTER if self.confirm.as_ref().is_some_and(|c| c.1 == Act::LibRemove) => {
                    self.confirm = None;
                    self.lib_remove_now();
                }
                ENTER if self.confirm.as_ref().map(|c| c.1 == Act::EmptyBin).unwrap_or(false) => {
                    self.confirm = None;
                    self.empty_bin();
                }
                ENTER => {
                    let (_, act) = self.confirm.take().unwrap();
                    let paths = self.sel_paths();
                    if self.pane().loc == Loc::RecycleBin {
                        self.purge_selected();
                    } else {
                        self.delete_now(paths, act == Act::DeleteForGood);
                    }
                }
                _ => {}
            }
            return true;
        }
        // the "Choose columns" dialog owns the keys while open
        if let Some(cc) = self.col_chooser.as_mut() {
            match vk {
                0x1B => self.col_chooser = None,
                0x0D => {
                    if let Some(cc) = self.col_chooser.take() {
                        self.col_set(cc.profile, cc.result_cols());
                    }
                }
                0x26 => cc.selected = cc.selected.saturating_sub(1),
                0x28 => cc.selected = (cc.selected + 1).min(cc.rows.len().saturating_sub(1)),
                0x20 => {
                    if let Some(row) = cc.rows.get_mut(cc.selected) {
                        row.1 = !row.1;
                    }
                }
                _ => {}
            }
            self.invalidate();
            return true;
        }
        // the library editor owns the keys while open
        if self.lib_edit.is_some() && self.menu.is_none() {
            self.lib_key(vk, ctrl, shift);
            return true;
        }
        // the Quick settings panel owns the keys while open
        if self.qs.is_some() {
            return self.qs_key(vk, shift);
        }
        if self.menu.is_some() || self.drop.is_some() {
            if vk == ESC {
                self.close_popups();
            } else if self.drop.as_ref().is_some_and(|d| d.kind == DropKind::CleanupScope) {
                self.cleanup_scope_key(vk, ctrl, shift, alt);
            } else if self.cleanup_menu_key(vk, ctrl, shift, alt) {
                return true;
            }
            // an open menu owns the keys: Delete, Space, letters ... never reach the list behind it
            return true;
        }
        // Details pane: a value being edited (Enter saves into the file, Esc leaves it, Tab goes to the next one)
        if let Some((i, mut f)) = self.dp.edit.take() {
            match vk {
                ESC => {}
                ENTER => {
                    self.dp.edit = Some((i, f));
                    self.dp_commit();
                }
                TAB => {
                    self.dp.edit = Some((i, f));
                    self.dp_commit();
                    let n = self.dp.props.len();
                    let next = (1..n).map(|d| if shift { (i + n - d) % n } else { (i + d) % n }).find(|j| self.dp.props[*j].writable);
                    if let Some(j) = next {
                        self.dp_edit_start(j);
                    }
                }
                _ => {
                    edit_key(self.hwnd, &mut f, vk, ctrl, shift, "");
                    self.dp.edit = Some((i, f));
                }
            }
            return true;
        }
        // custom accent colour (#RRGGBB)
        if self.accent_field.is_some() {
            match vk {
                ESC => self.accent_field = None,
                ENTER => self.accent_commit(),
                _ => {
                    if let Some(f) = self.accent_field.as_mut() {
                        f.key(vk, ctrl, shift);
                    }
                }
            }
            return true;
        }
        // API key field (masked; never logged)
        if self.key_focus {
            match vk {
                ESC => {
                    self.key_focus = false;
                    self.key_field = Field::default();
                }
                ENTER => self.save_key(),
                _ => {
                    if ctrl && vk == 0x56 {
                        if let Some(s) = crate::dnd::clipboard_text(self.hwnd) {
                            self.key_field.insert(s.trim());
                        }
                    } else if !(ctrl && (vk == 0x43 || vk == 0x58)) {
                        self.key_field.key(vk, ctrl, shift);
                    }
                }
            }
            return true;
        }
        // text fields
        if self.rename.is_some() {
            match vk {
                ESC => self.rename = None,
                ENTER => self.rename_apply(),
                TAB => {
                    let r = self.rename.as_mut().unwrap();
                    r.focus = 1 - r.focus.min(1);
                }
                _ => {
                    let hwnd = self.hwnd;
                    if let Some(f) = self.field_mut() {
                        edit_key(hwnd, f, vk, ctrl, shift, "");
                    }
                    rename_preview(self);
                }
            }
            return true;
        }
        if self.palette.is_some() {
            match vk {
                ESC => self.palette = None,
                ENTER => self.palette_run(false),
                TAB => self.palette_run(true),
                0x26 | 0x28 => {
                    let p = self.palette.as_mut().unwrap();
                    let n = p.items.len().max(1);
                    p.sel = if vk == 0x26 { (p.sel + n - 1) % n } else { (p.sel + 1) % n };
                }
                _ => {
                    let hwnd = self.hwnd;
                    if let Some(f) = self.field_mut() {
                        edit_key(hwnd, f, vk, ctrl, shift, "");
                    }
                    self.palette_fill();
                }
            }
            return true;
        }
        if self.pv.is_some() {
            match vk {
                ESC | SPACE => self.pv = None,
                0x25 => self.preview_step(-1),
                0x27 => self.preview_step(1),
                ENTER => self.preview_click(1),
                0x21 => self.preview_click(6),
                0x22 => self.preview_click(7),
                0x26 | 0x28 => {
                    if let Some(pv) = self.pv.as_mut() {
                        pv.scroll = (pv.scroll + if vk == 0x26 { -63.0 } else { 63.0 }).max(0.0);
                    }
                }
                _ => {}
            }
            return true;
        }
        if self.inline.is_some() {
            match vk {
                ESC => {
                    self.field_drag_end();
                    self.inline = None;
                }
                ENTER => {
                    self.commit_inline();
                }
                // Tab keeps the name and renames the next item, Shift+Tab the one before (Explorer)
                TAB if !ctrl => self.inline_next(shift),
                // Shift+F10: the box's own menu; Alt+Backspace: the EDIT control's old Undo key
                0x79 if shift => self.keyboard_menu(),
                0x08 if alt => {
                    self.inline.as_mut().unwrap().field.undo();
                }
                _ => {
                    // every other key belongs to the box: the editing keys of an EDIT control (see fmt::Field::key
                    // and edit_key); F2 and the keys it does not know do nothing here, as in Explorer
                    let hwnd = self.hwnd;
                    let (_, refused) = edit_key(hwnd, &mut self.inline.as_mut().unwrap().field, vk, ctrl, shift, NAME_BAD);
                    if refused {
                        // a pasted \ / : * ? " < > | was left out: the same tip as when one is typed
                        self.inline_tip = Some(Instant::now());
                        self.timer(T_ANIM, 4100);
                    }
                }
            }
            return true;
        }
        if self.path_edit.is_some() {
            match vk {
                ESC if !self.sug.is_empty() => {
                    self.sug.clear();
                    self.sug_sel = None;
                }
                ESC => self.path_edit = None,
                // Up / Down walk the suggestions; Tab takes the picked (or first) one and goes on typing
                0x26 | 0x28 if !self.sug.is_empty() => {
                    let n = self.sug.len();
                    self.sug_sel = Some(match (self.sug_sel, vk) {
                        (None, 0x28) => 0,
                        (None, _) => n - 1,
                        (Some(i), 0x28) => (i + 1) % n,
                        (Some(i), _) => (i + n - 1) % n,
                    });
                }
                TAB if !self.sug.is_empty() => {
                    let i = self.sug_sel.unwrap_or(0);
                    self.sug_take(i, false);
                }
                ENTER => {
                    if let Some(i) = self.sug_sel {
                        self.sug_take(i, true);
                    } else {
                        self.commit_path();
                    }
                }
                _ => {
                    let hwnd = self.hwnd;
                    edit_key(hwnd, self.path_edit.as_mut().unwrap(), vk, ctrl, shift, "");
                    self.path_suggest();
                }
            }
            if self.path_edit.is_none() {
                self.sug.clear();
                self.sug_sel = None;
            }
            return true;
        }
        if self.search_focus && self.pane().search.is_some() {
            let in_phone = self.pane().dir().as_deref().is_some_and(fmcore::phone::is) && !self.pane().search.as_ref().is_some_and(|s| s.pc);
            match vk {
                ESC => {
                    self.end_search();
                    return true;
                }
                ENTER if !ctrl && !in_phone && self.ai_on && (shift || self.pane().sel.is_empty()) => {
                    // Enter with no result picked: AI Search (plain words become up to three searches). A result picked
                    // with the arrows or a click opens with Enter as before (Sajjad, 2026-11-23: Enter, not Shift+Enter)
                    self.ask_search();
                    return true;
                }
                ENTER => {
                    if ctrl {
                        // containing folder, with the item selected
                        if let Some(it) = self.sel_items().first().cloned()
                            && let Some(parent) = if fmcore::phone::is(&it.path) { fmcore::phone::parent(&it.path) } else { it.path.parent().map(|p| p.to_path_buf()) }
                        {
                            self.go(Loc::Folder(parent));
                            self.pane_mut().want = Some(it.path);
                        }
                    } else if in_phone && self.pane().search.as_ref().is_some_and(|s| {
                        let w = fold_words(&s.field.text);
                        !w.is_empty() && w != s.asked
                    }) {
                        // user pressed Enter while the phone-search debounce timer is pending: run immediately
                        self.start_search();
                    } else {
                        // nothing picked yet: Enter opens the first result
                        if self.pane().sel.is_empty()
                            && let Some(f) = self.pane().rows().first().map(|i| i.path.clone())
                        {
                            let pn = self.pane_mut();
                            pn.sel.insert(f);
                            pn.focus = Some(0);
                            pn.anchor = Some(0);
                        }
                        self.act(Act::Open);
                    }
                    return true;
                }
                0x26 | 0x28 | 0x21 | 0x22 => {}
                _ => {
                    if ctrl && vk == 0x56 {
                        if let Some(s) = crate::dnd::clipboard_text(self.hwnd)
                            && let Some(se) = self.pane_mut().search.as_mut()
                        {
                            se.field.insert(&s);
                        }
                        self.search_typed();
                        return true;
                    }
                    if !(ctrl && matches!(vk, 0x4B | 0x54 | 0x57 | 0x4C)) {
                        let hwnd = self.hwnd;
                        let used = self.pane_mut().search.as_mut().map(|s| edit_key(hwnd, &mut s.field, vk, ctrl, shift, "").0).unwrap_or(false);
                        if used {
                            self.search_typed();
                            return true;
                        }
                    }
                    // the search box has the keys: list shortcuts (Space, Delete, F2, letters, Ctrl+A/C/X/Z ...) never
                    // fire while it is focused. Only window keys pass: Ctrl+K/T/W/L, Ctrl+Tab, F3 and the F-keys
                    // that do not touch the selection.
                    let window_key = (ctrl && matches!(vk, 0x4B | 0x54 | 0x57 | 0x4C | TAB | 0xBC)) || matches!(vk, 0x72 | 0x74 | 0x7A);
                    if !window_key {
                        return true;
                    }
                }
            }
        }
        // window keys
        if self.pane().loc == Loc::Cleanup && self.cleanup_key(vk, ctrl, shift, alt) {
            return true;
        }
        match (vk, ctrl, shift, alt) {
            (ESC, ..) => {
                if self.xfer_open {
                    self.xfer_open = false;
                } else if self.whatis.is_some() {
                    self.whatis = None;
                } else if self.pane().search.is_some() {
                    self.end_search();
                } else {
                    self.pane_mut().sel.clear();
                }
            }
            (0x4B, true, false, _) => self.palette_open(""),
            (VK_F, true, false, _) | (0x45, true, false, _) => self.search_mode(""),
            (0x4C, true, _, _) | (0x73, false, false, false) => self.edit_path(),
            (0x44, false, false, true) => self.edit_path(),
            (0x54, true, false, _) => {
                self.new_tab(Loc::ThisPc); // a new tab starts at This PC (Sajjad, 2026-11-19)
            }
            (0x57, true, false, _) => {
                let c = self.cur;
                self.close_tab(c);
            }
            (TAB, true, s, _) => {
                let n = self.tabs.len();
                self.select_tab(if s { (self.cur + n - 1) % n } else { (self.cur + 1) % n });
            }
            (k @ 0x31..=0x39, true, false, _) => {
                let i = (k - 0x31) as usize;
                if i < self.tabs.len() {
                    self.select_tab(if k == 0x39 { self.tabs.len() - 1 } else { i });
                }
            }
            // Ctrl+Shift+1 Details, Ctrl+Shift+2 Grid (3, Grid's key while Compact list existed, still works)
            (k @ 0x31..=0x33, true, true, _) => {
                self.set_view(if k == 0x31 { View::Details } else { View::Grid });
            }
            (0x4E, true, true, _) => self.act(Act::NewFolder),
            (0x4E, true, false, _) => {
                let exe = std::env::current_exe().unwrap_or_default();
                let arg = self.pane().loc.path().map(|p| p.display().to_string()).unwrap_or_default();
                let _ = std::process::Command::new(exe).arg(arg).arg("--new-window").spawn();
            }
            (0x71, false, false, false) => self.act(Act::Rename),
            (0x52, true, true, _) => self.act(Act::BatchRename),
            (0x43, true, true, _) => self.act(Act::CopyPath),
            (0x43, true, false, _) => self.act(Act::Copy),
            (0x58, true, false, _) => self.act(Act::Cut),
            (0x56, true, false, _) => self.act(Act::Paste),
            (0x5A, true, false, _) => self.undo(),
            (0x41, true, false, _) => self.act(Act::SelectAll),
            (0x2E, _, s, _) => self.act(if s { Act::DeleteForGood } else { Act::Delete }),
            (0x72, false, false, false) => self.toggle_split(),
            (TAB, false, false, false) if self.tab().split() => {
                let tab = self.tab_mut();
                tab.active = 1 - tab.active;
            }
            (0x74, false, false, false) | (0x52, true, false, false) => self.act(Act::Refresh),
            (0x74, false, true, false) => self.act(Act::CopyOther),
            (0x79, false, true, _) | (0x5D, false, false, false) => self.keyboard_menu(),
            (0x75, false, false, false) => self.act(Act::MoveOther),
            (0x51, true, true, _) => self.xfer_open = !self.xfer_open,
            (ENTER, false, false, true) => self.act(Act::Properties),
            (0x50, false, true, true) => self.act(Act::DetailsPane),
            (0xBC, true, false, _) => self.open_settings(),
            (0xC0, true, false, _) => self.act(Act::Terminal),
            (ENTER, c, ..) => self.act(if c { Act::OpenNewTab } else { Act::Open }),
            (0x4F, true, false, _) => self.act(Act::Open),
            (SPACE, false, false, false) => self.preview_open(),
            (0x25, false, false, true) | (0x08, false, false, false) if vk == 0x25 => self.back(),
            (0x08, false, false, false) => self.up(),
            (0x27, false, false, true) => self.forward(),
            (0x26, false, false, true) => self.up(),
            (0x26, c, s, false) => self.move_focus(if self.tab().view == View::Grid { -2 } else { -1 }, s, c),
            (0x28, c, s, false) => self.move_focus(if self.tab().view == View::Grid { 2 } else { 1 }, s, c),
            (0x25, c, s, false) if self.tab().view == View::Grid => self.move_focus(-1, s, c),
            (0x27, c, s, false) if self.tab().view == View::Grid => self.move_focus(1, s, c),
            (0x24, c, s, false) => self.move_focus(100, s, c),
            (0x23, c, s, false) => self.move_focus(200, s, c),
            (0x21, c, s, false) => self.move_focus(300, s, c),
            (0x22, c, s, false) => self.move_focus(400, s, c),
            (0x74, true, ..) => self.act(Act::Refresh),
            _ => return false,
        }
        true
    }

    // ------------------------------------------------------------------ menus
    pub fn context_menu(&mut self, x: f32, y: f32, bg: bool) {
        self.menu_gen += 1;
        let seq = self.menu_gen;
        let sel = self.sel_items();
        let paths: Vec<PathBuf> = sel.iter().map(|i| i.path.clone()).collect();
        let recycle = self.pane().loc == Loc::RecycleBin;
        // a pinned folder tile on This PC is a sidebar entry: it gets the sidebar's menu (no Rename / Delete)
        if !bg && sel.len() == 1 && sel[0].kind == crate::ficons::Kind::Folder && crate::paint::is_pc(self, self.cur, self.tab().active) {
            let at = self.side.iter().position(|(_, _, _, l)| matches!(l, Loc::Folder(d) if fmcore::util::path_eq(d, &sel[0].path)));
            if let Some(i) = at {
                self.side_menu(i, x, y);
                return;
            }
        }
        let mut items = vec![];
        // on a phone: open and copy, paste into the folder
        let phone_dir = self.the_dir().filter(|d| fmcore::phone::is(d));
        if phone_dir.is_some() || sel.first().is_some_and(|i| fmcore::phone::is(&i.path)) {
            let on_item = !(bg || paths.is_empty());
            if on_item {
                let mut o = MItem::new("Open", 0xE8E5, Act::Open).keys("Enter");
                o.bold = true;
                items.push(o);
                if sel.iter().all(|i| i.is_dir) {
                    items.push(MItem::new("Open in new tab", 0xE8A7, Act::OpenNewTab).keys("Ctrl+Enter"));
                }
                // the phone itself and its storages are places, not files
                if paths.iter().all(|p| fmcore::phone::parts(p).len() > 2) {
                    items.push(MItem::new("Copy", 0xE8C8, Act::Copy).keys("Ctrl+C").sep());
                }
            } else {
                if phone_dir.as_deref().is_some_and(|d| fmcore::phone::parts(d).len() > 1) {
                    items.push(MItem::new("Paste", 0xE77F, Act::Paste).keys("Ctrl+V"));
                }
                items.push(MItem::new("Select all", 0xE8B3, Act::SelectAll).keys("Ctrl+A"));
                items.push(MItem::new("Refresh", 0xE72C, Act::Refresh).keys("F5").sep());
                self.pane_mut().sel.clear();
            }
            self.menu = Some(CtxMenu { x, y, items, paths: if on_item { paths } else { vec![] }, bg: true, seq, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
            return;
        }
        // inside an archive: open and extract only (nothing there can be changed)
        if matches!(self.pane().loc, Loc::Archive(..)) {
            if !(bg || paths.is_empty()) {
                let mut o = MItem::new("Open", 0xE8E5, Act::Open).keys("Enter");
                o.bold = true;
                items.push(o);
                items.push(MItem::new("Extract selected", 0xE8B5, Act::ArcExtractSel).sep());
            } else {
                items.push(MItem::new("Extract all", 0xE8B5, Act::ArcExtractSel));
                items.push(MItem::new("Select all", 0xE8B3, Act::SelectAll).keys("Ctrl+A").sep());
                items.push(MItem::new("Refresh", 0xE72C, Act::Refresh).keys("F5"));
            }
            let bgm = bg || paths.is_empty();
            if bgm {
                self.pane_mut().sel.clear();
            }
            self.menu = Some(CtxMenu { x, y, items, paths: if bgm { vec![] } else { paths }, bg: true, seq, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
            return;
        }
        if bg || paths.is_empty() {
            let folder = self.pane().loc.path().is_some();
            let writable = folder && !self.pane().dir().is_some_and(|d| self.read_only_at(&d));
            let mut p = MItem::new("Paste", 0xE77F, Act::Paste).keys("Ctrl+V");
            p.enabled = writable && !crate::dnd::clipboard_files().0.is_empty();
            items.push(p);
            let mut n = MItem::new("New", 0xE710, Act::NewMenu);
            n.sub = true;
            n.enabled = writable;
            items.push(n);
            items.push(MItem::new("Select all", 0xE8B3, Act::SelectAll).keys("Ctrl+A"));
            let mut v = MItem::new("View", 0xE8FD, Act::ViewMenu).sep();
            v.sub = true;
            items.push(v);
            let mut s = MItem::new("Sort by", 0xE8CB, Act::SortMenu);
            s.sub = true;
            items.push(s);
            items.push(MItem::new("Refresh", 0xE72C, Act::Refresh).keys("F5"));
            if recycle {
                let mut e = MItem::new("Empty Recycle Bin", 0xE74D, Act::EmptyBin).sep();
                e.enabled = !self.pane().items.is_empty();
                items.push(e);
            }
            if folder {
                items.push(MItem::new("Open in Terminal", 0xE756, Act::Terminal).keys("Ctrl+`").sep());
                items.push(MItem::new("Copy path", 0xE71B, Act::CopyPath));
                items.push(pin_item(self.pane().loc.path().map(|p| p.to_path_buf()).as_deref()));
                let d = self.details_item();
                let mut pr = MItem::new("Properties", 0xE946, Act::Properties).keys("Alt+Enter");
                pr.sep = d.is_none();
                items.extend(d.map(|d| d.sep()));
                items.push(pr);
            }
            let _ = recycle;
            self.menu = Some(CtxMenu { x, y, items, paths: vec![], bg: true, seq, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
            return;
        }
        // no "Open" and no "Preview" row: a double-click, Enter and Space do that (Sajjad, 2026-12-12)
        if sel.len() == 1 && sel[0].kind == crate::ficons::Kind::Drive {
            items.push(MItem::new("Open in new tab", 0xE8A7, Act::OpenNewTab).keys("Ctrl+Enter"));
            items.push(explorer_item());
            items.push(pin_item(Some(&sel[0].path)));
            items.push(MItem::new("Copy path", 0xE71B, Act::CopyPath));
            // mounted ISO / VHD, USB stick or disk, DVD, card: Eject, as in Explorer (never internal disks)
            if !self.eject_kind_of(&sel[0].path).is_empty() {
                let mut e = MItem::new("Eject", 0xF847, Act::Eject).sep();
                e.enabled = !self.is_ejecting(&sel[0].path);
                items.push(e);
            }
            if self.can_format_drive(&sel[0].path) {
                items.push(MItem::new("Format", 0xEDA2, Act::FormatDrive).sep());
            }
            // BitLocker: Unlock drive / Lock drive / Manage BitLocker (Farhadian, 2026-12-04)
            items.extend(self.bde_items(&sel[0].path, false));
            // a disc (DVD, mounted ISO) is read-only: nothing to clean up there
            if !self.is_disc(&sel[0].path) {
                items.push(MItem::new("Clean up", crate::cleanup_page::BROOM, Act::Cleanup(crate::cleanup_page::Command::Drive)).sep());
            }
            let d = self.details_item();
            let mut pr = MItem::new("Properties", 0xE946, Act::Properties).keys("Alt+Enter");
            pr.sep = d.is_none();
            items.extend(d.map(|d| d.sep()));
            items.push(pr);
            self.menu = Some(CtxMenu { x, y, items, paths, bg: true, seq, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
            return;
        }
        if recycle {
            items.push(MItem::new("Restore", 0xE777, Act::Restore));
            items.push(MItem::new("Delete for good", 0xE74D, Act::DeleteForGood).keys("Delete"));
            self.menu = Some(CtxMenu { x, y, items, paths, bg: true, seq, loading: false, shell: vec![], apps: vec![], more: vec![], at: Instant::now() });
            return;
        }
        let one = sel.len() == 1;
        // on a DVD / mounted ISO only reading actions are offered (Cut, Rename and Delete are dimmed in the strip)
        let ro = paths.iter().any(|p| self.read_only_at(p));
        // programs and scripts: Run as administrator at the top, not in More options (Sajjad, 2026-11-23)
        if one && !sel[0].is_dir && matches!(sel[0].ext().as_str(), "exe" | "bat" | "cmd" | "com" | "msi") {
            items.push(MItem::new("Run as administrator", 0xEA18, Act::RunAsAdmin));
        }
        // apps and the shell's own entries (Terminal, VS Code, Git ...) live in this submenu, so the menu itself
        // has its final size from the first frame
        let mut ow = MItem::new("Open with", 0xE7AC, Act::OpenWith);
        ow.sub = true;
        items.push(ow);
        if sel.iter().any(|i| i.is_dir) {
            items.push(MItem::new("Open in new tab", 0xE8A7, Act::OpenNewTab).keys("Ctrl+Enter"));
            items.push(explorer_item());
        }
        // search results and libraries mix folders: the file's own folder, file selected (Sajjad, 2026-12-05)
        if one && (self.pane().searching() || matches!(self.pane().loc, Loc::Lib(..))) {
            items.push(MItem::new("Open file location", 0xE838, Act::OpenLocation));
        }
        // one archive, or several parts of one multi-part set (extracted once, as one set)
        let one_set = !sel.is_empty() && sel.iter().all(|i| i.is_archive()) && {
            let first = |p: &std::path::Path| fmcore::archive::volumes::first_volume(p).unwrap_or_else(|| p.to_path_buf());
            let f0 = first(&sel[0].path);
            sel.iter().all(|i| fmcore::util::path_eq(&first(&i.path), &f0))
        };
        if one_set && !ro {
            let stem = archive_stem(&sel[0].name);
            items.push(MItem::new(&format!("Extract to \u{201C}{stem}\\\u{201D}"), 0xE8B5, Act::ExtractTo));
            items.push(MItem::new("Extract here", 0xE8B5, Act::ExtractHere));
        }
        items.push(MItem::new("Copy path", 0xE71B, Act::CopyPath).keys("Ctrl+Shift+C"));
        let mut ct = MItem::new("Copy to", 0xE8C8, Act::CopyToMenu).sep();
        ct.sub = true;
        items.push(ct);
        if !ro {
            let mut mt = MItem::new("Move to", 0xE8DE, Act::MoveToMenu);
            mt.sub = true;
            items.push(mt);
        }
        if one && sel[0].is_dir && !ro {
            let mut p = MItem::new("Paste into folder", 0xE77F, Act::PasteInto);
            p.enabled = !crate::dnd::clipboard_files().0.is_empty();
            items.push(p);
        }
        // the less used entries open "More options" (Sajjad, 2026-12-12)
        let mut more = vec![];
        if !one_set && !ro {
            more.push(MItem::new("Compress to zip", 0xF012, Act::Zip));
        }
        if !ro {
            more.push(MItem::new("Compress with options", 0xF012, Act::CompressDlg));
        }
        if one && sel[0].is_dir {
            more.push(pin_item(Some(&sel[0].path)));
        }
        // Windows' own "Create shortcut" / "Pin to Start" only half work outside File Explorer: our own entries
        if one && lib_tile_id(&sel[0].path).is_none() {
            more.push(MItem::new("Create shortcut", 0xE71B, Act::CreateShortcut));
            let on_start = fmcore::startmenu::find(&sel[0].path).is_some();
            more.push(MItem::new(if on_start { "Remove from Start menu" } else { "Add to Start menu" }, 0xECA5, Act::StartMenu));
        }
        // folders: into a library, or (inside one) out of it
        if sel.iter().all(|i| i.is_dir) {
            let mut al = MItem::new("Add to library", 0xE8F1, Act::AddToLibMenu);
            al.sub = true;
            items.push(al);
            if matches!(self.pane().loc, Loc::Lib(_, None)) {
                items.push(MItem::new("Exclude from library", 0xEA39, Act::LibExclude));
            }
        }
        // the shell's other verbs and Send to, in their own submenu (the menu keeps one fixed height)
        let mut mo = MItem::new("More options", 0xE712, Act::MoreMenu).sep();
        mo.sub = true;
        items.push(mo);
        items.extend(self.details_item());
        items.push(MItem::new("Properties", 0xE946, Act::Properties).keys("Alt+Enter"));
        self.menu = Some(CtxMenu { x, y, items, paths: paths.clone(), bg: false, seq, loading: true, shell: vec![], apps: vec![], more, at: Instant::now() });
        // the shell's own items and the file's apps load in the background while the menu opens
        let ext = if one && !sel[0].is_dir { Some(sel[0].ext()) } else { None };
        // read in a short-lived wfm.exe: the shell extensions it loads never stay in this window's memory
        self.spawn(move || {
            let (items, apps) = crate::outproc::menu_data(&paths, ext.as_deref());
            Msg::ShellMenu { seq, items, apps }
        });
    }

    /// "Open details pane", while it is closed and has room here.
    fn details_item(&self) -> Option<MItem> {
        (!self.look.details && self.details_fit()).then(|| MItem::new("Open details pane", 0xE90D, Act::DetailsPane).keys("Alt+Shift+P"))
    }

    fn open_sub(&mut self, i: usize) {
        let Some(m) = self.menu.as_ref() else { return };
        let it = m.items[i].clone();
        // where is the row?
        let r = self.hits.iter().find(|h| h.1 == Hit::MenuItem(i)).map(|h| h.0).unwrap_or_default();
        let (kind, items) = match it.act {
            Act::ViewMenu => (DropKind::View, self.drop_items(DropKind::View)),
            Act::SortMenu => (DropKind::Sort, self.drop_items(DropKind::Sort)),
            Act::NewMenu => (DropKind::New, self.drop_items(DropKind::New)),
            Act::CopyToMenu => (DropKind::CopyTo, self.drop_items(DropKind::CopyTo)),
            Act::AddToLibMenu => (DropKind::AddToLib, self.drop_items(DropKind::AddToLib)),
            Act::MoveToMenu => (DropKind::MoveTo, self.drop_items(DropKind::MoveTo)),
            Act::OpenWith => (DropKind::OpenWith, open_with_items(m)),
            Act::MoreMenu => (DropKind::More, more_items(m)),
            _ => {
                // a shell submenu (7-Zip, Send to)
                let parent = it.shell.clone().unwrap_or_default();
                let kids: Vec<MItem> = m
                    .shell
                    .iter()
                    .filter(|s| s.parent == parent && !s.text.is_empty())
                    .map(|s| {
                        let mut x = MItem::new(&clean(&s.text), 0, Act::None);
                        x.shell = Some(if s.verb.is_empty() { s.text.clone() } else { s.verb.clone() });
                        x.enabled = s.enabled;
                        x.icon = s.icon.clone().map(std::sync::Arc::new);
                        x
                    })
                    .collect();
                (DropKind::Shell, kids)
            }
        };
        if items.is_empty() {
            self.sub = None;
            return;
        }
        let width = match kind {
            DropKind::Shell => 260.0,
            DropKind::New => 250.0,
            DropKind::OpenWith => 300.0,
            _ => 240.0,
        };
        self.sub = Some(DropMenu { kind, anchor: r, items, width, at: Instant::now(), child: true, by: Hit::None });
    }

    fn drop_items(&self, kind: DropKind) -> Vec<MItem> {
        let mut v = vec![];
        match kind {
            DropKind::CleanupScope | DropKind::CleanupHidden => return self.cleanup_drop_items(kind),
            DropKind::New => {
                let px = crate::sicons::bucket(16.0 * self.gfx.scale());
                // built in: always there, with the app's own glyphs
                v.push(MItem::new("Folder", 0xE8F4, Act::NewFolder).keys("Ctrl+Shift+N"));
                v.push(MItem::new("Text document", 0xE8A5, Act::NewDocument(".txt", "New Text Document.txt")));
                // an app's file type: only when Windows can create it, with that app's own icon
                for (label, ext, file) in [
                    ("Word document", ".docx", "New Microsoft Word Document.docx"),
                    ("Excel workbook", ".xlsx", "New Microsoft Excel Worksheet.xlsx"),
                    ("PowerPoint presentation", ".pptx", "New Microsoft PowerPoint Presentation.pptx"),
                    ("Compressed (zipped) folder", ".zip", "New Compressed (zipped) Folder.zip"),
                ] {
                    if fmcore::menu::shell_new(ext).is_some() {
                        let icon = crate::sicons::new_item_icon(file, px, false);
                        let mut row = MItem::new(label, if icon.is_some() { 0 } else { 0xE8A5 }, Act::NewDocument(ext, file));
                        row.icon = icon;
                        v.push(row);
                    }
                }
            }
            DropKind::View => {
                let view = self.tab().view;
                for (i, (l, g, vv)) in [("Details", 0xE8FDu32, View::Details), ("Grid", 0xF0E2, View::Grid)].iter().enumerate() {
                    let mut m = MItem::new(l, *g, Act::None).keys(&format!("Ctrl+Shift+{}", i + 1));
                    m.value = i as i64;
                    m.checked = view == *vv;
                    m.keys = if m.checked { String::new() } else { m.keys };
                    v.push(m);
                }
                // a library: its folders, or only its files (in one run or on shelves)
                if let Some(l) = self.lib_here() {
                    let now = if !l.files { 0 } else if l.shelves { 2 } else { 1 };
                    for (i, (label, g)) in [("Folders", 0xE8B7u32), ("Files", 0xE8A5), ("Files on shelves", 0xE8F1)].into_iter().enumerate() {
                        let mut m = MItem::new(label, g, Act::None);
                        m.value = 100 + i as i64;
                        m.checked = now == i;
                        m.sep = i == 0;
                        v.push(m);
                    }
                }
                let mut s = MItem::new("Split view", 0xE89A, Act::Split).keys("F3").sep();
                s.checked = self.tab().split();
                if s.checked {
                    s.keys.clear();
                }
                v.push(s);
                let mut d = MItem::new("Details pane", 0xE90D, Act::DetailsPane).keys("Alt+Shift+P");
                d.checked = self.look.details;
                if d.checked {
                    d.keys.clear();
                }
                v.push(d);
                let mut h = MItem::new("Hidden files", 0xE7B3, Act::ToggleHidden);
                h.checked = self.ui.hidden;
                v.push(h);
            }
            DropKind::CmdMore => {
                let dir = self.pane().loc.path().map(|p| p.to_path_buf());
                v.push(MItem::new("Undo", 0xE7A7, Act::Undo).keys("Ctrl+Z"));
                v.push(MItem::new("Select all", 0xE8B3, Act::SelectAll).keys("Ctrl+A"));
                if dir.is_some() {
                    v.push(MItem::new("Copy path", 0xE71B, Act::CopyPath).keys("Ctrl+Shift+C").sep());
                    let pin = self.pane().selected().first().filter(|i| i.is_dir).map(|i| i.path.clone()).or(dir.clone());
                    v.push(pin_item(pin.as_deref()));
                    v.push(MItem::new("Open in Terminal", 0xE756, Act::Terminal).keys("Ctrl+`"));
                    v.push(MItem::new("Properties", 0xE946, Act::Properties).keys("Alt+Enter").sep());
                }
                v.push(MItem::new("Settings", 0xE713, Act::Settings).sep());
            }
            DropKind::Sort => {
                let (col, desc) = self.pane().sort;
                for (i, (l, g, c)) in [("Name", 0xE8D2u32, SortCol::Name), ("Date modified", 0xE787, SortCol::Date), ("Type", 0xE8EC, SortCol::Type), ("Size", 0xE9A6, SortCol::Size)].iter().enumerate() {
                    let mut m = MItem::new(l, *g, Act::None);
                    m.value = 10 + i as i64;
                    m.checked = col == *c;
                    v.push(m);
                }
                // the order as two checked choices (not a label that shows the state)
                for (k, (l, g)) in [("Ascending", 0xE74Au32), ("Descending", 0xE74B)].iter().enumerate() {
                    let mut d = MItem::new(l, *g, Act::None);
                    d.sep = k == 0;
                    d.value = 20 + k as i64;
                    d.checked = desc == (k == 1);
                    v.push(d);
                }
            }
            DropKind::FType | DropKind::FSize | DropKind::FDate => {
                let (list, cur): (&[(&str, &str)], usize) = match (kind, self.pane().search.as_ref()) {
                    (DropKind::FType, Some(s)) => (&TYPES[..], s.ftype),
                    (DropKind::FSize, Some(s)) => (&SIZES[..], s.fsize),
                    (_, Some(s)) => (&DATES[..], s.fdate),
                    _ => (&TYPES[..], 0),
                };
                for (i, (l, _)) in list.iter().enumerate() {
                    let mut m = MItem::new(l, 0, Act::None);
                    m.value = i as i64;
                    m.checked = i == cur;
                    v.push(m);
                }
            }
            DropKind::Theme => {
                for (i, l) in ["Same as Windows", "Light", "Dark"].iter().enumerate() {
                    let mut m = MItem::new(l, 0, Act::None);
                    m.value = i as i64;
                    m.checked = self.look.theme as usize == i;
                    v.push(m);
                }
            }
            DropKind::Lang => {
                let lang = crate::ai::lang();
                for (i, (l, code)) in [("English", "en"), ("Persian (فارسی)", "fa")].iter().enumerate() {
                    let mut m = MItem::new(l, 0, Act::None);
                    m.value = i as i64;
                    m.checked = lang == *code;
                    v.push(m);
                }
            }
            DropKind::OpenWith => {
                if let Some((_, apps)) = &self.open_with {
                    for (i, a) in apps.iter().take(12).enumerate() {
                        let mut m = MItem::new(&a.ui_name, 0, Act::None);
                        m.value = i as i64;
                        v.push(m);
                    }
                }
                if v.is_empty() {
                    let mut m = MItem::new("No apps found", 0, Act::None);
                    m.enabled = false;
                    v.push(m);
                }
            }
            DropKind::Insert => {
                for (i, l) in ["{name}  current name", "{n}  counter", "{date}  date modified", "{ext}  extension"].iter().enumerate() {
                    let mut m = MItem::new(l, 0, Act::None);
                    m.value = i as i64;
                    v.push(m);
                }
            }
            DropKind::Style => {
                for (i, l) in STYLES.iter().enumerate() {
                    let mut m = MItem::new(l, 0, Act::None);
                    m.value = i as i64;
                    m.checked = self.rename.as_ref().map(|r| r.style == i).unwrap_or(false);
                    v.push(m);
                }
            }
            DropKind::Digits => {
                for d in 1..=4 {
                    let mut m = MItem::new(&d.to_string(), 0, Act::None);
                    m.value = d;
                    m.checked = self.rename.as_ref().map(|r| r.digits == d as usize).unwrap_or(false);
                    v.push(m);
                }
            }
            DropKind::AddToLib => {
                let dirs: Vec<PathBuf> = self.sel_items().iter().filter(|i| i.is_dir).map(|i| i.path.clone()).collect();
                v = self.lib_add_items(&dirs);
            }
            DropKind::CopyTo | DropKind::MoveTo => {
                let tab = self.tab();
                // only places that can be written to: never a DVD, a mounted ISO or a write-protected card
                if tab.split()
                    && let Some(d) = tab.panes[1 - tab.active].dir()
                    && !self.read_only_at(&d)
                {
                    let mut m = MItem::new(&format!("Other pane: {}", folder_title(&d)), 0xE8A9, Act::None);
                    m.shell = Some(d.display().to_string());
                    m.keys = if kind == DropKind::CopyTo { "Shift+F5".into() } else { "F6".into() };
                    v.push(m);
                }
                for (name, _, _, loc) in &self.side {
                    if let Loc::Folder(p) = loc
                        && !self.read_only_at(p)
                    {
                        let mut m = MItem::new(name, 0xE8B7, Act::None);
                        m.shell = Some(p.display().to_string());
                        v.push(m);
                    }
                }
                for d in self.disks().iter().filter(|d| d.ready && !d.read_only) {
                    let mut m = MItem::new(&crate::drives::drive_name(d), 0xEDA2, Act::None);
                    m.shell = Some(d.root.clone());
                    v.push(m);
                }
                // any other folder: Windows' own folder picker
                let mut m = MItem::new("Choose location", 0xE838, Act::None).sep();
                m.value = 99;
                v.push(m);
            }
            DropKind::More | DropKind::Shell => {}
            DropKind::Look(k) => v = self.look_items(k),
        }
        v
    }

    /// The one way a dropdown opens. It remembers the button that was pressed to open it (and its rectangle), so a
    /// second click on that button closes it instead of opening it again (see `drop_toggle_click`).
    pub fn open_drop(&mut self, kind: DropKind, anchor: Rect, width: f32) {
        let items = self.drop_items(kind);
        let by = self.pressed;
        self.drop = Some(DropMenu { kind, anchor, items, width, at: Instant::now(), child: false, by });
    }

    fn menu_click(&mut self, i: usize) {
        let Some(m) = self.menu.as_ref() else { return };
        let Some(it) = m.items.get(i).cloned() else { return };
        if !it.enabled {
            return;
        }
        if it.sub {
            self.open_sub(i);
            return;
        }
        let paths = m.paths.clone();
        self.retire_menu();
        if let Some(verb) = it.shell {
            // the shell's own item: run in wfm.exe (its extension code never loads into this window)
            self.spawn(move || match crate::outproc::invoke(&paths, &verb) {
                Ok(()) => Msg::Refresh,
                Err(e) => Msg::ToastErr(e),
            });
            return;
        }
        if let Act::Cleanup(cmd) = it.act && cmd != crate::cleanup_page::Command::SideDrive {
            self.cleanup_action(cmd, paths.first().cloned());
            return;
        }
        self.act(it.act);
    }

    fn sub_click(&mut self, i: usize) {
        let Some(d) = self.sub.take() else { return };
        let Some(it) = d.items.get(i).cloned() else { return };
        let paths = self.menu.as_ref().map(|m| m.paths.clone()).unwrap_or_default();
        let kind = d.kind;
        self.drop_out = Some((d, true, Instant::now()));
        self.retire_menu();
        self.apply_drop(kind, &it, paths);
    }

    fn drop_click(&mut self, i: usize) {
        let Some(d) = &self.drop else { return };
        let Some(it) = d.items.get(i).cloned() else { return };
        let kind = d.kind;
        if kind == DropKind::CleanupScope {
            self.cleanup.scope_focus = None;
            self.apply_drop(kind, &it, vec![]);
            return;
        }
        let d = self.drop.take().unwrap();
        let paths = self.sel_paths();
        self.drop_out = Some((d, false, Instant::now()));
        self.anim();
        self.apply_drop(kind, &it, paths);
    }

    fn apply_drop(&mut self, kind: DropKind, it: &MItem, paths: Vec<PathBuf>) {
        if !it.enabled {
            return;
        }
        match kind {
            DropKind::CleanupScope => self.cleanup_toggle_scope(it.shell.clone()),
            DropKind::CleanupHidden => self.cleanup_apply_drop(it),
            DropKind::New | DropKind::CmdMore => self.act(it.act),
            DropKind::View => {
                if it.act == Act::None && it.value >= 100 {
                    if let Some(l) = self.lib_here() {
                        self.lib_set_view(&l.id, (it.value - 100) as u8);
                    }
                } else if it.act == Act::None {
                    self.set_view([View::Details, View::Grid][it.value as usize]);
                } else {
                    self.act(it.act);
                }
            }
            DropKind::Sort => {
                let pane = self.pane_mut();
                if it.value >= 20 {
                    pane.sort.1 = it.value == 21;
                } else {
                    let col = [SortCol::Name, SortCol::Date, SortCol::Type, SortCol::Size][(it.value - 10) as usize];
                    pane.sort = (col, pane.sort.1);
                }
                pane.sort_items();
            }
            DropKind::FType | DropKind::FSize | DropKind::FDate => {
                if let Some(s) = self.pane_mut().search.as_mut() {
                    match kind {
                        DropKind::FType => s.ftype = it.value as usize,
                        DropKind::FSize => s.fsize = it.value as usize,
                        _ => s.fdate = it.value as usize,
                    }
                }
                self.start_search();
            }
            DropKind::Theme => {
                self.look.theme = it.value as u8;
                self.forced_dark = None;
                self.save_look();
                self.apply_theme();
            }
            DropKind::Look(k) => self.look_pick(k, it),
            DropKind::Lang => {
                let _ = crate::ai::set_lang(if it.value == 1 { "fa" } else { "en" });
            }
            DropKind::OpenWith if it.value == -2 => {
                // the Windows-wide default, through the supported dialog (with "Always use this app")
                if let Some(p) = paths.first()
                    && let Err(e) = {
                        self.assoc_stale = true;
                        fmcore::shell::open_with_dialog(p, self.hwnd.0 as isize)
                    }
                {
                    self.toast_err(&e);
                }
            }
            DropKind::More if it.act != Act::None => self.act(it.act),
            DropKind::OpenWith | DropKind::More => {
                if let Some(verb) = it.shell.clone() {
                    // a shell entry (Open in Terminal, Open with VS Code, Send to ...), run in wfm.exe
                    self.spawn(move || match crate::outproc::invoke(&paths, &verb) {
                        Ok(()) => Msg::Refresh,
                        Err(e) => Msg::ToastErr(e),
                    });
                } else if let Some((p, apps)) = self.open_with.clone()
                    && let Some(a) = apps.get(it.value as usize).cloned()
                {
                    self.spawn(move || match crate::outproc::open_with(&p, &a.name) {
                        Ok(()) => Msg::Refresh,
                        Err(e) => Msg::ToastErr(e),
                    });
                }
            }
            DropKind::Insert => {
                let tok = ["{name}", "{n}", "{date}", "{ext}"][it.value as usize];
                if let Some(r) = self.rename.as_mut() {
                    r.pattern.insert(tok);
                    r.focus = 0;
                }
                rename_preview(self);
            }
            DropKind::Style => {
                if let Some(r) = self.rename.as_mut() {
                    r.style = it.value as usize;
                }
                self.suggest_names();
            }
            DropKind::Digits => {
                if let Some(r) = self.rename.as_mut() {
                    r.digits = it.value as usize;
                }
                rename_preview(self);
            }
            DropKind::CopyTo | DropKind::MoveTo if it.value == 99 => {
                // the picker is modal: it runs on its own thread, the copy / move starts when a folder is chosen
                if !paths.is_empty() {
                    let (q, hw) = (self.jobs.clone(), self.hwnd.0 as isize);
                    let kind = if kind == DropKind::MoveTo { jobs::Kind::Move } else { jobs::Kind::Copy };
                    self.spawn(move || {
                        if let Some(dest) = pick_folder(hw, if kind == jobs::Kind::Move { "Move to" } else { "Copy to" }) {
                            jobs::add(&q, kind, paths, dest);
                        }
                        Msg::Refresh
                    });
                }
            }
            DropKind::AddToLib => {
                let dirs: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_dir()).collect();
                if it.value == 999 {
                    self.lib_new_with(dirs);
                } else {
                    self.lib_add_folders(it.value as usize, dirs);
                }
            }
            DropKind::CopyTo | DropKind::MoveTo => {
                if let Some(dest) = &it.shell
                    && !paths.is_empty()
                {
                    jobs::add(&self.jobs, if kind == DropKind::MoveTo { jobs::Kind::Move } else { jobs::Kind::Copy }, paths, PathBuf::from(dest));
                }
            }
            DropKind::Shell => {
                if let Some(verb) = &it.shell {
                    let _c = fmcore::util::com();
                    if let Err(e) = fmcore::menu::invoke(&paths, verb, false) {
                        self.toast_err(&e);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ preview
    pub fn preview_open(&mut self) {
        if self.pv.is_some() {
            self.pv = None;
            return;
        }
        let pane = self.pane();
        let idx = pane.focus.filter(|f| pane.rows().get(*f).map(|r| pane.sel.contains(&r.path)).unwrap_or(false)).or_else(|| pane.rows().iter().position(|r| pane.sel.contains(&r.path)));
        let Some(i) = idx else { return };
        let (t, p) = (self.cur, self.tab().active);
        let g = pane_geoms(self, t)[p];
        let (y, h, _) = row_geom(self, t, p, i);
        let from = Rect::new(g.list.x + 6.0, g.list.y + y - self.pane().scroll, g.list.w - 12.0, h);
        self.preview_at(i, from);
    }

    fn preview_at(&mut self, i: usize, from: Rect) {
        let Some(it) = self.pane().rows().get(i).cloned() else { return };
        let at = self.pv.as_ref().map(|p| p.at).unwrap_or_else(Instant::now);
        self.pv = Some(Pv { idx: i, path: it.path.clone(), data: None, scroll: 0.0, at, from });
        let (p, d) = (it.path.clone(), it.is_dir);
        self.pv_seq += 1;
        let seq = self.pv_seq;
        self.spawn(move || Msg::Preview { seq, data: crate::preview::load(&p, d) });
        self.anim();
    }

    fn preview_step(&mut self, d: i32) {
        let Some(pv) = self.pv.as_ref() else { return };
        let n = self.pane().rows().len() as i32;
        if n == 0 {
            return;
        }
        let i = (pv.idx as i32 + d).rem_euclid(n) as usize;
        let from = pv.from;
        let p = self.tab().active;
        self.select_row(p, i, false, false);
        self.preview_at(i, from);
    }

    fn preview_click(&mut self, k: u8) {
        match k {
            0 | 9 => self.pv = None,
            1 => {
                if let Some(pv) = self.pv.take() {
                    let it = self.pane().rows().get(pv.idx).cloned();
                    if let Some(it) = it {
                        self.open_item(&it, false);
                    }
                }
            }
            2 => {
                let r = self.hits.iter().find(|h| h.1 == Hit::Pv(2)).map(|h| h.0).unwrap_or_default();
                if let Some(pv) = &self.pv {
                    let p = pv.path.clone();
                    let ext = fmcore::util::ext_of(&p.to_string_lossy());
                    self.open_with = Some((p, fmcore::shell::open_with_list(&ext, false).unwrap_or_default()));
                    self.open_drop(DropKind::OpenWith, r, 240.0);
                }
            }
            3 => {
                if let Some(d) = self.pv.as_ref().and_then(|p| p.data.as_ref()) {
                    let s: String = d.lines.iter().map(|l| l.iter().map(|x| x.0.as_str()).collect::<String>()).collect::<Vec<_>>().join("\r\n");
                    crate::dnd::set_clipboard_text(self.hwnd, &s);
                    self.toast("Copied", "", false);
                }
            }
            4 => self.preview_step(-1),
            5 => self.preview_step(1),
            6 | 7 => {
                let Some(d) = self.pv.as_ref().and_then(|p| p.data.as_ref()) else { return };
                let (pages, page) = (d.pages, d.page);
                let next = if k == 6 { page.saturating_sub(1) } else { (page + 1).min(pages.saturating_sub(1)) };
                if next != page {
                    let p = d.path.clone();
                    self.pv_seq += 1;
                    let seq = self.pv_seq;
                    self.spawn(move || Msg::Preview { seq, data: crate::preview::load_page(&p, next) });
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------ what is this file?
    pub fn whatis_open(&mut self) {
        let sel = self.sel_items();
        let Some(it) = sel.first().cloned() else { return };
        if self.tab().split() {
            return;
        }
        let facts = crate::known::facts(&it.path, it.is_dir);
        let known = crate::known::describe(&it.name, it.is_dir);
        let answer = match known {
            Some((desc, _)) => Some(Ok(crate::ai::FileAnswer { what: desc, actions: vec![], lang: "en".into() })),
            None if self.ai_on => None,
            None => Some(Err("Unknown file type. The facts below come from the file itself.".to_string())),
        };
        let ask_ai = answer.is_none();
        self.whatis = Some(WhatIs { item: it.clone(), answer, facts });
        if ask_ai {
            let p = it.path.clone();
            self.spawn(move || Msg::WhatIs { path: p.clone(), res: crate::ai::explain_file(&p) });
        }
    }

    // ------------------------------------------------------------------ batch rename
    pub fn rename_open(&mut self) {
        let items = self.sel_items();
        if items.is_empty() {
            return;
        }
        let mut pat = Field::new("{name}");
        pat.select_all();
        self.rename = Some(Rename {
            mode: 0,
            pattern: pat,
            find: Field::default(),
            repl: Field::default(),
            start: Field::new("1"),
            digits: 2,
            focus: 0,
            items,
            rows: vec![],
            problem: None,
            ai: None,
            ai_busy: false,
            ai_err: None,
            style: 0,
            seq: 0,
            at: Instant::now(),
        });
        rename_preview(self);
    }

    fn suggest_names(&mut self) {
        let Some(r) = self.rename.as_mut() else { return };
        r.mode = 3;
        r.ai_busy = true;
        r.ai = None;
        r.seq += 1;
        let seq = r.seq;
        let paths: Vec<PathBuf> = r.items.iter().map(|i| i.path.clone()).collect();
        let style = STYLES[r.style].to_string();
        rename_preview(self);
        self.spawn(move || Msg::Names { seq, res: crate::ai::suggest_names(&paths, &style) });
    }

    fn rename_apply(&mut self) {
        let Some(r) = self.rename.as_ref() else { return };
        if r.problem.is_some() {
            return;
        }
        let pairs: Vec<(PathBuf, PathBuf)> = r.items.iter().zip(r.rows.iter()).filter(|(_, row)| row.0 != row.1).map(|(it, row)| (it.path.clone(), it.path.with_file_name(&row.1))).collect();
        if pairs.is_empty() {
            return;
        }
        let n = pairs.len();
        let plan = fmcore::ops::Plan { items: pairs, unchanged: 0, problems: vec![] };
        match fmcore::ops::batch_apply(&plan) {
            Ok(_) => {
                self.rename = None;
                self.toast(&format!("Renamed {n} item{}", if n == 1 { "" } else { "s" }), "", true);
                self.refresh_all();
            }
            Err(e) => {
                if let Some(r) = self.rename.as_mut() {
                    r.problem = Some(e);
                }
            }
        }
    }

    fn dialog_click(&mut self, k: u8, x: f32) {
        match k {
            0 => self.rename = None,
            1 => self.rename_apply(),
            10..=12 => {
                if let Some(r) = self.rename.as_mut() {
                    r.mode = k - 10;
                    r.focus = 0;
                }
                rename_preview(self);
            }
            13 => self.suggest_names(),
            20 | 22 => {
                let r = self.rename.as_mut().unwrap();
                r.focus = if k == 20 { 0 } else { 1 };
                let _ = x;
            }
            21 => {
                let r = self.hits.iter().find(|h| h.1 == Hit::Dlg(21)).map(|h| h.0).unwrap_or_default();
                self.open_drop(DropKind::Insert, r, 230.0);
            }
            23 => {
                let r = self.hits.iter().find(|h| h.1 == Hit::Dlg(23)).map(|h| h.0).unwrap_or_default();
                self.open_drop(DropKind::Digits, r, 96.0);
            }
            24 => {
                let r = self.hits.iter().find(|h| h.1 == Hit::Dlg(24)).map(|h| h.0).unwrap_or_default();
                self.open_drop(DropKind::Style, r, r.w.max(260.0));
            }
            25 => self.suggest_names(),
            _ => {}
        }
    }

    // ------------------------------------------------------------------ settings
    /// Settings > Search (ids 100..=108): system & temp, kinds (the folder tree has its own hits).
    fn search_set_click(&mut self, k: u8) {
        match k {
            100 => self.sp.junk = !self.sp.junk,
            101..=108 => self.sp.kinds_off ^= 1 << (k - 101),
            _ => return,
        }
        self.sp.save();
        self.invalidate();
    }

    /// Settings > AI Search: the site's sign-in window (wfm.exe ai-login, its own process, no console), or a
    /// sign-out; the rows repaint when it is done.
    fn ai_sign(&mut self, i: u8) {
        if self.ai_signing.is_some() {
            return;
        }
        let p = if i == 0 { fmcore::aiweb::Provider::DeepSeek } else { fmcore::aiweb::Provider::Mistral };
        if fmcore::aiweb::signed_in(p) {
            self.spawn(move || Msg::AiSign(fmcore::ailogin::forget(p)));
            return;
        }
        let Some(wfm) = std::env::current_exe().ok().map(|e| e.with_file_name("wfm.exe")).filter(|w| w.is_file()) else {
            self.toast_err("wfm.exe is missing next to Rust File Explorer");
            return;
        };
        self.ai_signing = Some(i);
        self.spawn(move || {
            use std::os::windows::process::CommandExt;
            let out = std::process::Command::new(wfm)
                .args(["ai-login", p.id(), "--json"])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(fmcore::util::CREATE_NO_WINDOW)
                .output();
            Msg::AiSign(match out {
                Ok(o) if o.status.success() => Ok(()),
                Ok(o) => Err(serde_json::from_slice::<serde_json::Value>(&o.stdout).ok().and_then(|v| v["error"].as_str().map(String::from)).unwrap_or_else(|| format!("{} sign-in failed", p.name()))),
                Err(e) => Err(e.to_string()),
            })
        });
    }

    fn settings_click(&mut self, k: u8) {
        if (100..=108).contains(&k) {
            return self.search_set_click(k);
        }
        match k {
            120 => self.upd_check_now(),
            // the user's own click is the only thing that ever changes the default file manager
            1 => {
                let exe = std::env::current_exe().unwrap_or_default();
                match fmcore::defaultfm::set(&exe) {
                    Ok(()) => self.toast("Set as default. File Explorer windows open here from now on", "", false),
                    Err(e) => self.toast_err(&e),
                }
            }
            58 => {
                if let Err(e) = fmcore::defaultfm::set_catch_explorer(!fmcore::defaultfm::catch_explorer()) {
                    self.toast_err(&e);
                }
            }
            2 => match fmcore::defaultfm::restore() {
                Ok(()) => self.toast("Explorer opens folders again", "", false),
                Err(e) => self.toast_err(&e),
            },
            3 => {
                let r = self.hits.iter().find(|h| h.1 == Hit::Set(3)).map(|h| h.0).unwrap_or_default();
                self.open_drop(DropKind::Theme, r, r.w);
            }
            4 => {
                self.ui.sizes = !self.ui.sizes;
                self.save_ui();
            }
            5 => {
                self.ui.ext = !self.ui.ext;
                self.save_ui();
            }
            6 => {
                self.ui.hidden = !self.ui.hidden;
                self.save_ui();
                self.refresh_all();
            }
            7 => {
                self.ui.ask_delete = !self.ui.ask_delete;
                self.save_ui();
            }
            9 => {
                // the switch alone: on shows the sign-in and key rows; AI Search works once one of them is there
                let on = !crate::ai::switch_on();
                match crate::models::set_switch(crate::models::Section::Ai, on) {
                    Ok(()) => {
                        self.set.msg = None;
                        self.set.msg_ok = false;
                    }
                    Err(e) => {
                        self.set.msg = Some(e);
                        self.set.msg_ok = false;
                    }
                }
                self.refresh_ai_flags();
            }
            11 => {
                let r = self.hits.iter().find(|h| h.1 == Hit::Set(11)).map(|h| h.0).unwrap_or_default();
                self.open_drop(DropKind::Lang, r, 200.0);
            }
            // "Get a free key": opens the page in the browser (only on the user's click)
            14 => {
                let url = fmcore::util::wide(crate::ai::GET_KEY_URL);
                unsafe {
                    windows::Win32::UI::Shell::ShellExecuteW(None, windows::core::w!("open"), windows::core::PCWSTR(url.as_ptr()), None, None, SW_SHOWNORMAL);
                }
            }
            15 => self.key_focus = true,
            // Sign in with DeepSeek / Mistral, or Sign out (only on the user's click)
            18 | 19 => self.ai_sign(k - 18),
            // Personalize: dropdowns
            20..=26 | 33..=36 => {
                let r = self.hits.iter().find(|h| h.1 == Hit::Set(k)).map(|h| h.0).unwrap_or_default();
                self.open_drop(DropKind::Look(k), r, r.w.max(170.0));
            }
            // sidebar sections and columns
            27 => self.look.show_pinned = !self.look.show_pinned,
            28 => self.look.show_drives = !self.look.show_drives,
            29 => self.look.show_recent = !self.look.show_recent,
            37 => self.look.show_libs = !self.look.show_libs,
            71 => self.look.show_frequent = !self.look.show_frequent,
            38 => self.look.side_float = !self.look.side_float,
            60..=65 => {
                self.look.recent_kinds ^= 1 << (k - 60);
                self.look_changed();
                self.recent_reload();
            }
            // the groups of the This PC page
            54 => self.look.pc_drives = !self.look.pc_drives,
            55 => self.look.pc_libs = !self.look.pc_libs,
            56 => self.look.pc_pinned = !self.look.pc_pinned,
            57 => self.look.pc_recent = !self.look.pc_recent,
            70 => self.look.pc_frequent = !self.look.pc_frequent,
            30 => self.look.show_col(crate::cols::ColId::DateModified, !self.look.col_date),
            31 => self.look.show_col(crate::cols::ColId::Type, !self.look.col_type),
            32 => self.look.show_col(crate::cols::ColId::Size, !self.look.col_size),
            // accent swatches: 40 = Windows, 41.. = presets, 50 = custom
            40 => {
                self.look.accent = None;
                self.look.desktop = false;
                self.accent_field = None;
            }
            41..=49 => {
                self.look.accent = Some(crate::look::ACCENTS[(k - 41) as usize].1);
                self.look.desktop = false;
                self.accent_field = None;
            }
            52 => {
                // Follow desktop: the wallpaper's colour (read off the UI thread; cached while it is the same)
                self.look.accent = None;
                self.look.desktop = true;
                self.accent_field = None;
                self.refresh_desk();
            }
            50 => {
                if self.accent_field.is_none() {
                    let cur = self.look.accent.map(|c| format!("#{c:06X}")).unwrap_or_else(|| "#".into());
                    self.pick = crate::theme::hs_of(self.look.accent.unwrap_or(crate::look::ACCENTS[0].1));
                    let mut f = Field::new(&cur);
                    f.caret = cur.chars().count();
                    f.anchor = 0;
                    self.accent_field = Some(f);
                } else {
                    // the Custom swatch again closes the picker
                    self.accent_commit();
                }
            }
            51 => self.accent_commit(),
            16 => self.save_key(),
            17 => {
                let typed = self.key_field.text.trim().to_string();
                self.set.msg = Some("Testing...".into());
                self.set.msg_ok = false;
                self.spawn(move || Msg::KeyTest(crate::ai::test_key(if typed.is_empty() { None } else { Some(typed.as_str()) })));
            }
            _ => {}
        }
        // 53: a click or drag in the colour field ends (it already showed live; now it is saved)
        if (20..=57).contains(&k) {
            self.look_changed();
        }
        self.invalidate();
    }

    /// Settings > Accent > Custom: the colour under (x, y) in the colour field is the accent at once (saved when
    /// the button is released); dragging past the edges keeps the nearest colour.
    fn pick_at(&mut self, x: f32, y: f32) {
        let r = self.pick_rect;
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let (h, s) = (((x - r.x) / r.w).clamp(0.0, 1.0) * 360.0, 1.0 - ((y - r.y) / r.h).clamp(0.0, 1.0));
        self.pick = (h, s);
        let c = crate::theme::pick_rgb(h, s);
        self.look.accent = Some(c);
        self.look.desktop = false;
        let hex = format!("#{c:06X}");
        let mut f = Field::new(&hex);
        f.caret = hex.chars().count();
        f.anchor = 0;
        self.accent_field = Some(f);
        self.apply_theme();
        self.invalidate();
    }

    /// Apply the typed custom accent (#RRGGBB) and close the field.
    fn accent_commit(&mut self) {
        let Some(f) = self.accent_field.take() else { return };
        let hex = f.text.trim().trim_start_matches('#').to_string();
        if hex.len() == 6
            && let Ok(c) = u32::from_str_radix(&hex, 16)
        {
            self.pick = crate::theme::hs_of(c);
            self.look.accent = Some(c);
            self.look.desktop = false;
            self.look_changed();
        }
    }

    /// Everything from Personalize applies at once: theme, accent, corners, backdrop, layout; then it is saved.
    pub fn look_changed(&mut self) {
        self.apply_theme();
        // Accent = Follow desktop: read the wallpaper when it is not known yet
        if self.look.desktop {
            if self.wall.is_none() {
                self.refresh_desk();
            } else {
                self.retint();
            }
        }
        self.apply_backdrop();
        self.save_look();
        for t in 0..self.tabs.len() {
            for p in 0..self.tabs[t].panes.len() {
                if self.tabs[t].panes[p].loc == Loc::ThisPc {
                    self.load(t, p, true);
                }
            }
        }
        self.invalidate();
    }

    /// Choices of a Personalize dropdown.
    pub fn look_items(&self, k: u8) -> Vec<MItem> {
        use crate::look::*;
        let lk = &self.look;
        let (names, cur): (Vec<String>, usize) = match k {
            20 => (BACKDROPS.iter().map(|s| s.to_string()).collect(), lk.backdrop as usize),
            21 => (TRANSPARENCY.iter().map(|s| s.to_string()).collect(), lk.transparency as usize),
            22 => (DENSITY.iter().map(|s| s.to_string()).collect(), lk.density as usize),
            23 => (SIZES3.iter().map(|s| s.to_string()).collect(), lk.font as usize),
            24 => (SIZES3.iter().map(|s| s.to_string()).collect(), lk.icons as usize),
            25 => (CORNERS.iter().map(|s| s.to_string()).collect(), lk.square as usize),
            34 => (STRENGTHS.iter().map(|s| s.to_string()).collect(), lk.strength as usize),
            35 => (PICTURE_OPENERS.iter().map(|s| s.to_string()).collect(), if self.ui.viewer { 0 } else { 1 }),
            36 => (TOOLBARS.iter().map(|s| s.to_string()).collect(), lk.toolbar as usize),
            26 => {
                let ws = SIDEBAR_WIDTHS;
                let cur = if lk.side_collapsed { 0 } else { ws.iter().position(|w| (w.1 - lk.side_w).abs() < 1.0).unwrap_or(usize::MAX) };
                (ws.iter().map(|w| w.0.to_string()).collect(), cur)
            }
            33 => {
                let opts = self.start_options();
                let cur = opts.iter().position(|o| o.1 == lk.start).unwrap_or(usize::MAX);
                (opts.into_iter().map(|o| o.0).collect(), cur)
            }
            _ => (vec![], 0),
        };
        names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let mut m = MItem::new(n, 0, Act::None);
                m.value = i as i64;
                m.checked = i == cur;
                m
            })
            .collect()
    }

    /// Start page choices: (label, value saved in look.json).
    pub fn start_options(&self) -> Vec<(String, String)> {
        let mut v = vec![("This PC".to_string(), "thispc".to_string()), ("Last session".to_string(), "last".to_string())];
        for (name, _, _, l) in &self.side {
            if let Loc::Folder(p) = l {
                v.push((name.clone(), p.display().to_string()));
            }
        }
        if !matches!(self.look.start.as_str(), "thispc" | "last") && !v.iter().any(|o| o.1 == self.look.start) {
            let p = PathBuf::from(&self.look.start);
            v.push((folder_title(&p), self.look.start.clone()));
        }
        v
    }

    fn look_pick(&mut self, k: u8, it: &MItem) {
        let i = it.value as usize;
        if k == 35 {
            // Files and folders > Open pictures in (fm.json, not look.json)
            self.ui.viewer = i == 0;
            self.save_ui();
            self.invalidate();
            return;
        }
        match k {
            20 => self.look.backdrop = i as u8,
            21 => self.look.transparency = i as u8,
            22 => self.look.density = i as u8,
            23 => self.look.font = i as u8,
            24 => self.look.icons = i as u8,
            25 => self.look.square = i == 1,
            34 => self.look.strength = i as u8,
            36 => self.look.toolbar = i.min(1) as u8,
            26 => {
                let w = crate::look::SIDEBAR_WIDTHS[i.min(crate::look::SIDEBAR_WIDTHS.len() - 1)].1;
                if w < 1.0 {
                    self.look.side_collapsed = true;
                } else {
                    self.look.side_w = w;
                    self.look.side_collapsed = false;
                }
            }
            33 => {
                if let Some(o) = self.start_options().get(i) {
                    self.look.start = o.1.clone();
                }
            }
            _ => {}
        }
        self.look_changed();
    }

    fn save_key(&mut self) {
        let k = std::mem::take(&mut self.key_field);
        if k.text.trim().is_empty() {
            return;
        }
        match crate::ai::set_key(&k.text) {
            Ok(()) => {
                self.set.msg = Some("Key saved (encrypted for this Windows user)".into());
                self.set.msg_ok = true;
                self.key_focus = false;
            }
            Err(e) => {
                self.set.msg = Some(e);
                self.set.msg_ok = false;
                self.key_field = k;
            }
        }
        self.refresh_ai_flags();
    }

    pub fn inline_rename_pub(&mut self, p: PathBuf) {
        self.inline_rename(p);
    }

    // ------------------------------------------------------------------ palette
    pub fn palette_open(&mut self, text: &str) {
        self.palette = Some(Palette { field: Field::new(text), sel: 0, items: vec![], at: Instant::now() });
        self.palette_fill();
    }

    fn palette_fill(&mut self) {
        let Some(p) = self.palette.as_ref() else { return };
        let q = p.field.text.trim().to_lowercase();
        let mut items: Vec<(i32, PItem)> = vec![];
        // folders: sidebar, other tabs, Everything folder hits
        let mut seen = std::collections::HashSet::new();
        let mut folders: Vec<(String, PathBuf)> = vec![];
        for (name, _, _, loc) in &self.side {
            if let Loc::Folder(p) = loc {
                folders.push((name.clone(), p.clone()));
            }
        }
        for t in &self.tabs {
            for pn in &t.panes {
                if let Loc::Folder(p) = &pn.loc {
                    folders.push((folder_title(p), p.clone()));
                    for b in pn.back.iter().rev().take(5) {
                        if let Loc::Folder(p) = &b.loc {
                            folders.push((folder_title(p), p.clone()));
                        }
                    }
                }
            }
        }
        // Everything folder hits: names that start with the text, short (top-level) paths first, no system noise
        if q.len() >= 2
            && let Ok(r) = fmcore::evipc::query(&format!("folder: startwith:{q} parents:<=4"), 300, fmcore::evipc::REQ_NAME | fmcore::evipc::REQ_PATH, 1, false, Duration::from_millis(300))
        {
            let noise = ["$recycle.bin", r"\appdata\", r"\windows\", r"\program files", r"\programdata\", "node_modules", r"\.", r"\target\", r"\site-packages\", r"\build\"];
            let mut hits: Vec<(String, String)> = r.items.into_iter().map(|i| (i.name.clone(), i.full())).filter(|(_, f)| {
                let l = f.to_lowercase();
                !noise.iter().any(|n| l.contains(n))
            }).collect();
            hits.sort_by_key(|h| h.1.matches('\\').count() * 1000 + h.1.len());
            for (name, full) in hits.into_iter().take(4) {
                folders.push((name, PathBuf::from(full)));
            }
        }
        for (name, path) in folders {
            let key = path.to_string_lossy().to_lowercase();
            if !seen.insert(key) {
                continue;
            }
            if let Some((score, hl)) = fuzzy(&name, &q) {
                items.push((score, PItem { label: name, sub: path.parent().map(|x| x.display().to_string()).unwrap_or_default(), folder: true, glyph: 0, act: Act::None, loc: Some(Loc::Folder(path)), keys: vec![], hl }));
            }
        }
        items.sort_by(|a, b| b.0.cmp(&a.0));
        items.truncate(5);
        let sel_name = self.sel_items().first().map(|i| i.name.clone()).unwrap_or_default();
        let acts: Vec<(&str, u32, Act, Vec<&'static str>, String)> = vec![
            ("Copy path", 0xE8C8, Act::CopyPath, vec!["Ctrl", "Shift", "C"], sel_name.clone()),
            ("Compress to zip", 0xF012, Act::Zip, vec![], String::new()),
            ("Copy to other pane", 0xE8DE, Act::CopyOther, vec!["Shift", "F5"], String::new()),
            ("Move to other pane", 0xE8DE, Act::MoveOther, vec!["F6"], String::new()),
            ("Open in Terminal", 0xE756, Act::Terminal, vec!["Ctrl", "`"], String::new()),
            ("Batch rename", 0xE8AC, Act::BatchRename, vec!["Ctrl", "Shift", "R"], String::new()),
            ("New folder", 0xE8F4, Act::NewFolder, vec!["Ctrl", "Shift", "N"], String::new()),
            ("Split view", 0xE8A9, Act::Split, vec!["F3"], String::new()),
            ("Transfers", 0xE8C8, Act::Transfers, vec!["Ctrl", "Shift", "Q"], String::new()),
            ("Show hidden files", 0xE7B3, Act::ToggleHidden, vec![], String::new()),
            ("Undo", 0xE7A7, Act::Undo, vec!["Ctrl", "Z"], String::new()),
            ("Settings", 0xE713, Act::Settings, vec!["Ctrl", ","], String::new()),
            ("Cleanup", crate::cleanup_page::BROOM, Act::Cleanup(crate::cleanup_page::Command::Open), vec![], String::new()),
            ("Pin to sidebar", 0xE718, Act::Pin, vec![], String::new()),
            ("Properties", 0xE946, Act::Properties, vec!["Alt", "Enter"], sel_name),
        ];
        let mut a2: Vec<(i32, PItem)> = vec![];
        for (label, g, act, keys, sub) in acts {
            if let Some((score, hl)) = fuzzy(label, &q) {
                a2.push((score, PItem { label: label.into(), sub, folder: false, glyph: g, act, loc: None, keys, hl }));
            }
        }
        a2.sort_by(|a, b| b.0.cmp(&a.0));
        a2.truncate(if q.is_empty() { 6 } else { 5 });
        let p = self.palette.as_mut().unwrap();
        p.items = items.into_iter().chain(a2).map(|x| x.1).collect();
        p.sel = p.sel.min(p.items.len().saturating_sub(1));
    }

    fn palette_run(&mut self, new_tab: bool) {
        let Some(p) = self.palette.take() else { return };
        let Some(it) = p.items.into_iter().nth(p.sel) else { return };
        if let Some(loc) = it.loc {
            if new_tab {
                self.new_tab(loc);
            } else {
                self.go(loc);
            }
        } else {
            self.act(it.act);
        }
    }

    // ------------------------------------------------------------------ archive password
    /// Take one file out of an archive (to the temp folder) on a worker and open it; a password is asked for when
    /// the file is encrypted.
    pub fn arc_open(&mut self, archive: PathBuf, inside: String, pw: Option<String>) {
        self.toast("Opening...", "", false);
        self.spawn(move || match crate::arcview::extract_for_open(&archive, &inside, pw.as_deref()) {
            Ok(p) => Msg::OpenTemp(p),
            Err(e @ (fmcore::archive::Error::NeedPassword | fmcore::archive::Error::WrongPassword)) => {
                Msg::AskPassword { name: fmcore::archive::file_name(&archive), then: crate::app::PwThen::Open { archive, inside }, wrong: e == fmcore::archive::Error::WrongPassword }
            }
            Err(e) => Msg::ToastErr(crate::arcview::say(&e)),
        });
    }

    fn pw_submit(&mut self) {
        let Some(a) = self.pw_ask.as_ref() else { return };
        if a.field.text.is_empty() {
            return;
        }
        let a = self.pw_ask.take().unwrap();
        let pw = a.field.text;
        match a.then {
            crate::app::PwThen::Job(mut j) => {
                j.password = Some(pw);
                crate::jobs::add_arc(&self.jobs, crate::jobs::Kind::Extract, j);
            }
            crate::app::PwThen::Browse { tab, pane, archive, .. } => {
                crate::arcview::set_password(&archive, Some(pw));
                if let Some((t, p)) = self.find_pane(tab, pane) {
                    self.load(t, p, false);
                }
            }
            crate::app::PwThen::Open { archive, inside } => self.arc_open(archive, inside, Some(pw)),
        }
        self.invalidate();
    }

    /// Keys while the password box is open (it owns them all). True when handled.
    pub fn pw_key(&mut self, vk: u16, ctrl: bool, shift: bool) -> bool {
        let Some(a) = self.pw_ask.as_mut() else { return false };
        match vk {
            0x1B => self.pw_ask = None,
            0x0D => self.pw_submit(),
            // paste works; copy and cut never take a password out of the box
            0x56 if ctrl => {
                if let Some(s) = crate::dnd::clipboard_text(self.hwnd) {
                    a.field.insert(s.trim_end_matches(['\r', '\n']));
                }
            }
            0x43 | 0x58 if ctrl => {}
            _ => {
                a.field.key(vk, ctrl, shift);
            }
        }
        self.caret_on = true;
        self.invalidate();
        true
    }

    pub fn paint_pw(&mut self, t: &crate::theme::Theme) {
        let Some(a) = self.pw_ask.as_ref() else { return };
        use crate::gfx::{Align, Font};
        let name = a.name.clone();
        let wrong = a.wrong;
        let show = a.show;
        let plain = a.field.clone();
        let extract = matches!(a.then, crate::app::PwThen::Job(_));
        let can = !a.field.text.is_empty();
        self.gfx.fill(Rect::new(0.0, 0.0, self.w, self.h), t.scrim);
        self.hit(Rect::new(0.0, 0.0, self.w, self.h), Hit::Block);
        let w = 440.0;
        let h = 214.0;
        let r = Rect::new((self.w - w) / 2.0, (self.h - h) / 2.0, w, h);
        self.card(r, crate::theme::R_MENU, t, true);
        self.hit(r, Hit::Block);
        self.gfx.text("Password needed", Rect::new(r.x + 24.0, r.y + 20.0, w - 48.0, 28.0), Font::Display, 20.0, 600, Align::Left, t.text);
        self.gfx.para(&format!("\u{201C}{name}\u{201D} is protected with a password. Type it to {}.", if extract { "extract" } else { "open" }), Rect::new(r.x + 24.0, r.y + 56.0, w - 48.0, 40.0), Font::Ui, 13.0, 400, Align::Left, t.text2, 20.0, false, 2);
        let fr = Rect::new(r.x + 24.0, r.y + 100.0, w - 48.0, 32.0);
        self.field_box(fr, true, t);
        // the text leaves room for the eye button at the right end of the box
        let tr = Rect::new(fr.x + 10.0, fr.y, fr.w - 52.0, fr.h);
        self.field_text(FieldId::Pw, &plain, tr, 13.0, true, t, &[]);
        if plain.text.is_empty() {
            self.gfx.text("Password", tr, Font::Ui, 13.0, 400, Align::Left, t.text3);
        }
        self.hit(fr, Hit::Dlg(53));
        // show / hide the password (Segoe Fluent "View" / "Hide")
        self.button(Rect::new(fr.r() - 34.0, fr.y + 3.0, 30.0, 26.0), "", if show { 0xED1A } else { 0xE7B3 }, crate::paint::Btn::Ghost, Hit::Dlg(52), t);
        if wrong {
            self.gfx.text("Wrong password. Try again.", Rect::new(r.x + 24.0, fr.b() + 6.0, w - 48.0, 18.0), Font::Ui, 12.0, 400, Align::Left, t.warn);
        }
        let bw = 100.0;
        self.button(Rect::new(r.r() - 24.0 - bw, r.b() - 24.0 - 32.0, bw, 32.0), if extract { "Extract" } else { "Open" }, 0, if can { crate::paint::Btn::Accent } else { crate::paint::Btn::Disabled }, Hit::Dlg(51), t);
        self.button(Rect::new(r.r() - 24.0 - 2.0 * bw - 8.0, r.b() - 24.0 - 32.0, bw, 32.0), "Cancel", 0, crate::paint::Btn::Std, Hit::Dlg(50), t);
    }

    // ------------------------------------------------------------------ compress box
    fn comp_ready(c: &crate::app::CompDlg) -> Result<(), &'static str> {
        if c.name.text.trim().is_empty() {
            return Err("Type a name for the archive");
        }
        if c.name.text.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            return Err("A name cannot have \\ / : * ? \" < > |");
        }
        if c.fmt < 2 && c.pw.text != c.pw2.text {
            return Err("The two passwords are not the same");
        }
        Ok(())
    }

    fn comp_submit(&mut self) {
        let Some(c) = self.comp.as_ref() else { return };
        if Self::comp_ready(c).is_err() {
            return;
        }
        let c = self.comp.take().unwrap();
        self.comp_out = Some((c.clone(), Instant::now()));
        self.anim();
        use fmcore::archive::{CreateFormat, CreateOpts};
        let format = [CreateFormat::Zip, CreateFormat::SevenZ, CreateFormat::TarGz, CreateFormat::TarZst][c.fmt.min(3) as usize];
        let name = c.name.text.trim().to_string();
        let ext = format!(".{}", format.ext());
        let file = if name.to_lowercase().ends_with(&ext) { name.clone() } else { format!("{name}{ext}") };
        let mut out = c.dir.join(file);
        if out.exists() {
            out = fmcore::ops::unique_name(&out);
        }
        let password = (c.fmt < 2 && !c.pw.text.is_empty()).then(|| c.pw.text.clone());
        let co = CreateOpts { format, level: [0u8, 1, 6, 9][c.level.min(3) as usize], encrypt_names: c.fmt == 1 && c.names && password.is_some(), password };
        let split = [None, Some(100u64 << 20), Some(1u64 << 30), Some(4_000_000_000u64)][c.split.min(3) as usize];
        crate::jobs::add_arc(&self.jobs, crate::jobs::Kind::Compress, crate::jobs::ArcJob { archive: PathBuf::new(), sources: c.srcs, out, stem: name, here: false, select: None, strip: String::new(), password: None, create: Some(co), split });
        self.invalidate();
    }

    /// The box's text field that has the keys: 0 name, 1 password, 2 password again.
    fn comp_field(c: &mut crate::app::CompDlg) -> &mut Field {
        match c.focus {
            1 if c.fmt < 2 => &mut c.pw,
            2 if c.fmt < 2 => &mut c.pw2,
            _ => &mut c.name,
        }
    }

    /// Keys while the Compress box is open (it owns them all).
    pub fn comp_key(&mut self, vk: u16, ctrl: bool, shift: bool) -> bool {
        let Some(c) = self.comp.as_mut() else { return false };
        match vk {
            0x1B => self.close_comp(),
            0x0D => self.comp_submit(),
            // Tab: name -> password -> again (only these three take text)
            0x09 => {
                let n = if c.fmt < 2 { 3 } else { 1 };
                c.focus = if shift { (c.focus + n - 1) % n } else { (c.focus + 1) % n };
            }
            0x56 if ctrl => {
                if let Some(s) = crate::dnd::clipboard_text(self.hwnd) {
                    Self::comp_field(c).insert(s.trim_end_matches(['\r', '\n']));
                }
            }
            // a password never leaves its box by copy or cut
            0x43 | 0x58 if ctrl && c.focus > 0 => {}
            _ => {
                Self::comp_field(c).key(vk, ctrl, shift);
            }
        }
        self.caret_on = true;
        self.invalidate();
        true
    }

    pub fn comp_char(&mut self, s: &str) {
        if let Some(c) = self.comp.as_mut() {
            Self::comp_field(c).insert(s);
            self.caret_on = true;
            self.invalidate();
        }
    }

    pub fn comp_click(&mut self, h: Hit) {
        let Some(c) = self.comp.as_mut() else { return };
        match h {
            Hit::Dlg(n @ 60..=63) => {
                c.fmt = n - 60;
                if c.fmt >= 2 {
                    c.focus = 0;
                }
            }
            Hit::Dlg(n @ 64..=67) => c.level = n - 64,
            Hit::Dlg(68) => c.names = !c.names,
            Hit::Dlg(69) => self.close_comp(),
            Hit::Dlg(70) => self.comp_submit(),
            Hit::Dlg(n @ 71..=73) => c.focus = n - 71,
            Hit::Dlg(74) => c.show = !c.show,
            Hit::Dlg(n @ 75..=78) => c.split = n - 75,
            _ => {}
        }
        self.caret_on = true;
        self.invalidate();
    }

    /// Close the Compress box with a short fade (it stays drawn, without its clicks, until the fade ends).
    fn close_comp(&mut self) {
        if let Some(c) = self.comp.take() {
            self.comp_out = Some((c, Instant::now()));
            self.anim();
        }
    }

    pub fn paint_comp(&mut self, t: &crate::theme::Theme) {
        // opening: a quick spring in; closing: a quicker fade out
        let (k, closing) = if let Some(c) = self.comp.as_ref() {
            (crate::paint::prog(c.at, 180.0, self.shooting), false)
        } else if let Some((_, at)) = self.comp_out.as_ref() {
            let e = (at.elapsed().as_secs_f32() / 0.14).min(1.0);
            if e >= 1.0 || self.shooting {
                self.comp_out = None;
                return;
            }
            (1.0 - e * e * (3.0 - 2.0 * e), true)
        } else {
            return;
        };
        if k != 1.0 {
            self.anim();
        }
        let c = if closing { &self.comp_out.as_ref().unwrap().0 } else { self.comp.as_ref().unwrap() };
        use crate::gfx::{Align, Font};
        let (fmt, level, names, show, split, focus) = (c.fmt, c.level, c.names, c.show, c.split, c.focus);
        let pw_on = fmt < 2;
        let name_f = c.name.clone();
        let (pw1, pw2) = (c.pw.clone(), c.pw2.clone());
        let ready = Self::comp_ready(c);
        let ext = ["zip", "7z", "tar.gz", "tar.zst"][fmt.min(3) as usize];
        let kk = k.clamp(0.0, 1.0);
        self.gfx.fill(Rect::new(0.0, 0.0, self.w, self.h), t.scrim.a(t.scrim.3 * kk));
        if !closing {
            self.hit(Rect::new(0.0, 0.0, self.w, self.h), Hit::Block);
        }
        let w = 520.0;
        let h = if pw_on { 498.0 } else { 356.0 };
        let r = Rect::new((self.w - w) / 2.0, ((self.h - h) / 2.0).max(8.0), w, h);
        // grows a little and rises into place; the layer fades the whole card with it
        self.gfx.opacity_layer(r.inset(-60.0, -60.0), kk.max(0.02));
        self.gfx.push_scale(r.cx(), r.cy(), 0.94 + 0.06 * k, 0.0, 12.0 * (1.0 - k));
        self.card(r, crate::theme::R_MENU, t, true);
        self.hit(r, Hit::Block);
        self.gfx.text("Compress", Rect::new(r.x + 24.0, r.y + 20.0, w - 48.0, 28.0), Font::Display, 20.0, 600, Align::Left, t.text);
        let lx = r.x + 24.0;
        let fx = r.x + 128.0;
        let fw = r.r() - 24.0 - fx;
        let mut y = r.y + 64.0;
        // a text field with its label (a password field shows dots while "Show password" is off: field_masked)
        let field = |me: &mut Self, label: &str, f: &Field, on: bool, hit: u8, y: f32, suffix: &str| {
            me.gfx.text(label, Rect::new(lx, y, 100.0, 32.0), Font::Ui, 13.0, 400, Align::Left, t.text2);
            let sw = if suffix.is_empty() { 0.0 } else { me.gfx.measure(suffix, Font::Ui, 13.0, 400) + 10.0 };
            let fr = Rect::new(fx, y, fw - sw, 32.0);
            me.field_box(fr, on, t);
            me.field_text(FieldId::Comp(hit - 71), f, Rect::new(fr.x + 10.0, fr.y, fr.w - 20.0, fr.h), 13.0, on, t, &[]);
            if !suffix.is_empty() {
                me.gfx.text(suffix, Rect::new(fr.r() + 8.0, y, sw, 32.0), Font::Ui, 13.0, 400, Align::Left, t.text2);
            }
            me.hit(fr, Hit::Dlg(hit));
        };
        field(self, "Name", &name_f, focus == 0, 71, y, &format!(".{ext}"));
        y += 46.0;
        let chips = |me: &mut Self, label: &str, opts: &[&str], on: u8, base: u8, y: f32| {
            me.gfx.text(label, Rect::new(lx, y, 100.0, 30.0), Font::Ui, 13.0, 400, Align::Left, t.text2);
            let mut x = fx;
            for (i, o) in opts.iter().enumerate() {
                let bw = me.gfx.measure(o, Font::Ui, 13.0, 400) + 24.0;
                me.button(Rect::new(x, y, bw, 30.0), o, 0, if on as usize == i { crate::paint::Btn::Accent } else { crate::paint::Btn::Std }, Hit::Dlg(base + i as u8), t);
                x += bw + 6.0;
            }
        };
        chips(self, "Format", &["ZIP", "7z", "tar.gz", "tar.zst"], fmt, 60, y);
        y += 42.0;
        chips(self, "Level", &["Store", "Fast", "Normal", "Smallest"], level, 64, y);
        y += 42.0;
        chips(self, "Split", &["No", "100 MB", "1 GB", "4 GB"], split, 75, y);
        y += 50.0;
        if pw_on {
            self.gfx.fill(Rect::new(lx, y - 8.0, w - 48.0, 1.0), t.divider);
            self.gfx.text("Optional AES-256 password. A lost password cannot be recovered.", Rect::new(lx, y, w - 48.0, 18.0), Font::Ui, 12.0, 400, Align::Left, t.text3);
            y += 24.0;
            field(self, "Password", &pw1, focus == 1, 72, y, "");
            y += 42.0;
            field(self, "Again", &pw2, focus == 2, 73, y, "");
            y += 40.0;
            let row = |me: &mut Self, on: bool, label: &str, hit: u8, x: f32, y: f32| -> f32 {
                let lw = me.gfx.measure(label, Font::Ui, 13.0, 400);
                let cr = Rect::new(x, y, 28.0 + lw + 4.0, 24.0);
                me.gfx.glyph(if on { 0xE73A } else { 0xE739 }, Rect::new(cr.x, cr.y, 20.0, 24.0), 16.0, if on { t.accent_text } else { t.text2 });
                me.gfx.text(label, Rect::new(cr.x + 28.0, cr.y, lw + 4.0, 24.0), Font::Ui, 13.0, 400, Align::Left, t.text);
                me.hit(cr, Hit::Dlg(hit));
                cr.r() + 24.0
            };
            let nx = row(self, show, "Show password", 74, fx, y);
            if fmt == 1 {
                row(self, names, "Encrypt file names", 68, nx, y);
            }
            y += 30.0;
        }
        if let Err(why) = ready {
            // only once there is something to complain about (an empty name at the start is not shown as an error)
            if !(why.starts_with("Type a name") && name_f.text.is_empty()) {
                self.gfx.text(why, Rect::new(lx, y, w - 48.0, 18.0), Font::Ui, 12.0, 400, Align::Left, t.warn);
            }
        }
        let bw = 110.0;
        self.button(Rect::new(r.r() - 24.0 - bw, r.b() - 24.0 - 32.0, bw, 32.0), "Compress", 0, if ready.is_ok() { crate::paint::Btn::Accent } else { crate::paint::Btn::Disabled }, Hit::Dlg(70), t);
        self.button(Rect::new(r.r() - 24.0 - 2.0 * bw - 8.0, r.b() - 24.0 - 32.0, bw, 32.0), "Cancel", 0, crate::paint::Btn::Std, Hit::Dlg(69), t);
        self.gfx.pop_xf();
        self.gfx.pop_layer();
    }

    // ------------------------------------------------------------------ confirm box
    pub fn paint_confirm(&mut self, t: &crate::theme::Theme) {
        let Some((msg, act)) = self.confirm.clone() else { return };
        use crate::gfx::{Align, Font};
        self.gfx.fill(Rect::new(0.0, 0.0, self.w, self.h), t.scrim);
        self.hit(Rect::new(0.0, 0.0, self.w, self.h), Hit::Block);
        let w = 420.0;
        let r = Rect::new((self.w - w) / 2.0, (self.h - 170.0) / 2.0, w, 170.0);
        self.card(r, crate::theme::R_MENU, t, true);
        self.hit(r, Hit::Block);
        let title = match act {
            Act::DeleteForGood => "Delete for good",
            Act::EmptyBin => "Empty Recycle Bin",
            Act::LibRemove => "Remove library",
            _ => "Delete",
        };
        self.gfx.text(title, Rect::new(r.x + 24.0, r.y + 20.0, w - 48.0, 28.0), Font::Display, 20.0, 600, Align::Left, t.text);
        self.gfx.para(&msg, Rect::new(r.x + 24.0, r.y + 58.0, w - 48.0, 44.0), Font::Ui, 13.0, 400, Align::Left, t.text2, 20.0, false, 2);
        let bw = 100.0;
        self.button(Rect::new(r.r() - 24.0 - bw, r.b() - 24.0 - 32.0, bw, 32.0), match act { Act::EmptyBin => "Empty", Act::LibRemove => "Remove", _ => "Delete" }, 0, if act == Act::LibRemove { crate::paint::Btn::Accent } else { crate::paint::Btn::Danger }, Hit::Dlg(41), t);
        self.button(Rect::new(r.r() - 24.0 - 2.0 * bw - 8.0, r.b() - 24.0 - 32.0, bw, 32.0), "Cancel", 0, crate::paint::Btn::Std, Hit::Dlg(40), t);
    }
}

/// "my.report.zip" -> "my.report"; "a.tar.gz" -> "a" (double archive extensions go together).
/// Windows' folder picker (modal: call it off the UI thread). `owner` is the window it belongs to.
pub fn pick_folder(owner: isize, title: &str) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let o = d.GetOptions().ok()?;
        d.SetOptions(o | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let t = fmcore::util::wide(title);
        let _ = d.SetTitle(windows::core::PCWSTR(t.as_ptr()));
        d.Show(Some(HWND(owner as *mut _))).ok()?;
        let name = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// The menu row that pins a folder to the sidebar, or unpins it when it is pinned already (Act::Pin toggles).
fn pin_item(p: Option<&Path>) -> MItem {
    let pinned = p.map(|p| fmcore::pins::pins().iter().any(|x| fmcore::util::path_eq(Path::new(&x.path), p))).unwrap_or(false);
    if pinned { MItem::new("Unpin from sidebar", 0xE77A, Act::Pin) } else { MItem::new("Pin to sidebar", 0xE718, Act::Pin) }
}

pub fn archive_stem(name: &str) -> String {
    // a part of a multi-part set names the whole set: "game.part07.rar", "game.7z.003", "game.z02", "game.r11" -> "game"
    let mut name = name;
    let low0 = name.to_lowercase();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some((head, ext)) = low0.rsplit_once('.') {
        if digits(ext) && head.contains('.') {
            name = &name[..head.len()];
        } else if (ext.len() == 3 && (ext.starts_with('r') || ext.starts_with('z')) && digits(&ext[1..])) && !head.is_empty() {
            return name[..head.len()].to_string();
        } else if ext == "rar"
            && let Some((h2, part)) = head.rsplit_once('.')
            && part.strip_prefix("part").is_some_and(digits)
        {
            return name[..h2.len()].to_string();
        }
    }
    let low = name.to_lowercase();
    for two in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tar.lz4"] {
        if low.ends_with(two) {
            return name[..name.len() - two.len()].to_string();
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 => name[..i].to_string(),
        _ => name.to_string(),
    }
}

fn clean(s: &str) -> String {
    let s = s.replace("&&", "\u{1}").replace('&', "").replace('\u{1}', "&");
    // no dots at the end: in a menu they read as a cut-off name (Sajjad, 2026-12-15)
    s.split('\t').next().unwrap_or("").trim().trim_end_matches(['.', '\u{2026}']).trim_end().to_string()
}

/// A shell entry whose own text ends with dots (it opens a window).
fn opens_dialog(raw: &str) -> bool {
    let s = raw.split('\t').next().unwrap_or("").trim_end();
    s.ends_with("...") || s.ends_with('\u{2026}')
}

fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out += &rest[..i];
        let after = &rest[i + 1..];
        if let Some(j) = after.find('%') {
            let name = &after[..j];
            out += &std::env::var(name).unwrap_or_else(|_| format!("%{name}%"));
            rest = &after[j + 1..];
        } else {
            out += &rest[i..];
            rest = "";
        }
    }
    out + rest
}

/// Subsequence match: (score, matched char indices). Empty query matches everything.
pub fn fuzzy(label: &str, q: &str) -> Option<(i32, Vec<usize>)> {
    if q.is_empty() {
        return Some((0, vec![]));
    }
    let l: Vec<char> = label.to_lowercase().chars().collect();
    let qc: Vec<char> = q.chars().filter(|c| !c.is_whitespace()).collect();
    let mut hl = vec![];
    let mut j = 0;
    let mut score = 0;
    let mut prev: Option<usize> = None;
    for (i, c) in l.iter().enumerate() {
        if j < qc.len() && *c == qc[j] {
            hl.push(i);
            score += if prev == Some(i.wrapping_sub(1)) { 5 } else { 1 };
            if i == 0 || matches!(l[i - 1], ' ' | '\\' | '-' | '_' | '.') {
                score += 3;
            }
            prev = Some(i);
            j += 1;
        }
    }
    (j == qc.len()).then_some((score - l.len() as i32 / 8, hl))
}

/// The "Open with" submenu: the apps that open the file, then the shell's own entries (Terminal, VS Code, Git,
/// 7-Zip, Send to ...) with their icons; our own items are not repeated. While they load: one "Loading..." row.
/// A shell entry that starts an app on the item ("Open in Terminal", "Open with VS Code", "Edit in Notepad",
/// "Git Bash here", "Ask ChatGPT"): it belongs in "Open with"; every other verb goes to "More options".
fn app_like(text: &str) -> bool {
    let t = text.to_lowercase();
    if t.starts_with("scan") || t.starts_with("restore") || t.starts_with("add to") || t.starts_with("print") {
        return false;
    }
    t.starts_with("open") || t.contains(" with ") || t.contains(" in ") || t.starts_with("git ") || t.contains("chatgpt") || t.contains("claude") || t.contains("terminal")
}

/// "More options ›": our own less used entries (Compress, Pin, shortcuts), there at once, then the shell's other
/// verbs (Print, Edit, Restore previous versions ...) and its submenus (Send to, 7-Zip ...), loaded with the menu.
pub fn more_items(m: &CtxMenu) -> Vec<MItem> {
    let (mut v, rest): (Vec<MItem>, Vec<MItem>) = m.more.iter().cloned().partition(|i| matches!(i.act, Act::Zip | Act::CompressDlg));
    // WinRAR's own Add window, when WinRAR is installed and the items are real files (not inside an archive)
    if !m.bg
        && m.paths.first().is_some_and(|p| p.exists())
        && let Some(exe) = fmcore::zip::winrar_exe()
    {
        static ICON: std::sync::OnceLock<Option<std::sync::Arc<fmcore::menu::Icon>>> = std::sync::OnceLock::new();
        let mut it = MItem::new("Compress to RAR", 0xF012, Act::CompressRar);
        it.icon = ICON.get_or_init(|| fmcore::menu::extract_icon(&exe.to_string_lossy(), 0, 32).map(std::sync::Arc::new)).clone();
        v.push(it);
    }
    let shell = if m.loading {
        let mut l = MItem::new("Loading", 0, Act::None);
        l.enabled = false;
        vec![l]
    } else {
        shell_rows(m, true)
    };
    // one line between the groups
    for mut group in [rest, shell] {
        if let Some(f) = group.first_mut() {
            f.sep = !v.is_empty();
        }
        v.append(&mut group);
    }
    if v.is_empty() {
        let mut n = MItem::new("Nothing more for this item", 0, Act::None);
        n.enabled = false;
        v.push(n);
    }
    v
}

/// The taskbar jump list follows the pinned folders (in the background; test windows leave it alone).
fn refresh_jump_list() {
    if std::env::var("WFILES_TEST").is_err() {
        std::thread::spawn(|| {
            if let Ok(exe) = std::env::current_exe() {
                let _ = fmcore::jumplist::update(&exe);
            }
        });
    }
}

/// "Open in Windows File Explorer" with File Explorer's own icon (from explorer.exe, drawn like the shell's icons).
fn explorer_item() -> MItem {
    static ICON: std::sync::OnceLock<Option<std::sync::Arc<fmcore::menu::Icon>>> = std::sync::OnceLock::new();
    let mut it = MItem::new("Open in Windows File Explorer", 0xEC50, Act::OpenInExplorer);
    it.icon = ICON
        .get_or_init(|| {
            let exe = format!(r"{}\explorer.exe", std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
            fmcore::menu::extract_icon(&exe, 0, 32).map(std::sync::Arc::new)
        })
        .clone();
    it
}

// "openinexplorer" / "openinwfiles": our own registry verbs; the menu has its own "Open in Windows File Explorer"
const SKIP_VERBS: &[&str] = &["openinexplorer", "openinwfiles", "open", "opennew", "cut", "copy", "paste", "delete", "rename", "properties", "link", "pintohome", "openas", "explore", "opencontaining", "copyaspath", "pintostartscreen", "windows.share", "share", "find"];
const SKIP_TEXT: &[&str] = &["extract all...", "extract all", "open", "cut", "copy", "paste", "delete", "rename", "properties", "create shortcut", "open with", "pin to quick access", "copy as path", "open in new window", "open in new tab", "share", "pin to start", "open file location"];

/// The shell's entries for "Open with" (`more` false: app launchers) or "More options" (`more` true: the rest,
/// and its submenus as "Group › entry"). Entries that only repeat an app of "Open with" are left out.
fn shell_rows(m: &CtxMenu, more: bool) -> Vec<MItem> {
    let mut v: Vec<MItem> = vec![];
    let mut seen: std::collections::HashSet<String> = m.apps.iter().map(|a| a.0.ui_name.to_lowercase()).collect();
    let apps_low: Vec<String> = m.apps.iter().map(|a| a.0.ui_name.to_lowercase()).collect();
    let repeats = |text: &str| {
        let t = text.to_lowercase();
        let rest = ["open with ", "edit in ", "edit with "].iter().find_map(|p| t.strip_prefix(p)).unwrap_or("");
        // "VS Code" is "Visual Studio Code"
        let long = rest.strip_prefix("vs ").map(|x| format!("visual studio {x}")).unwrap_or_else(|| rest.to_string());
        !rest.is_empty() && apps_low.iter().any(|a| a == rest || a.starts_with(rest) || *a == long)
    };
    // Run as administrator is already at the top of the menu: not again in More options
    let runas_top = m.items.iter().any(|i| matches!(i.act, Act::RunAsAdmin));
    let keep = |s: &fmcore::menu::MenuItem, text: &str| !(text.is_empty() || (runas_top && s.verb.eq_ignore_ascii_case("runas")) || SKIP_VERBS.contains(&s.verb.to_lowercase().as_str()) || SKIP_TEXT.contains(&text.to_lowercase().as_str()) || (!s.enabled && opens_dialog(&s.text)));
    for s in m.shell.iter().filter(|s| s.parent.is_empty()) {
        let text = clean(&s.text);
        if !keep(s, &text) || repeats(&text) || app_like(&text) == more || !seen.insert(text.to_lowercase()) {
            continue;
        }
        let mut it = MItem::new(&text, 0, Act::None);
        it.shell = Some(if s.verb.is_empty() { s.text.clone() } else { s.verb.clone() });
        it.enabled = s.enabled;
        it.icon = s.icon.clone().map(std::sync::Arc::new);
        it.value = -1;
        v.push(it);
    }
    if !more {
        return v;
    }
    let mut groups: Vec<String> = vec![];
    for s in m.shell.iter().filter(|s| !s.parent.is_empty() && !s.parent.contains(" > ")) {
        if !groups.contains(&s.parent) && !SKIP_TEXT.contains(&clean(&s.parent).to_lowercase().as_str()) {
            groups.push(s.parent.clone());
        }
    }
    for g in groups {
        let mut first = true;
        for s in m.shell.iter().filter(|s| s.parent == g) {
            let text = clean(&s.text);
            if !keep(s, &text) {
                continue;
            }
            let mut it = MItem::new(&format!("{} \u{203A} {text}", clean(&g)), 0, Act::None);
            it.shell = Some(if s.verb.is_empty() { s.text.clone() } else { s.verb.clone() });
            it.enabled = s.enabled;
            it.icon = s.icon.clone().map(std::sync::Arc::new);
            it.value = -1;
            it.sep = first && !v.is_empty();
            first = false;
            v.push(it);
        }
    }
    v
}

pub fn open_with_items(m: &CtxMenu) -> Vec<MItem> {
    if m.loading {
        let mut l = MItem::new("Loading", 0, Act::None);
        l.enabled = false;
        return vec![l];
    }
    let mut v: Vec<MItem> = vec![];
    let mut seen = std::collections::HashSet::new();
    let file = m.paths.len() == 1 && m.paths[0].is_file();
    let ext = m.paths.first().map(|p| fmcore::shell::ext_key(&fmcore::util::ext_of(&p.to_string_lossy()))).unwrap_or_default();
    // the default is the one Windows uses (it changes only in Windows' own dialog)
    let def = |h: &fmcore::shell::Handler| h.default;
    // a stable order (Windows' default first, as Windows lists it): pinning never moves rows under the pointer
    for i in 0..m.apps.len() {
        let (h, icon) = &m.apps[i];
        if !seen.insert(h.ui_name.to_lowercase()) {
            continue;
        }
        let mut it = MItem::new(&h.ui_name, 0, Act::None);
        it.value = i as i64;
        it.icon = icon.clone();
        if def(h) {
            it.checked = true;
            it.keys = "Default".into();
        }
        if file {
            it.pin = Some(format!("Set the default app for {ext} files (Windows)"));
        }
        v.push(it);
    }
    // the shell's app launchers (Terminal, VS Code, Git ...); other verbs live in "More options"
    let mut rows = shell_rows(m, false);
    if let Some(f) = rows.first_mut() {
        f.sep = !v.is_empty();
    }
    v.extend(rows);
    if v.is_empty() {
        let mut n = MItem::new("No apps found", 0, Act::None);
        n.enabled = false;
        v.push(n);
    }
    if file {
        let mut w = MItem::new("Choose default app", 0xE713, Act::None).sep();
        w.value = -2;
        v.push(w);
    }
    v
}

pub fn show_open_with(a: &mut App) {
    let r = Rect::new(a.mx, a.my, 1.0, 1.0);
    a.open_drop(DropKind::OpenWith, r, 260.0);
}

fn case_style(words: &[String], style: usize) -> String {
    match style {
        0 => words.iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("-"),
        1 => words.iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("_"),
        2 => words.iter().map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()).unwrap_or_default()
        }).collect::<Vec<_>>().join(" "),
        _ => words.iter().enumerate().map(|(i, w)| {
            let lw = w.to_lowercase();
            if i == 0 { lw } else { let mut c = lw.chars(); c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default() }
        }).collect(),
    }
}

/// Live preview of the batch rename: rows (old, new, changed range) and the clash check.
pub fn rename_preview(a: &mut App) {
    let Some(r) = a.rename.as_mut() else { return };
    let start: usize = r.start.text.parse().unwrap_or(1);
    let mut rows = vec![];
    for (k, it) in r.items.iter().enumerate() {
        let (stem, ext) = match it.name.rfind('.') {
            Some(i) if i > 0 && !it.is_dir => (it.name[..i].to_string(), it.name[i + 1..].to_string()),
            _ => (it.name.clone(), String::new()),
        };
        let n = format!("{:0width$}", start + k, width = r.digits);
        let date = crate::fmt::date_ymd(it.modified);
        let new_stem = match r.mode {
            0 => {
                let p = if r.pattern.text.is_empty() { "{name}".to_string() } else { r.pattern.text.clone() };
                p.replace("{name}", &stem).replace("{n}", &n).replace("{date}", &date).replace("{ext}", &ext)
            }
            1 => {
                if r.find.text.is_empty() {
                    stem.clone()
                } else {
                    let lower = stem.to_lowercase();
                    let f = r.find.text.to_lowercase();
                    let mut out = String::new();
                    let mut i = 0;
                    while let Some(j) = lower[i..].find(&f) {
                        out += &stem[i..i + j];
                        out += &r.repl.text;
                        i += j + f.len();
                    }
                    out + &stem[i..]
                }
            }
            2 => {
                let p = if r.pattern.text.is_empty() || r.pattern.text == "{name}" { "{n}".to_string() } else { r.pattern.text.clone() };
                p.replace("{name}", &stem).replace("{n}", &n).replace("{date}", &date).replace("{ext}", &ext)
            }
            _ => match &r.ai {
                Some(names) if k < names.len() => {
                    let words: Vec<String> = names[k].split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_string()).collect();
                    case_style(&words, r.style)
                }
                _ => {
                    rows.clear();
                    break;
                }
            },
        };
        let had_ext_tok = r.mode == 0 && r.pattern.text.contains("{ext}");
        let new = if ext.is_empty() || had_ext_tok { new_stem.clone() } else { format!("{new_stem}.{ext}") };
        // the changed part, for the accent colour
        let common = stem.chars().zip(new_stem.chars()).take_while(|(a, b)| a == b).count();
        let s16 = new_stem.chars().take(common).map(|c| c.len_utf16()).sum::<usize>() as u32;
        let l16 = new_stem.chars().skip(common).map(|c| c.len_utf16()).sum::<usize>() as u32;
        rows.push((it.name.clone(), new, (l16 > 0).then_some((s16, l16))));
    }
    // clash check: duplicates in the batch, bad names, names taken by files outside the batch
    let mut problem = None;
    let mut seen = std::collections::HashSet::new();
    let batch: std::collections::HashSet<String> = r.items.iter().map(|i| i.name.to_lowercase()).collect();
    for ((_, new, _), it) in rows.iter().zip(r.items.iter()) {
        if let Err(e) = fmcore::ops::check_name(new) {
            problem = Some(e);
            break;
        }
        if !seen.insert(new.to_lowercase()) {
            problem = Some(format!("Two items would be called \u{201C}{new}\u{201D}"));
            break;
        }
        let target = it.path.with_file_name(new);
        if !batch.contains(&new.to_lowercase()) && target.exists() {
            problem = Some(format!("\u{201C}{new}\u{201D} already exists"));
            break;
        }
    }
    r.rows = rows;
    r.problem = problem;
}


// ---------------------------------------------------------------------- drag and drop into the window
/// `a` is `base` or inside it (case-insensitive, whole folder names).
fn path_within(a: &Path, base: &Path) -> bool {
    let a = a.to_string_lossy().to_lowercase();
    let b = base.to_string_lossy().to_lowercase();
    let (a, b) = (a.trim_end_matches('\\'), b.trim_end_matches('\\'));
    a == b || (a.len() > b.len() && a.starts_with(b) && a.as_bytes()[b.len()] == b'\\')
}

impl App {
    /// What a drop at (x, y) (DIPs) meets: the target that lights up (folder row / tile, sidebar place, tab, address
    /// crumb) with its folder, and where the files would go (the lit folder, else the pane's own folder).
    fn drop_place(&self, x: f32, y: f32) -> (Hit, Option<PathBuf>, Option<PathBuf>) {
        let h = self.hit_at(x, y);
        let lit = |p: PathBuf| (h, Some(p.clone()), Some(p));
        let none = (Hit::None, None, None);
        match h {
            Hit::Row(p, i) => {
                let pane = &self.tab().panes[p];
                match pane.rows().get(i) {
                    Some(it) if it.is_dir && it.recycled.is_none() && !it.path.to_string_lossy().starts_with("::") => lit(it.path.clone()),
                    // a file: into the folder shown (search results are spread over many folders: nowhere)
                    _ if !pane.searching() => (Hit::None, None, pane.dir()),
                    _ => none,
                }
            }
            Hit::ListBg(p) | Hit::PaneHead(p) | Hit::Header(p, _) | Hit::HeaderBg(p) | Hit::ColEdge(p, _) | Hit::Scroll(p) | Hit::HScroll(p) => {
                let pane = &self.tab().panes[p];
                (Hit::None, None, if pane.searching() { None } else { pane.dir() })
            }
            Hit::Side(i) if i != usize::MAX => {
                let (sn, dn) = (self.side.len(), self.drives.len());
                let p = if i < sn {
                    self.side[i].3.path().map(|p| p.to_path_buf())
                } else if i < sn + dn {
                    Some(PathBuf::from(&self.drives[i - sn].root))
                } else {
                    self.recent.get(i - sn - dn).map(|r| PathBuf::from(&r.target)).filter(|p| p.is_dir()).or_else(|| self.frequent.get(i - sn - dn - self.recent.len()).cloned())
                };
                p.map(lit).unwrap_or(none)
            }
            // a tab lights even without a folder (This PC): resting on it opens it
            Hit::Tab(i) | Hit::TabClose(i) => {
                let d = self.tabs.get(i).and_then(|t| t.pane().dir());
                (Hit::Tab(i), d.clone(), d)
            }
            Hit::Crumb(i) => match self.crumbs_pub().get(i) {
                Some((_, Loc::Folder(p))) => lit(p.clone()),
                _ => none,
            },
            _ => none,
        }
    }

    /// Near the top or bottom edge of a list while dragging: scroll it (Explorer does), a step per drag event.
    fn drag_edge_scroll(&mut self, x: f32, y: f32) {
        let t = self.cur;
        let geoms = pane_geoms(self, t);
        for (p, g) in geoms.iter().enumerate() {
            let l = g.list;
            if x < l.x || x > l.r() || l.h < 90.0 || y < l.y || y > l.b() {
                continue;
            }
            const ZONE: f32 = 32.0;
            let step = if y < l.y + ZONE {
                -(4.0 + 14.0 * (l.y + ZONE - y) / ZONE)
            } else if y > l.b() - ZONE {
                4.0 + 14.0 * (y - (l.b() - ZONE)) / ZONE
            } else {
                0.0
            };
            if step != 0.0 {
                let max = (content_h(self, t, p) - l.h).max(0.0);
                let pane = &mut self.tabs[t].panes[p];
                let s = (pane.scroll + step).clamp(0.0, max);
                if s != pane.scroll {
                    pane.scroll = s;
                    pane.sf.set(s);
                    self.invalidate();
                }
            }
        }
    }

    /// Files are dragged at (x, y) DIPs (from another app, our own drag, or a test drag): light the target and pick
    /// the effect by Explorer's rule (Shift moves, Ctrl copies, else move on the same drive and copy across drives),
    /// within what the source allows. Returns 0 none, 1 copy, 2 move.
    pub fn drag_move(&mut self, x: f32, y: f32, keys: u32, allowed: u32) -> u32 {
        if self.drag_in.is_none() {
            return 0;
        }
        let (hl, target, dest) = self.drop_place(x, y);
        self.drag_edge_scroll(x, y);
        let cur = self.cur;
        let Some(d) = self.drag_in.as_mut() else { return 0 };
        d.x = x;
        d.y = y;
        let mut rest_on_tab = false;
        if d.hl != hl {
            d.hl = hl;
            d.hl_at = Instant::now();
            rest_on_tab = matches!(hl, Hit::Tab(i) if i != cur);
        }
        d.target = target;
        d.dest = dest.clone();
        let ok = dest.as_ref().map(|dd| !d.paths.iter().any(|p| path_within(dd, p) || p.parent().map(|pp| fmcore::util::path_eq(pp, dd)).unwrap_or(false) && keys & 0x8 == 0)).unwrap_or(false);
        let want = if !ok {
            0
        } else if keys & 0x4 != 0 {
            2
        } else if keys & 0x8 != 0 {
            1
        } else if d.paths.first().zip(dest.as_ref()).map(|(a, b)| fmcore::util::same_volume(a, b)).unwrap_or(false) {
            2
        } else {
            1
        };
        // the source decides what is possible (a read-only source may allow only copy)
        let e = if want == 0 || want & allowed != 0 {
            want
        } else if allowed & 1 != 0 {
            1
        } else if allowed & 2 != 0 {
            2
        } else {
            0
        };
        d.effect = e;
        if rest_on_tab {
            self.timer(T_DRAGTAB, 650);
        }
        self.drop_f.only((hl != Hit::None).then_some(hl));
        self.anim();
        self.invalidate();
        e
    }

    /// The drag ends over the window at (x, y): queue the copy / move into the target folder.
    pub fn drag_drop(&mut self, x: f32, y: f32, keys: u32, allowed: u32) -> u32 {
        let e = self.drag_move(x, y, keys, allowed);
        self.drag_end();
        let Some(d) = self.drag_in.take() else { return 0 };
        if e == 0 {
            return 0;
        }
        if let Some(dest) = d.dest {
            jobs::add(&self.jobs, if e == 2 { jobs::Kind::Move } else { jobs::Kind::Copy }, d.paths, dest);
        }
        e
    }

    /// The drag left the window or ended: the lit target fades out.
    fn drag_end(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_DRAGTAB);
        }
        self.drop_f.only(None);
        self.anim();
        self.invalidate();
    }

    /// A drag rested on another tab: open it (its folders become drop targets).
    pub fn drag_rest_on_tab(&mut self) {
        if let Some(Hit::Tab(i)) = self.drag_in.as_ref().map(|d| d.hl)
            && i != self.cur
            && i < self.tabs.len()
        {
            self.select_tab(i);
            self.invalidate();
        }
    }

    /// Screen pixels to window DIPs.
    fn screen_dip(&self, x: i32, y: i32) -> (f32, f32) {
        let mut pt = POINT { x, y };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut pt);
        }
        let s = self.scale();
        (pt.x as f32 / s, pt.y as f32 / s)
    }

    /// Ctrl / Shift of a test drag as OLE key bits (MK_CONTROL 0x8, MK_SHIFT 0x4, left button 0x1).
    fn test_keys(&self) -> u32 {
        let (c, s) = self.key_mods();
        1 | if c { 0x8 } else { 0 } | if s { 0x4 } else { 0 }
    }
}

impl crate::dnd::Sink for App {
    fn drag_enter(&mut self, paths: Vec<PathBuf>, x: i32, y: i32, keys: u32, allowed: u32, image: bool) -> u32 {
        self.drag_in = Some(DragIn { paths, x: 0.0, y: 0.0, target: None, dest: None, effect: 0, image, hl: Hit::None, hl_at: Instant::now(), internal: false });
        self.drag_over(x, y, keys, allowed)
    }
    fn drag_over(&mut self, x: i32, y: i32, keys: u32, allowed: u32) -> u32 {
        let (fx, fy) = self.screen_dip(x, y);
        self.drag_move(fx, fy, keys, allowed)
    }
    fn drag_leave(&mut self) {
        self.drag_in = None;
        self.drag_end();
    }
    fn drop_files(&mut self, x: i32, y: i32, keys: u32, allowed: u32) -> u32 {
        let (fx, fy) = self.screen_dip(x, y);
        let e = self.drag_drop(fx, fy, keys, allowed);
        // we did the move ourselves through the queue: tell another app's drag it was a copy so it deletes nothing
        if e == 2 && !self.dragging_out { 1 } else { e }
    }
    fn drop_name(&self) -> String {
        self.drag_in.as_ref().and_then(|d| d.dest.as_ref()).map(|p| folder_title(p)).unwrap_or_default()
    }
}

/// Characters a file name cannot hold: typing or pasting one into the rename box shows the tip instead.
const NAME_BAD: &str = "\\/:*?\"<>|";

/// One key in a text box: the clipboard keys first (Ctrl+C / X / V, Ctrl+Insert, Shift+Insert, Shift+Delete with a
/// selection, as in the EDIT control), then the box's own editing keys. `bad` = characters a paste leaves out.
/// Returns (the key was used, a pasted character was left out).
pub(crate) fn edit_key(hwnd: HWND, f: &mut Field, vk: u16, ctrl: bool, shift: bool, bad: &str) -> (bool, bool) {
    let copy = ctrl && !shift && (vk == 0x43 || vk == 0x2D);
    let cut = (ctrl && !shift && vk == 0x58) || (shift && !ctrl && vk == 0x2E && f.has_sel());
    let paste = (ctrl && !shift && vk == 0x56) || (shift && !ctrl && vk == 0x2D);
    if copy || cut {
        if f.has_sel() {
            crate::dnd::set_clipboard_text(hwnd, &f.selected());
            if cut {
                f.delete_sel();
            }
        }
        return (true, false);
    }
    if paste {
        let Some(s) = crate::dnd::clipboard_text(hwnd) else { return (true, false) };
        let kept: String = s.chars().filter(|c| !bad.contains(*c)).collect();
        let refused = kept.len() != s.len();
        f.insert(&kept);
        return (true, refused);
    }
    (f.key(vk, ctrl, shift), false)
}

// ---------------------------------------------------------------------- `wfm gui ...`
pub(crate) fn parse_keys(s: &str) -> Option<(u16, bool, bool, bool)> {
    let (mut c, mut sh, mut alt) = (false, false, false);
    let mut vk = 0u16;
    for part in s.to_lowercase().split('+') {
        match part {
            "ctrl" | "control" => c = true,
            "shift" => sh = true,
            "alt" => alt = true,
            "enter" | "return" => vk = 0x0D,
            "esc" | "escape" => vk = 0x1B,
            "space" => vk = 0x20,
            "tab" => vk = 0x09,
            "backspace" => vk = 0x08,
            "delete" | "del" => vk = 0x2E,
            "insert" | "ins" => vk = 0x2D,
            "left" => vk = 0x25,
            "up" => vk = 0x26,
            "right" => vk = 0x27,
            "down" => vk = 0x28,
            "home" => vk = 0x24,
            "end" => vk = 0x23,
            "pageup" => vk = 0x21,
            "pagedown" => vk = 0x22,
            "`" => vk = 0xC0,
            "plus" | "=" => vk = 0xBB,
            "minus" | "-" => vk = 0xBD,
            "," => vk = 0xBC,
            f if f.starts_with('f') && f.len() > 1 && f[1..].parse::<u16>().is_ok() => vk = 0x6F + f[1..].parse::<u16>().unwrap(),
            k if k.len() == 1 => vk = k.chars().next().unwrap().to_ascii_uppercase() as u16,
            _ => return None,
        }
    }
    (vk != 0).then_some((vk, c, sh, alt))
}

pub fn ipc(a: &mut App, line: &str) -> String {
    let line = line.trim();
    a.synthetic = true;
    let r = ipc_inner(a, line);
    a.synthetic = false;
    r
}

fn ipc_inner(a: &mut App, line: &str) -> String {
    let (cmd, arg) = line.split_once(' ').map(|(c, r)| (c, r.trim())).unwrap_or((line, ""));
    let ok = || json!({"ok": true}).to_string();
    let err = |e: &str| json!({"ok": false, "error": e}).to_string();
    let num = |s: &str| s.parse::<f32>().ok();
    let r = match cmd {
        "state" => return a.state_json().to_string(),
        // hits [FILTER]: the clickable places of the last frame (DIPs), for tests that click or drag by name
        "hits" => {
            let v: Vec<_> = a.hits.iter().map(|(r, h)| (format!("{h:?}"), r)).filter(|(n, _)| arg.is_empty() || n.contains(arg)).map(|(n, r)| json!({"hit": n, "x": r.x, "y": r.y, "w": r.w, "h": r.h})).collect();
            return json!({"ok": true, "hits": v}).to_string();
        }
        // a second RustFileExplorer.exe start (a folder opened from the desktop, Win+E ...) hands its folder over and
        // then asks for the window: restored and in front, never left minimized behind other windows
        "activate" => {
            unsafe {
                use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
                let h = a.hwnd;
                let _ = ShowWindow(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
                if !SetForegroundWindow(h).as_bool() {
                    // the starting process allowed us, but Windows may still refuse: join the foreground thread's input
                    let ft = GetWindowThreadProcessId(GetForegroundWindow(), None);
                    let me = GetCurrentThreadId();
                    if ft != 0 && ft != me {
                        let _ = AttachThreadInput(me, ft, true);
                        let _ = BringWindowToTop(h);
                        let _ = SetForegroundWindow(h);
                        let _ = AttachThreadInput(me, ft, false);
                    }
                }
            }
            ok()
        }
        "open" | "go" => {
            let p = PathBuf::from(arg.trim_matches('"'));
            if let Some(l) = crate::model::special_loc(arg) {
                a.go(l);
            } else if p.is_dir() {
                a.go(Loc::Folder(fmcore::util::abs(&p)));
            } else if p.is_file() {
                a.go(Loc::Folder(p.parent().unwrap().to_path_buf()));
                a.pane_mut().want = Some(p);
            } else {
                return err("not found");
            }
            ok()
        }
        "search" => {
            a.end_search();
            a.search_mode(arg);
            a.start_search();
            ok()
        }
        "scope" => {
            if let Some(s) = a.pane_mut().search.as_mut() {
                s.pc = arg == "pc";
            }
            a.start_search();
            ok()
        }
        "filter" => {
            // filter type|size|date N
            let mut it = arg.split_whitespace();
            let (k, v) = (it.next().unwrap_or(""), it.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0));
            if let Some(s) = a.pane_mut().search.as_mut() {
                match k {
                    "type" => s.ftype = v.min(TYPES.len() - 1),
                    "size" => s.fsize = v.min(SIZES.len() - 1),
                    _ => s.fdate = v.min(DATES.len() - 1),
                }
            }
            a.start_search();
            ok()
        }
        "select" => {
            let names: Vec<String> = arg.split('|').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
            let p = a.tab().active;
            let pane = a.pane_mut();
            pane.sel.clear();
            let mut first = None;
            for (i, r) in pane.rows().clone().iter().enumerate() {
                if names.contains(&r.name.to_lowercase()) || names.iter().any(|n| n.parse::<usize>().ok() == Some(i)) {
                    pane.sel.insert(r.path.clone());
                    first.get_or_insert(i);
                }
            }
            if let Some(i) = first {
                pane.focus = Some(i);
                pane.anchor = Some(i);
                let t = a.cur;
                a.scroll_to(t, p, i);
            }
            json!({"ok": true, "selected": a.pane().sel.len()}).to_string()
        }
        "select-all" => {
            a.act(Act::SelectAll);
            ok()
        }
        "clear" => {
            a.pane_mut().sel.clear();
            ok()
        }
        "tab" => {
            let mut it = arg.split_whitespace();
            match it.next() {
                Some("new") => {
                    let rest: Vec<&str> = it.collect();
                    let p = rest.join(" ");
                    // "/select,<item>" or a file: the item's folder with the item selected
                    let item = p.strip_prefix("/select,").map(PathBuf::from).or_else(|| Some(PathBuf::from(&p)).filter(|f| f.is_file()));
                    if let Some(item) = item.filter(|i| i.exists() && i.parent().is_some()) {
                        a.new_tab(Loc::Folder(item.parent().unwrap().to_path_buf()));
                        a.pane_mut().want = Some(item);
                        return ok();
                    }
                    let loc = if p.is_empty() { a.pane().loc.clone() } else { crate::model::special_loc(&p).unwrap_or_else(|| Loc::Folder(PathBuf::from(p))) };
                    a.new_tab(loc);
                }
                Some("close") => {
                    let i = it.next().and_then(|x| x.parse().ok()).unwrap_or(a.cur);
                    a.close_tab(i);
                }
                Some(n) => match n.parse::<usize>() {
                    Ok(i) if i < a.tabs.len() => a.select_tab(i),
                    _ => return err("tab new [path] | close [N] | N"),
                },
                None => return err("tab new [path] | close [N] | N"),
            }
            ok()
        }
        "view" => {
            let Some(v) = View::from_name(arg) else { return err("view details|grid") };
            a.set_view(v);
            ok()
        }
        // details on|off|toggle: the Details pane; details edit KEY TEXT: type TEXT into that value and press Enter
        "details" => {
            match arg.split_once(' ').map(|(a, b)| (a, b.trim())).unwrap_or((arg, "")) {
                ("on", _) if !a.look.details => a.act(Act::DetailsPane),
                ("off", _) if a.look.details => a.act(Act::DetailsPane),
                ("toggle" | "", _) => a.act(Act::DetailsPane),
                ("edit", rest) => {
                    let (key, text) = rest.split_once(' ').unwrap_or((rest, ""));
                    let Some(i) = a.dp.props.iter().position(|p| p.key.eq_ignore_ascii_case(key)) else { return err("no such property in the pane") };
                    a.dp_edit_start(i);
                    let Some((_, f)) = a.dp.edit.as_mut() else { return err("that value cannot be changed") };
                    f.select_all();
                    f.insert(text);
                    a.dp_commit();
                }
                _ => {}
            }
            ok()
        }
        "split" => {
            let on = a.tab().split();
            if (arg == "on" && !on) || (arg == "off" && on) || arg.is_empty() || arg == "toggle" {
                a.toggle_split();
            }
            if arg.starts_with("on ") {
                let p = PathBuf::from(&arg[3..]);
                if !a.tab().split() {
                    a.toggle_split();
                }
                let t = a.cur;
                a.go_in(t, 1, Loc::Folder(p), true);
            }
            ok()
        }
        "pane" => {
            let i: usize = arg.parse().unwrap_or(0);
            if i < a.tab().panes.len() {
                a.tab_mut().active = i;
            }
            ok()
        }
        "preview" => {
            if a.pv.is_some() && arg != "next" && arg != "prev" {
                a.pv = None;
            } else if arg == "next" {
                a.preview_step(1);
            } else if arg == "prev" {
                a.preview_step(-1);
            } else {
                a.preview_open();
            }
            ok()
        }
        "menu" => {
            let (t, p) = (a.cur, a.tab().active);
            let g = pane_geoms(a, t)[p];
            let i = a.pane().focus.unwrap_or(0);
            let (y, h, _) = row_geom(a, t, p, i);
            let (x, y) = if arg == "bg" { (g.list.x + g.list.w * 0.5, g.list.b() - 160.0) } else { (g.list.x + 230.0, g.list.y + y - a.pane().scroll + h / 2.0) };
            a.context_menu(x, y, arg == "bg" || a.pane().sel.is_empty());
            ok()
        }
        "whatis" => {
            a.act(Act::WhatIs);
            ok()
        }
        "rename" => {
            if a.pane().sel.len() > 1 {
                a.rename_open();
                if !arg.is_empty()
                    && let Some(r) = a.rename.as_mut()
                {
                    r.pattern = Field::new(arg);
                }
                rename_preview(a);
            } else {
                a.act(Act::Rename);
            }
            ok()
        }
        "suggest" => {
            a.suggest_names();
            ok()
        }
        "settings" => {
            a.open_settings();
            // settings CATEGORY: one of the pages (general, appearance, libraries, search, updates or its number)
            if !arg.is_empty() {
                match crate::app::SET_CATS.iter().position(|c| c.0.to_lowercase().starts_with(&arg.to_lowercase()) || c.2 == arg).or_else(|| arg.parse::<usize>().ok().filter(|i| *i < crate::app::SET_CATS.len())) {
                    Some(i) => a.set_category(i as u8),
                    None => return err("settings [general | appearance | libraries | search | updates]"),
                }
            }
            ok()
        }
        "lib" | "libs" | "library" => return a.lib_ipc(arg),
        "sideorder" | "side-order" => return a.side_ipc(arg),
        "palette" => {
            a.palette_open(arg);
            ok()
        }
        "transfers" => {
            a.xfer_open = !a.xfer_open;
            ok()
        }
        "copy" => {
            a.act(Act::Copy);
            ok()
        }
        "cut" => {
            a.act(Act::Cut);
            ok()
        }
        "paste" => {
            a.act(Act::Paste);
            ok()
        }
        "delete" => {
            a.act(Act::Delete);
            ok()
        }
        "undo" => {
            a.undo();
            ok()
        }
        "copy-to" | "move-to" => {
            let paths = a.pane().selected_paths();
            if paths.is_empty() {
                return err("nothing selected");
            }
            jobs::add(&a.jobs, if cmd == "move-to" { jobs::Kind::Move } else { jobs::Kind::Copy }, paths, PathBuf::from(arg));
            ok()
        }
        "pause" => {
            jobs::toggle_pause(&a.jobs, None);
            ok()
        }
        "conflict" => {
            // conflict skip|replace|keep-both [all]
            let mut it = arg.split_whitespace();
            let c = fmcore::ops::Conflict::parse(it.next().unwrap_or("skip")).unwrap_or(fmcore::ops::Conflict::Skip);
            let all = it.next() == Some("all");
            let id = a.jobs.0.lock().unwrap().jobs.iter().find(|j| j.state == jobs::State::Asking).map(|j| j.id);
            match id {
                Some(id) => {
                    jobs::decide(&a.jobs, id, 0, c, all);
                    ok()
                }
                None => err("no job is waiting for an answer"),
            }
        }
        "newfolder" => {
            let Some(d) = a.pane().dir() else { return err("not a folder") };
            let name = if arg.is_empty() { "New folder" } else { arg };
            match fmcore::ops::mkdir(&d.join(name)) {
                Ok(p) => {
                    a.pane_mut().want = Some(p);
                    a.refresh_all();
                    ok()
                }
                Err(e) => err(&e),
            }
        }
        "key" => {
            let Some((vk, c, s, al)) = parse_keys(arg) else { return err("key: e.g. ctrl+shift+n, f2, enter, esc, space, down") };
            a.key(vk, c, s, al);
            ok()
        }
        "type" => {
            for ch in arg.chars() {
                a.char_in(ch);
            }
            ok()
        }
        "click" | "dblclick" | "rclick" | "hover" => {
            let mut it = arg.split_whitespace();
            let (Some(x), Some(y)) = (it.next().and_then(num), it.next().and_then(num)) else { return err("click X Y [ctrl|shift] (DIPs)") };
            // click X Y [ctrl|shift]: the keys held during the click
            let (c, sh) = (arg.contains("ctrl"), arg.contains("shift"));
            a.mouse_move(x, y, false);
            a.test_mods = Some((c, sh));
            match cmd {
                "click" => {
                    a.mouse_down(x, y, c, sh, false);
                    a.mouse_up(x, y);
                }
                "dblclick" => {
                    a.mouse_down(x, y, c, sh, false);
                    a.mouse_up(x, y);
                    a.mouse_down(x, y, c, sh, true);
                    a.mouse_up(x, y);
                }
                "rclick" => a.right_click(x, y),
                _ => {}
            }
            a.test_mods = None;
            ok()
        }
        "drag" => {
            // drag X0 Y0 X1 Y1 [ctrl|shift] [dbl] [hold]: a synthetic mouse drag inside this window only (no real cursor)
            let v: Vec<f32> = arg.split_whitespace().filter_map(num).collect();
            if v.len() < 4 {
                return err("drag X0 Y0 X1 Y1 [ctrl|shift]");
            }
            let (c, sh) = (arg.contains("ctrl"), arg.contains("shift"));
            a.mouse_move(v[0], v[1], false);
            a.test_mods = Some((c, sh));
            a.mouse_down(v[0], v[1], c, sh, false);
            if arg.contains("dbl") {
                // the drag starts with the second press of a double-click (word selection in a text box)
                a.mouse_up(v[0], v[1]);
                a.mouse_down(v[0], v[1], c, sh, true);
            }
            let steps = 12;
            for k in 1..=steps {
                let f = k as f32 / steps as f32;
                a.mouse_move(v[0] + (v[2] - v[0]) * f, v[1] + (v[3] - v[1]) * f, true);
            }
            let held = arg.contains("hold");
            if !held {
                a.mouse_up(v[2], v[3]);
                a.test_mods = None;
            }
            json!({"ok": true, "selected": a.pane().sel.len(), "marquee": a.marquee.is_some()}).to_string()
        }
        "wheel" => {
            // wheel X Y NOTCHES (negative = down): smooth scrolling test without the real mouse
            let v: Vec<f32> = arg.split_whitespace().filter_map(num).collect();
            if v.len() < 3 {
                return err("wheel X Y NOTCHES");
            }
            for _ in 0..(v[2].abs() as i32).max(1) {
                a.wheel(v[0], v[1], 120.0 * v[2].signum());
            }
            json!({"ok": true, "target": a.pane().sf.target, "scroll": a.pane().scroll}).to_string()
        }
        "keys" => {
            // keys TEXT: real key messages posted to this window
            // ("{down}", "{enter}", "{esc}", "{space}" for named keys); they run after this reply
            let mut rest = arg;
            // marked so the message loop does not translate them again (the layout here may be Persian)
            let post = |m: u32, w: usize| unsafe {
                let _ = PostMessageW(Some(a.hwnd), m, WPARAM(w), LPARAM(crate::app::TEST_KEY));
            };
            while !rest.is_empty() {
                let (vk, ch, used) = if let Some(r) = rest.strip_prefix("{down}") {
                    (0x28usize, None, rest.len() - r.len())
                } else if let Some(r) = rest.strip_prefix("{enter}") {
                    (0x0D, Some('\r'), rest.len() - r.len())
                } else if let Some(r) = rest.strip_prefix("{esc}") {
                    (0x1B, None, rest.len() - r.len())
                } else if let Some(r) = rest.strip_prefix("{space}") {
                    (0x20, Some(' '), rest.len() - r.len())
                } else {
                    let c = rest.chars().next().unwrap();
                    let vk = if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() as usize } else if c == ' ' { 0x20 } else { 0 };
                    (vk, Some(c), c.len_utf8())
                };
                // the same messages a real key makes, in order: WM_KEYDOWN, WM_CHAR, WM_KEYUP
                if vk != 0 {
                    post(WM_KEYDOWN, vk);
                }
                if let Some(c) = ch {
                    post(WM_CHAR, c as usize);
                }
                if vk != 0 {
                    post(WM_KEYUP, vk);
                }
                rest = &rest[used..];
            }
            ok()
        }
        "paint" => {
            // draw a frame now (an --offscreen window gets no WM_PAINT: it is outside every monitor)
            a.take_bg();
            a.paint();
            ok()
        }
        "release" => {
            a.mouse_up(a.mx, a.my);
            a.test_mods = None;
            json!({"ok": true, "selected": a.pane().sel.len()}).to_string()
        }
        "look" => {
            let mut it = arg.splitn(2, ' ');
            match (it.next(), it.next()) {
                (Some(k), Some(v)) if !k.is_empty() => {
                    if matches!(k, "date" | "size" | "type") {
                        a.col_glide();
                    }
                    if !a.look.set(k, v.trim()) {
                        return err("look KEY VALUE (backdrop, transparency, theme, accent, density, font, icons, sidebar, corners, pinned, drives, recent, frequent, libraries, date, size, type, start)");
                    }
                    a.look_changed();
                }
                _ => {}
            }
            json!({"ok": true, "look": a.look.to_json()}).to_string()
        }
        "theme" => {
            a.forced_dark = match arg {
                "light" => Some(false),
                "dark" => Some(true),
                _ => None,
            };
            a.apply_theme();
            ok()
        }
        "size" => {
            let mut it = arg.split_whitespace();
            let (Some(w), Some(h)) = (it.next().and_then(num), it.next().and_then(num)) else { return err("size W H (DIPs)") };
            let s = a.scale();
            unsafe {
                let _ = SetWindowPos(a.hwnd, None, 0, 0, (w * s) as i32, (h * s) as i32, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            ok()
        }
        "shot" => {
            if arg.is_empty() {
                return err("shot needs a .png path");
            }
            // settle: apply finished background work first
            a.take_bg();
            let (file, hover) = match arg.strip_suffix(" --hover") {
                Some(f) => (f.trim(), true),
                None => (arg, false),
            };
            a.shot_hover = hover;
            let r = a.shot(file);
            a.shot_hover = false;
            match r {
                Ok(()) => json!({"ok": true, "file": file}).to_string(),
                Err(e) => err(&e),
            }
        }
        "toast" => {
            a.toast(arg, "", arg.contains("Undo"));
            ok()
        }
        // quick open|close|use ID|key VK: the Quick settings panel (tests)
        "quick" => {
            let mut it = arg.split_whitespace();
            match (it.next(), it.next().and_then(|v| v.parse::<u16>().ok())) {
                (Some("open"), _) => {
                    if a.qs.is_none() {
                        a.qs_toggle();
                    }
                }
                (Some("close"), _) => a.qs = None,
                (Some("use"), Some(id)) => a.qs_use(id as u8),
                (Some("key"), Some(vk)) => {
                    a.qs_key(vk, false);
                }
                _ => return err("quick open|close|use ID|key VK"),
            }
            a.invalidate();
            json!({"ok": true, "open": a.qs.is_some(), "focus": a.qs.as_ref().map(|q| q.focus)}).to_string()
        }
        "close-popups" => {
            a.close_popups();
            a.menu_out = None;
            a.drop_out = None;
            a.pv = None;
            a.palette = None;
            a.rename = None;
            a.xfer_open = false;
            a.whatis = None;
            a.confirm = None;
            ok()
        }
        "quit" => {
            unsafe {
                let _ = PostMessageW(Some(a.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            ok()
        }
        c if c.starts_with("view-") => return crate::viewer::ipc(a, c, arg),
        _ => err("unknown gui command (see: wfm help)"),
    };
    a.invalidate();
    r
}

pub fn content_size(a: &App) -> f32 {
    content_h(a, a.cur, a.tab().active)
}

/// The sub-folders of a folder for the Settings > Search tree (no hidden, system or dot folders), sorted by name.
pub fn sub_folders(p: &Path) -> Vec<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let mut v: Vec<PathBuf> = std::fs::read_dir(p)
        .map(|rd| {
            rd.flatten()
                // no hidden or system folders, and no dot folders (.vscode, .ssh ...): only real places people pick
                .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.metadata().map(|m| m.is_dir() && m.file_attributes() & 0x6 == 0).unwrap_or(false))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|x| x.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default());
    v
}

/// Is this mouse-down on the button of the dropdown that is open (so it must only close it)? `by` = the hit that
/// opened it, `anchor` = its rectangle, `hit_rect` = where the clicked hit is drawn.
pub fn drop_toggle_click(h: Hit, by: Option<Hit>, anchor: Option<Rect>, hit_rect: Option<Rect>) -> bool {
    if matches!(h, Hit::None | Hit::Block) {
        return false;
    }
    if by == Some(h) {
        return true;
    }
    match (anchor, hit_rect) {
        (Some(a), Some(r)) => (a.x - r.x).abs() < 1.0 && (a.y - r.y).abs() < 1.0 && (a.w - r.w).abs() < 1.0,
        _ => false,
    }
}

#[cfg(test)]
mod edit_key_tests {
    use super::*;

    #[test]
    fn clipboard_keys_of_a_text_box() {
        // the private clipboard of the tests: the owner's real clipboard is never touched
        unsafe { std::env::set_var("WFILES_TEST_CLIP", "1") };
        let h = HWND::default();
        let mut f = Field::new("New Text Document.txt");
        f.select(4, 8);
        // Ctrl+C copies, the text stays
        assert_eq!(edit_key(h, &mut f, 0x43, true, false, NAME_BAD), (true, false));
        assert_eq!(f.text, "New Text Document.txt");
        // Ctrl+X cuts
        edit_key(h, &mut f, 0x58, true, false, NAME_BAD);
        assert_eq!((f.text.as_str(), f.caret), ("New  Document.txt", 4));
        // Ctrl+V and Shift+Insert paste
        edit_key(h, &mut f, 0x56, true, false, NAME_BAD);
        edit_key(h, &mut f, 0x2D, false, true, NAME_BAD);
        assert_eq!(f.text, "New TextText Document.txt");
        // Shift+Delete cuts a selection, and deletes one character when there is none
        f.select(0, 4);
        edit_key(h, &mut f, 0x2E, false, true, NAME_BAD);
        assert_eq!(f.text, "TextText Document.txt");
        edit_key(h, &mut f, 0x2E, false, true, NAME_BAD);
        assert_eq!(f.text, "extText Document.txt");
        // Ctrl+Insert copies; a paste into the rename box leaves out what a file name cannot hold and says so
        crate::dnd::set_clipboard_text(h, "a/b:c*d?\"e<f>g|h\\i\r\n");
        f.select_all();
        assert_eq!(edit_key(h, &mut f, 0x56, true, false, NAME_BAD), (true, true));
        assert_eq!(f.text, "abcdefghi");
        // ... and one Ctrl+Z brings the old name back, selected
        edit_key(h, &mut f, 0x5A, true, false, NAME_BAD);
        assert_eq!((f.text.as_str(), f.sel_range()), ("extText Document.txt", (0, 20)));
        // without a selection Ctrl+C and Ctrl+X leave the clipboard alone
        f.key(0x24, false, false);
        edit_key(h, &mut f, 0x43, true, false, "");
        edit_key(h, &mut f, 0x58, true, false, "");
        assert_eq!(crate::dnd::clipboard_text(h).as_deref(), Some("a/b:c*d?\"e<f>g|h\\i\r\n"));
        // other boxes take every character
        f.select_all();
        assert_eq!(edit_key(h, &mut f, 0x56, true, false, ""), (true, false));
        assert_eq!(f.text, "a/b:c*d?\"e<f>g|h\\i");
    }
}

#[cfg(test)]
mod drop_toggle_tests {
    use super::*;

    #[test]
    fn a_dropdown_button_toggles_its_dropdown() {
        let r = Rect::new(10.0, 20.0, 120.0, 32.0);
        // the button that opened it: close only
        assert!(drop_toggle_click(Hit::ViewBtn, Some(Hit::ViewBtn), Some(r), Some(Rect::new(0.0, 0.0, 1.0, 1.0))));
        // a hit drawn at the anchor rectangle: close only
        assert!(drop_toggle_click(Hit::New, Some(Hit::None), Some(r), Some(r)));
        // another button elsewhere: the click goes on
        assert!(!drop_toggle_click(Hit::New, Some(Hit::ViewBtn), Some(r), Some(Rect::new(300.0, 20.0, 80.0, 32.0))));
        // empty space never counts as the button
        assert!(!drop_toggle_click(Hit::None, Some(Hit::None), Some(r), None));
    }
}

#[cfg(test)]
mod archive_name_tests {
    #[test]
    fn a_part_names_its_whole_set() {
        for (name, stem) in [
            ("game.part01.rar", "game"),
            ("game.part50.rar", "game"),
            ("game.rar", "game"),
            ("game.r00", "game"),
            ("game.r49", "game"),
            ("game.7z.001", "game"),
            ("game.7z.050", "game"),
            ("game.zip.003", "game"),
            ("game.z01", "game"),
            ("game.zip", "game"),
            ("my.report.zip", "my.report"),
            ("a.tar.gz", "a"),
            ("a.tar.zst", "a"),
            ("backup 2024.001", "backup 2024"),
        ] {
            assert_eq!(super::archive_stem(name), stem, "{name}");
        }
    }
}

#[cfg(test)]
mod menu_name_tests {
    /// No menu name ends with dots: they read as a cut-off name (Sajjad, 2026-12-15).
    #[test]
    fn no_menu_name_ends_with_dots() {
        for src in [include_str!("input.rs"), include_str!("app.rs"), include_str!("sidebar.rs"), include_str!("cleanup_page.rs")] {
            for rest in src.split("MItem::new(\"").skip(1) {
                let name = rest.split('"').next().unwrap_or("");
                assert!(!name.ends_with("...") && !name.ends_with('\u{2026}') && !name.ends_with("\\u{2026}"), "{name}");
            }
        }
    }

    #[test]
    fn a_shell_name_loses_its_dots() {
        for (raw, shown) in [("&Add to archive...", "Add to archive"), ("Edit\u{2026}\tCtrl+E", "Edit"), ("Save && send...", "Save & send"), ("Print", "Print"), ("Add to \"a.rar\"", "Add to \"a.rar\"")] {
            assert_eq!(super::clean(raw), shown);
        }
        assert!(super::opens_dialog("&Scan...\tF5") && !super::opens_dialog("Print"));
    }
}
