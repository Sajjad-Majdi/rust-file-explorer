//! The Details columns under the pointer: a divider resizes the column left of it (1:1, only the columns on its right
//! move along), a header dragged sideways moves its column, a plain click on a header sorts. Everything that changes
//! by itself (fit, reset, add, remove, making room, Esc) glides from where it was drawn (`col_glide`).
//! The arithmetic lives in cols.rs, the drawing in paint.rs.
use crate::app::{App, Hit};
use crate::cols::{self, Cell, ColId, ColView};
use crate::gfx::{Font, Rect};
use crate::model::{Loc, SortCol};
use crate::motion::{Spring, since};
use crate::paint::{col_layout, pane_geoms};
use fmcore::libraries::LibProfile;
use std::collections::HashMap;
use std::time::Instant;

/// The pointer moves this far (DIPs) before a pressed header becomes a drag; after that it never sorts.
const HEAD_DRAG: f32 = 4.0;

/// A divider held down: the column left of it, the pointer and that column's width at the press.
pub struct ColDrag {
    pub pane: usize,
    pub col: ColId,
    x0: f32,
    w0: f32,
    old: ColView,
    moved: bool,
}

/// A header held down; `live` once it moved and its column goes along.
pub struct HeadDrag {
    pub pane: usize,
    col: ColId,
    x0: f32,
    /// the column's left edge at the press, and how far the pointer went
    left: f32,
    dx: f32,
    moved: bool,
    live: bool,
    at: Instant,
    old: (Vec<String>, HashMap<String, Vec<String>>),
}

/// Where a pane's columns were drawn before a change: (column, x from the list's left side, width, opacity).
pub struct GlideFrom {
    pub cells: Vec<(ColId, f32, f32, f32)>,
    pub total: f32,
    pub scroll: f32,
}

pub struct ColGlide {
    tab: u64,
    from: Vec<GlideFrom>,
    at: Instant,
}

/// Everything about the columns that moves.
#[derive(Default)]
pub struct ColMove {
    pub drag: Option<ColDrag>,
    pub head: Option<HeadDrag>,
    /// the tab they were pressed in
    tab: u64,
    /// a header let go: (pane, column, where it was, when); it lands in its place
    drop: Option<(usize, ColId, f32, Instant)>,
    glide: Option<ColGlide>,
}

impl ColMove {
    /// The glide pane `p` of tab `tab` is in: where from, and how far (0..1).
    pub fn gliding(&self, tab: u64, p: usize) -> Option<(&GlideFrom, f32)> {
        let g = self.glide.as_ref().filter(|g| g.tab == tab)?;
        let k = since(g.at, Spring::Snappy, false);
        if k < 1.0 { Some((g.from.get(p)?, k)) } else { None }
    }
}

impl App {
    /// Which widths pane `p` uses (`cols::VIEWS`).
    pub fn col_view_of(&self, p: usize) -> &'static str {
        match self.tab().panes.get(p) {
            Some(pane) if pane.loc == Loc::RecycleBin => "bin",
            Some(pane) if pane.lib_list() && !pane.searching() => "lib_list",
            _ => self.lib_profile_of(p).map_or("folder", LibProfile::key),
        }
    }

    /// The strip pane `p`'s columns are laid out in.
    pub fn col_rect(&self, p: usize) -> Rect {
        let l = pane_geoms(self, self.cur)[p].list;
        Rect::new(l.x + 6.0, l.y, l.w - 12.0, 32.0)
    }

    /// The columns of pane `p` at rest, in window coordinates.
    fn col_cells(&self, p: usize) -> Vec<Cell> {
        let r = self.col_rect(p);
        let x = r.x - self.tab().panes[p].hscroll;
        let (mut cells, _) = self.look.col_view(self.col_view_of(p)).lay(&self.pane_cols(p), r.w);
        cells.iter_mut().for_each(|c| c.1 += x);
        cells
    }

    /// The columns are about to change: they glide from where they are drawn now.
    pub fn col_glide(&mut self) {
        let from = (0..self.tab().panes.len())
            .map(|p| {
                let r = self.col_rect(p);
                let l = col_layout(self, p, r, 0.0);
                GlideFrom { cells: l.slots.iter().map(|s| (s.col, s.cell_x - r.x, s.cell_w, s.a)).collect(), total: l.bar.0, scroll: l.bar.1 }
            })
            .collect();
        self.cm.glide = Some(ColGlide { tab: self.tab().id, from, at: Instant::now() });
        self.anim();
    }

    /// A key changed the tab or closed the pane while its columns were held: let go.
    fn col_still_there(&mut self) {
        let (tab, n) = (self.tab().id, self.tab().panes.len());
        if self.cm.tab != tab || self.cm.drag.as_ref().map(|d| d.pane).or(self.cm.head.as_ref().map(|d| d.pane)).is_some_and(|p| p >= n) {
            (self.cm.drag, self.cm.head) = (None, None);
        }
    }

    // -------------------------------------------------------------- a divider
    pub fn col_press(&mut self, p: usize, col: ColId, x: f32) {
        self.cm.tab = self.tab().id;
        let Some(w0) = self.col_cells(p).iter().find(|c| c.0 == col).map(|c| c.2) else { return };
        self.cm.drag = Some(ColDrag { pane: p, col, x0: x, w0, old: self.look.col_view(self.col_view_of(p)), moved: false });
    }

    /// The pointer moved with a divider or a header held. True when it was theirs.
    pub fn col_pointer(&mut self, x: f32, down: bool) -> bool {
        self.col_still_there();
        if !down && self.cm.drag.is_some() {
            // the button came up somewhere we did not hear of
            self.col_release();
            return false;
        }
        if let Some(d) = self.cm.drag.as_mut() {
            if x != d.x0 || d.moved {
                d.moved = true;
                let (p, col, w, mut v) = (d.pane, d.col, d.w0 + x - d.x0, d.old.clone());
                v.set_w(&self.pane_cols(p), self.col_rect(p).w, col, w);
                self.look.col_views.insert(self.col_view_of(p).into(), v);
                self.invalidate();
            }
            return true;
        }
        if self.cm.head.is_none() {
            return false;
        }
        if !down {
            self.col_cancel();
            return false;
        }
        let d = self.cm.head.as_mut().unwrap();
        d.dx = x - d.x0;
        if !d.moved && d.dx.abs() <= HEAD_DRAG {
            return true;
        }
        let (p, col, left) = (d.pane, d.col, d.left + d.dx);
        if !std::mem::replace(&mut d.moved, true) {
            // Name stays first; the Recycle Bin and a library's folder list keep their own columns
            let live = col != ColId::Name && !matches!(self.col_view_of(p), "bin" | "lib_list");
            let d = self.cm.head.as_mut().unwrap();
            (d.live, d.at) = (live, Instant::now());
            self.press_f.only(None);
            self.hov_f.only(None);
            self.hover = Hit::None;
        }
        if self.cm.head.as_ref().unwrap().live
            && let Some(order) = cols::reorder(&self.col_cells(p), col, left)
        {
            self.col_glide();
            self.look.set_active_cols(self.lib_profile_of(p), order);
        }
        self.anim();
        self.invalidate();
        true
    }

    /// The button came up: a moved divider or column is saved; a header that never moved sorts.
    pub fn col_release(&mut self) {
        self.col_still_there();
        if self.cm.drag.as_ref().is_some_and(|d| d.moved) {
            // (the view held still while the divider moved; it may have to scroll back now)
            self.col_glide();
            self.save_look();
        }
        self.cm.drag = None;
        let Some(d) = self.cm.head.take() else { return };
        if d.live {
            self.cm.drop = Some((d.pane, d.col, d.left + d.dx, Instant::now()));
            self.save_look();
            self.anim();
        } else if !d.moved {
            self.col_sort(d.pane, d.col);
        }
    }

    /// Esc, or another window took the mouse: the columns go back. False when none was held.
    pub fn col_cancel(&mut self) -> bool {
        self.col_still_there();
        if let Some(d) = self.cm.drag.as_ref() {
            let (view, old) = (self.col_view_of(d.pane), d.old.clone());
            if d.moved {
                self.col_glide();
                self.look.col_views.insert(view.into(), old);
            }
            self.cm.drag = None;
        } else if let Some(d) = self.cm.head.take() {
            if d.live {
                self.col_glide();
                self.cm.drop = Some((d.pane, d.col, d.left + d.dx, Instant::now()));
                (self.look.columns, self.look.lib_columns) = d.old;
            }
        } else {
            return false;
        }
        self.pressed = Hit::None;
        self.press_f.only(None);
        self.anim();
        self.invalidate();
        true
    }

    // -------------------------------------------------------------- a header
    pub fn head_press(&mut self, p: usize, col: ColId, x: f32) {
        self.cm.tab = self.tab().id;
        let Some(left) = self.col_cells(p).iter().find(|c| c.0 == col).map(|c| c.1) else { return };
        let old = (self.look.columns.clone(), self.look.lib_columns.clone());
        self.cm.head = Some(HeadDrag { pane: p, col, x0: x, left, dx: 0.0, moved: false, live: false, at: Instant::now(), old });
    }

    fn col_sort(&mut self, p: usize, c: ColId) {
        let col = SortCol::from_col(c);
        let meta = &self.meta;
        let Some(pane) = self.tabs[self.cur].panes.get_mut(p) else { return };
        pane.sort = if pane.sort.0 == col { (col, !pane.sort.1) } else { (col, col != SortCol::Name) };
        pane.sort_items_with_meta(Some(meta));
    }

    /// The header off its place in pane `p`: (column, its left edge, 0..1 how far it is lifted). `rest` is where
    /// column c stands.
    pub fn col_lifted(&self, p: usize, rest: impl Fn(ColId) -> Option<f32>) -> Option<(ColId, f32, f32)> {
        if let Some(d) = self.cm.head.as_ref().filter(|d| d.live && d.pane == p) {
            return Some((d.col, d.left + d.dx, since(d.at, Spring::Snappy, false)));
        }
        let (pane, col, x, at) = self.cm.drop?;
        let k = since(at, Spring::Snappy, false);
        if pane != p || k >= 1.0 {
            return None;
        }
        Some((col, x + (rest(col)? - x) * k, 1.0 - k))
    }

    // -------------------------------------------------------------- menu and dialog
    /// Other columns for a kind of view: the rest glides, a new column takes its room from Name.
    pub fn col_set(&mut self, prof: Option<LibProfile>, list: Vec<ColId>) {
        let p = self.tab().active;
        let more = list.len() > self.look.active_cols(prof).len();
        self.col_glide();
        self.look.set_active_cols(prof, list);
        if more && self.lib_profile_of(p) == prof {
            let (view, cols, w) = (self.col_view_of(p), self.pane_cols(p), self.col_rect(p).w);
            if let Some(v) = self.look.col_views.get_mut(view) {
                v.make_room(&cols, w);
            }
        }
        self.save_look();
    }

    /// This kind of view gets its first columns and widths back.
    pub fn col_reset(&mut self) {
        let p = self.tab().active;
        self.col_glide();
        self.look.reset_active_cols(self.lib_profile_of(p));
        self.look.col_views.remove(self.col_view_of(p));
        self.tab_mut().panes[p].hscroll = 0.0;
        self.save_look();
    }

    /// The header's text: a bin and a library's folder list name two columns after what they show.
    pub fn col_label(&self, p: usize, col: ColId) -> &'static str {
        match (self.col_view_of(p), col) {
            ("bin", ColId::DateModified) => "Date deleted",
            ("bin", ColId::Type) => "Original location",
            ("lib_list", ColId::Type) => match self.tab().panes[p].loc.lib().map(|l| l.noun().1) {
                Some("videos") => "Videos",
                Some("songs") => "Songs",
                Some("pictures") => "Pictures",
                _ => "Files",
            },
            _ => col.label(),
        }
    }

    /// The width of the block a right-aligned column's numbers stand in.
    pub fn num_block(&mut self, p: usize, col: ColId, w: f32) -> f32 {
        let title = self.gfx.measure(self.col_label(p, col), Font::Ui, 12.0, 400);
        let widest = self.gfx.measure(col.widest(), Font::Ui, self.look.small_text(), 400);
        cols::num_block(w, title, widest)
    }

    /// From this width on a date shows its time too.
    pub fn date_w(&mut self) -> f32 {
        self.gfx.measure("28 Aug 88:88", Font::Ui, self.look.small_text(), 400) + 4.0
    }

    /// Fit columns to their widest cell (double-click on a divider, "Size all columns to fit").
    pub fn col_fit(&mut self, p: usize, mut which: Vec<ColId>) {
        // Name last: how much room it has depends on the others
        which.sort_by_key(|c| *c == ColId::Name);
        let ws: Vec<(ColId, f32)> = which.into_iter().map(|c| (c, self.fit_w(p, c))).collect();
        let (view, cols, width) = (self.col_view_of(p), self.pane_cols(p), self.col_rect(p).w);
        self.col_glide();
        let mut v = self.look.col_view(view);
        for (c, w) in ws {
            v.set_w(&cols, width, c, w);
        }
        self.look.col_views.insert(view.into(), v);
        self.save_look();
    }

    fn fit_w(&mut self, p: usize, col: ColId) -> f32 {
        let pane = &self.tab().panes[p];
        let rows = pane.rows().clone();
        let counts = pane.loc.lib().filter(|_| pane.lib_list() && !pane.searching());
        // these names have their folder under them
        let two = pane.searching() || pane.lib_list() || pane.lib_view == 1 && pane.loc.is_lib_list();
        let (fs, fs2) = (self.look.text(), self.look.small_text());
        // the title with its sort arrow
        let mut w = self.gfx.measure(self.col_label(p, col), Font::Ui, 12.0, 400) + 14.0;
        for it in rows.iter().take(2000) {
            let s = match col {
                ColId::Name => {
                    let pad = self.look.icon() + 10.0;
                    let s = self.display_name(it);
                    w = w.max(self.gfx.measure(&s, Font::Ui, fs, 400) + pad);
                    if two {
                        w = w.max((self.gfx.measure(&it.folder, Font::Ui, fs2, 400) + pad).min(560.0));
                    }
                    continue;
                }
                ColId::DateModified => crate::fmt::date(it.modified, false),
                ColId::Type if it.recycled.is_some() => it.folder.clone(),
                ColId::Type => counts.as_ref().map(|l| l.count_text(it.count)).unwrap_or_else(|| crate::ficons::type_label(&it.name, it.is_dir)),
                ColId::Size => match it.size {
                    Some(0) if it.empty => "Empty".to_string(),
                    s => s.map(crate::fmt::size).unwrap_or_default(),
                },
                ColId::Folder if !it.folder.is_empty() => it.folder.clone(),
                ColId::Folder => it.path.parent().map(|pp| pp.display().to_string()).unwrap_or_default(),
                other => self.meta.peek(&it.path, it.modified, it.size, other).to_string(),
            };
            w = w.max(self.gfx.measure(&s, Font::Ui, fs2, 400));
        }
        if col == ColId::DateModified { w.max(self.date_w()) + 2.0 } else { w.min(900.0) + 2.0 }
    }
}
