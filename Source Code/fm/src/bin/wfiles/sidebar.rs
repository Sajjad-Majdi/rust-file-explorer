//! The sidebar and the icon rail: the groups (This PC with the drives, Libraries, Pinned, Recent) in the user's
//! order, Settings at the bottom. A group's title opens its page (like Explorer's navigation pane); only its chevron
//! folds or opens the group (Sajjad, 2026-12-08). The rail keeps a This PC icon on top. Items inside Drives, Libraries and Pinned, and whole groups by their header, are
//! moved by dragging: the item lifts and follows the pointer, the others slide aside to show where it lands, and it
//! settles into its place on release. Esc, a release outside the sidebar or a lost mouse capture puts it back.
//! A press without a move is still a click (it opens on release). The order itself is `fmcore::sideorder`
//! (fm.json `sidebar_order`); hits keep their old indices (`Hit::Side`, `Hit::SideLib`), so menus, tooltips and
//! file drops do not care about the order.
use crate::app::*;
use crate::ficons::{self, Kind};
use crate::fmt;
use crate::gfx::{Align, C, Font, Rect};
use crate::libs::lib_color;
use crate::model::*;
use crate::motion::Follow;
use crate::theme::{R_CARD, R_CTRL, R_SMALL, Theme};
use fmcore::sideorder::{self as so, SideOrder};
use serde_json::json;
use std::collections::HashMap;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The groups of the sidebar.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Grp {
    Drives,
    Libs,
    Pinned,
    Recent,
    Frequent,
}

impl Grp {
    /// Name in `fmcore::sideorder` (fm.json).
    pub fn name(self) -> &'static str {
        match self {
            Grp::Drives => "drives",
            Grp::Libs => "libraries",
            Grp::Pinned => "pinned",
            Grp::Recent => "recent",
            Grp::Frequent => "frequent",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Grp::Drives => "This PC",
            Grp::Libs => "Libraries",
            Grp::Pinned => "Pinned",
            Grp::Recent => "Recent",
            Grp::Frequent => "Frequent",
        }
    }
    pub fn from_name(s: &str) -> Option<Grp> {
        [Grp::Drives, Grp::Libs, Grp::Pinned, Grp::Recent, Grp::Frequent].into_iter().find(|g| g.name() == s)
    }
    pub fn id(self) -> u8 {
        self as u8
    }
    pub fn from_id(id: u8) -> Option<Grp> {
        [Grp::Drives, Grp::Libs, Grp::Pinned, Grp::Recent, Grp::Frequent].into_iter().find(|g| g.id() == id)
    }
    /// Can its items be moved? (Recent is a history, newest first.)
    pub fn sortable(self) -> bool {
        !matches!(self, Grp::Recent | Grp::Frequent)
    }
    /// A list that only the full sidebar shows (the rail has no history lists).
    pub fn history(self) -> bool {
        matches!(self, Grp::Recent | Grp::Frequent)
    }
}

/// One row of a group: its order key, its hit (old index) and height.
#[derive(Clone, Debug)]
pub struct Row {
    pub key: String,
    pub hit: Hit,
    pub h: f32,
}

/// One group as shown: header height (0 on the rail), the rows in the user's order, space below, and how open it
/// is (1 open; less while it folds or opens: its rows take that share of their height).
#[derive(Clone, Debug)]
pub struct Group {
    pub g: Grp,
    pub head: f32,
    pub rows: Vec<Row>,
    pub tail: f32,
    pub open: f32,
}

impl Group {
    /// The rows' full height (open).
    fn rows_full(&self) -> f32 {
        self.rows.iter().map(|r| r.h).sum()
    }
    fn rows_h(&self) -> f32 {
        self.rows_full() * self.open
    }
    fn h(&self) -> f32 {
        self.head + self.rows_h() + self.tail
    }
}

/// What is being dragged.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Item(Grp, String),
    Group(Grp),
}

#[derive(Clone, Debug)]
pub struct Drag {
    pub what: What,
    /// what the press was on: a click when the pointer does not move
    pub hit: Hit,
    pub x0: f32,
    pub y0: f32,
    /// past the drag distance: the block follows the pointer
    pub live: bool,
    /// pointer y minus the block's top (content y) at the press
    pub grab: f32,
    /// started on the icon rail (the rail and the full sidebar never share a drag)
    pub rail: bool,
    /// the block's place among the shown ones when the drag began, and where it would land now (None: outside the
    /// sidebar, it goes back)
    pub from: usize,
    pub to: Option<usize>,
}

/// The sidebar's layout of the last frame, for the press and the release.
#[derive(Clone, Debug, Default)]
pub struct Geo {
    pub rail: bool,
    /// window y of content y 0 (the first group's top), with the scroll applied
    pub origin: f32,
    pub area: Rect,
    pub width: f32,
    pub groups: Vec<Group>,
}

/// Everything the sidebar keeps between frames.
#[derive(Default)]
pub struct SideState {
    pub order: SideOrder,
    pub drag: Option<Drag>,
    /// a dropped (or cancelled) block on its way into place: drawn on top until it lands
    pub settle: Option<(What, bool)>,
    /// where each group (its top, content y) and each row (its offset inside the group) is drawn now
    pub pos: HashMap<String, Follow>,
    /// 0 .. 100: how lifted the dragged block looks
    pub lift: Follow,
    pub geo: Option<Geo>,
    /// something moved this frame: ask for the next one
    pub busy: bool,
    /// how open each group of the full sidebar is (0 folded .. 100 open): folding slides its rows away
    pub open: HashMap<Grp, Follow>,
    /// the sidebar's drawn width while it opens from / closes to the icon rail (settled: at rest, the layout's own)
    pub width: Follow,
    /// the next width change is the menu button's (animate it; a window resize or a drag never is)
    pub width_kick: bool,
    /// 0 the full sidebar .. 1 the icon rail: how far the sidebar has turned into the rail while it slides (its rows
    /// take the rail's heights and places, their text and headers fade, the rail's icons fade in)
    pub morph: f32,
    /// how full each drive's round badge shows it (percent); a change runs along the rim
    pub rim: HashMap<String, Follow>,
}

/// The round drive badge: its radius on a full row and on the rail, and its centre from a full row's left (on the
/// middle line of the other rows' icons).
const BADGE_R: f32 = 14.0;
const BADGE_RAIL: f32 = 15.0;
const BADGE_X: f32 = 18.0;

fn gkey(rail: bool, g: Grp) -> String {
    format!("{}g:{}", if rail { "r" } else { "s" }, g.name())
}

fn rkey(rail: bool, g: Grp, k: &str) -> String {
    format!("{}r:{}:{k}", if rail { "r" } else { "s" }, g.name())
}

/// Tops (content y) of groups laid out one after the other.
fn tops(groups: &[Group]) -> Vec<f32> {
    let mut y = 0.0;
    groups
        .iter()
        .map(|g| {
            let t = y;
            y += g.h();
            t
        })
        .collect()
}

/// Offsets (inside the group) of rows laid out one after the other below the header.
fn offsets(g: &Group) -> Vec<f32> {
    let mut y = g.head;
    g.rows
        .iter()
        .map(|r| {
            let t = y;
            y += r.h;
            t
        })
        .collect()
}

/// `v` with the element at `from` moved to `to`.
fn moved_vec<T: Clone>(v: &[T], from: usize, to: usize) -> Vec<T> {
    let mut out = v.to_vec();
    if from < out.len() {
        let x = out.remove(from);
        out.insert(to.min(out.len()), x);
    }
    out
}

/// How far a group's rows sit to the right of its header in the full sidebar.
pub const SIDE_INDENT: f32 = 12.0;
/// The floating sidebar: its card's margin from the window's edges.
pub const SIDE_MARGIN: f32 = 8.0;

/// Where the full sidebar's card is (floating) or its whole column (not floating): `top` is the content's top,
/// `sw` the sidebar's width, `h` the window's height. Returns (card, inner padding).
pub fn side_card(float: bool, top: f32, sw: f32, h: f32) -> (Rect, f32) {
    if float {
        let m = SIDE_MARGIN;
        (Rect::new(m, top + m, (sw - m - 4.0).max(0.0), (h - top - 2.0 * m).max(0.0)), 4.0)
    } else {
        (Rect::new(0.0, top, sw, (h - top).max(0.0)), 6.0)
    }
}

/// The rail: a divider below every group but the last.
fn rail_tails(groups: &mut [Group]) {
    let n = groups.len();
    for (i, g) in groups.iter_mut().enumerate() {
        g.tail = if i + 1 < n { 16.0 } else { 0.0 };
    }
}

impl App {
    /// The groups shown now, in the user's order, their rows in the user's order.
    pub fn side_groups(&self, rail: bool) -> Vec<Group> {
        let rh = |full: f32| if rail { 38.0 } else { full };
        let (head, tail) = if rail { (0.0, 16.0) } else { (30.0, 6.0) };
        let sn = self.side.len();
        let mut out = vec![];
        for name in self.sb.order.group_order() {
            let Some(g) = Grp::from_name(name) else { continue };
            let rows: Vec<Row> = match g {
                Grp::Drives if self.look.show_drives => self.drives.iter().enumerate().map(|(i, d)| Row { key: so::drive_key(&d.root), hit: Hit::Side(sn + i), h: rh(46.0) }).collect(),
                Grp::Libs if self.look.show_libs => fmcore::libraries::all().iter().enumerate().filter(|(_, l)| !l.hidden).map(|(i, l)| Row { key: l.id.clone(), hit: Hit::SideLib(i), h: rh(32.0) }).collect(),
                Grp::Pinned if self.look.show_pinned => self
                    .side
                    .iter()
                    .enumerate()
                    .map(|(i, s)| Row { key: if s.3 == Loc::RecycleBin { "bin".into() } else { so::path_key(&s.3.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()) }, hit: Hit::Side(i), h: rh(32.0) })
                    .collect(),
                Grp::Recent if !rail && self.look.show_recent => self.recent.iter().enumerate().map(|(i, _)| Row { key: format!("{i}"), hit: Hit::Side(sn + self.drives.len() + i), h: 32.0 }).collect(),
                Grp::Frequent if !rail && self.look.show_frequent => self.frequent.iter().enumerate().map(|(i, p)| Row { key: so::path_key(&p.to_string_lossy()), hit: Hit::Side(sn + self.drives.len() + self.recent.len() + i), h: 32.0 }).collect(),
                _ => vec![],
            };
            // This PC (the drives' group) stays as a header with its drives switched off: its title opens This PC
            if rows.is_empty() && (rail || g != Grp::Drives) {
                continue;
            }
            // a folded group keeps its header (click it to open the group again); the rail always shows every row.
            // While it folds or opens its rows stay, taking a share of their height.
            let folded = !rail && self.look.side_folded.iter().any(|f| f == g.name());
            let open = if rail { 1.0 } else { self.sb.open.get(&g).map(|f| f.value / 100.0).unwrap_or(if folded { 0.0 } else { 1.0 }).clamp(0.0, 1.0) };
            if folded && open <= 0.001 {
                out.push(Group { g, head, rows: vec![], tail, open: 1.0 });
                continue;
            }
            let rows = match self.sb.order.list(g.name()) {
                Some(saved) => {
                    let keys: Vec<String> = rows.iter().map(|r| r.key.clone()).collect();
                    so::arrange(saved, &keys).into_iter().map(|i| rows[i].clone()).collect()
                }
                None => rows,
            };
            out.push(Group { g, head, rows, tail, open });
        }
        if rail {
            rail_tails(&mut out);
        }
        let k = self.sb.morph;
        if !rail && k > 0.0 {
            let n = out.len();
            for (i, g) in out.iter_mut().enumerate() {
                g.head *= 1.0 - k;
                // the rail has no Recent: it shrinks away
                let gone = g.g.history();
                let rail_tail = if i + 1 < n && !gone { 16.0 } else { 0.0 };
                g.tail += (rail_tail - g.tail) * k;
                let to = if gone { 0.0 } else { 38.0 };
                for r in &mut g.rows {
                    r.h += (to - r.h) * k;
                }
            }
        }
        out
    }

    // ------------------------------------------------------------------ layout + springs
    /// Lay out the groups for this frame: the drop place of a drag, the order shown, and where each group and row is
    /// drawn (springs while something is moving). Returns (shown groups, their drawn tops, drawn row offsets).
    fn side_frame(&mut self, rail: bool, origin: f32, area: Rect, width: f32) -> (Vec<Group>, Vec<f32>, Vec<Vec<f32>>) {
        // folding / opening groups move on (the first sight of a group stands on its state)
        if !rail {
            let mut moving = false;
            for g in [Grp::Drives, Grp::Libs, Grp::Pinned, Grp::Recent, Grp::Frequent] {
                let target = if self.look.side_folded.iter().any(|f| f == g.name()) { 0.0 } else { 100.0 };
                let f = self.sb.open.entry(g).or_insert_with(|| {
                    let mut f = Follow::default();
                    f.set(target);
                    f
                });
                if (f.target - target).abs() > 0.01 || !f.settled() {
                    f.to(target);
                    // as quick as the sidebar's own slide
                    moving |= f.step_at(28.0);
                }
            }
            self.sb.busy |= moving;
        }
        let groups = self.side_groups(rail);
        self.sb.geo = Some(Geo { rail, origin, area, width, groups: groups.clone() });
        // the list can change under a drag (a drive plugged in or out): find the dragged block again by its key
        if let Some(d) = self.sb.drag.as_ref()
            && d.rail == rail
        {
            let at = match &d.what {
                What::Group(g) => groups.iter().position(|x| x.g == *g),
                What::Item(g, k) => groups.iter().find(|x| x.g == *g).and_then(|x| x.rows.iter().position(|r| r.key == *k)),
            };
            match at {
                Some(i) => {
                    if let Some(d) = self.sb.drag.as_mut() {
                        d.from = i;
                    }
                }
                None => self.sb.drag = None,
            }
        }
        let live = self.sb.drag.as_ref().is_some_and(|d| d.live && d.rail == rail);
        if live {
            let to = self.sb.drag.as_ref().and_then(|d| self.side_drop_at(d, self.mx, self.my));
            if let Some(d) = self.sb.drag.as_mut() {
                d.to = to;
            }
        }
        // the order shown: the dragged block in the place it would land
        let mut shown = groups.clone();
        if live && let Some(d) = self.sb.drag.clone() && let Some(to) = d.to {
            match &d.what {
                What::Group(_) => shown = moved_vec(&shown, d.from, to),
                What::Item(g, _) => {
                    if let Some(gr) = shown.iter_mut().find(|x| x.g == *g) {
                        gr.rows = moved_vec(&gr.rows, d.from, to);
                    }
                }
            }
            if rail {
                rail_tails(&mut shown);
            }
        }
        let animate = live || self.sb.settle.as_ref().is_some_and(|s| s.1 == rail);
        let mut busy = false;
        let gt = tops(&shown);
        let mut top_now = vec![];
        let mut offs_now = vec![];
        for (gi, g) in shown.iter().enumerate() {
            let k = gkey(rail, g.g);
            top_now.push(spring_to(&mut self.sb.pos, &k, gt[gi], animate, &mut busy));
            let ro = offsets(g);
            let mut v = vec![];
            for (ri, r) in g.rows.iter().enumerate() {
                v.push(spring_to(&mut self.sb.pos, &rkey(rail, g.g, &r.key), ro[ri], animate, &mut busy));
            }
            offs_now.push(v);
        }
        // the dragged block is exactly under the pointer (its spring starts from there on release)
        if live && let Some(d) = self.sb.drag.clone() {
            let y = self.side_block_y(&d, &groups);
            match &d.what {
                What::Group(g) => {
                    if let Some(gi) = shown.iter().position(|x| x.g == *g) {
                        top_now[gi] = y;
                        self.sb.pos.entry(gkey(rail, *g)).or_default().set(y);
                    }
                }
                What::Item(g, key) => {
                    if let Some(gi) = shown.iter().position(|x| x.g == *g)
                        && let Some(ri) = shown[gi].rows.iter().position(|r| r.key == *key)
                    {
                        let off = y - top_now[gi];
                        offs_now[gi][ri] = off;
                        self.sb.pos.entry(rkey(rail, *g, key)).or_default().set(off);
                    }
                }
            }
        }
        busy |= self.sb.lift.step();
        if !live && self.sb.settle.as_ref().is_some_and(|s| s.1 == rail) && !busy {
            self.sb.settle = None;
        }
        self.sb.busy |= busy || live;
        (shown, top_now, offs_now)
    }

    /// Content y of the dragged block's top: under the pointer where it was grabbed, kept inside the scroll area.
    fn side_block_y(&self, d: &Drag, groups: &[Group]) -> f32 {
        match self.sb.geo.as_ref() {
            Some(geo) => block_top(d, groups, geo, self.my).0,
            None => 0.0,
        }
    }

    /// Where the dragged block would land with the pointer at (x, y): its place among the shown groups (a group) or
    /// among its group's rows (an item); None outside the sidebar.
    pub fn side_drop_at(&self, d: &Drag, x: f32, y: f32) -> Option<usize> {
        let geo = self.sb.geo.as_ref()?;
        if x < -24.0 || x > geo.width + 48.0 || y < self.top() - 16.0 || y > self.h + 16.0 {
            return None;
        }
        let groups = &geo.groups;
        let (t, h) = block_top(d, groups, geo, y);
        let mid = t + h / 2.0;
        let gt = tops(groups);
        match &d.what {
            What::Group(g) => {
                let others: Vec<(f32, f32)> = groups.iter().enumerate().filter(|(_, x)| x.g != *g).map(|(i, x)| (gt[i], x.head + x.rows_h())).collect();
                Some(so::drop_slot(&others, mid))
            }
            What::Item(g, key) => {
                let gi = groups.iter().position(|x| x.g == *g)?;
                let gr = &groups[gi];
                let ro = offsets(gr);
                let others: Vec<(f32, f32)> = gr.rows.iter().enumerate().filter(|(_, r)| r.key != *key).map(|(i, r)| (gt[gi] + ro[i], r.h)).collect();
                Some(so::drop_slot(&others, mid))
            }
        }
    }
}

/// (content y of the top, height) of the dragged block with the pointer at window y `py`: where it was grabbed,
/// kept inside the scroll area.
fn block_top(d: &Drag, groups: &[Group], geo: &Geo, py: f32) -> (f32, f32) {
    let h = match &d.what {
        What::Group(g) => groups.iter().find(|x| x.g == *g).map(|x| x.head + x.rows_h()).unwrap_or(0.0),
        What::Item(g, key) => groups.iter().find(|x| x.g == *g).and_then(|x| x.rows.iter().find(|r| r.key == *key)).map(|r| r.h).unwrap_or(0.0),
    };
    let mut t = py - geo.origin - d.grab;
    let (lo, hi) = (geo.area.y - geo.origin, geo.area.b() - geo.origin - h);
    if hi > lo {
        t = t.clamp(lo, hi);
    }
    // an item stays by its own group (it moves only inside it): a few px past its first and last place, never over
    // the group header
    if let What::Item(g, _) = &d.what
        && let Some(gi) = groups.iter().position(|x| x.g == *g)
    {
        let gt = tops(groups)[gi];
        let gr = &groups[gi];
        t = t.clamp(gt + gr.head - 4.0, gt + gr.head + gr.rows_h() - h + 4.0);
    }
    (t, h)
}

/// The drawn value of one spring: chase `target` while something moves, else stand on it.
fn spring_to(pos: &mut HashMap<String, Follow>, k: &str, target: f32, animate: bool, busy: &mut bool) -> f32 {
    match pos.get_mut(k) {
        Some(f) if animate => {
            if (f.target - target).abs() > 0.01 || !f.settled() {
                f.to(target);
                *busy |= f.step();
            }
            f.value
        }
        Some(f) => {
            f.set(target);
            target
        }
        None => {
            let mut f = Follow::default();
            f.set(target);
            pos.insert(k.to_string(), f);
            target
        }
    }
}

// ------------------------------------------------------------------ painting
impl App {
    /// The block drawn on top of the others: the one being dragged, or the one settling into place.
    fn side_lifted(&self, rail: bool) -> Option<What> {
        match (&self.sb.drag, &self.sb.settle) {
            (Some(d), _) if d.live && d.rail == rail => Some(d.what.clone()),
            (_, Some((w, r))) if *r == rail => Some(w.clone()),
            _ => None,
        }
    }

    /// How lifted the block on top looks (0..1; lower while the pointer is outside the sidebar: it will go back to
    /// the gap it left), and whether it is outside.
    fn side_lift(&self) -> (f32, bool) {
        let k = (self.sb.lift.value / 100.0).clamp(0.0, 1.0);
        let out = self.sb.drag.as_ref().is_some_and(|d| d.live && d.to.is_none());
        (if out { k * 0.45 } else { k }, out)
    }

    /// While a drag holds the pointer near the top or bottom of the scroll area, scroll that way.
    fn side_edge_scroll(&mut self, area: Rect, rail: bool) {
        if !self.sb.drag.as_ref().is_some_and(|d| d.live && d.rail == rail) || self.rail_max <= 0.0 {
            return;
        }
        let edge = 28.0;
        let v = if self.my < area.y + edge {
            (self.my - area.y - edge) / edge
        } else if self.my > area.b() - edge {
            (self.my - area.b() + edge) / edge
        } else {
            0.0
        };
        if v != 0.0 {
            let s = (self.rail_scroll + v.clamp(-1.5, 1.5) * 9.0).clamp(0.0, self.rail_max);
            if (s - self.rail_scroll).abs() > 0.01 {
                self.rail_scroll = s;
                self.side_sf.set(s);
                self.sb.busy = true;
            }
        }
    }

    /// The card under a lifted block: a soft shadow and the raised surface, a little larger (pair with `pop_xf`).
    fn lift_card(&mut self, r: Rect, k: f32, t: &Theme) {
        self.gfx.push_scale(r.cx(), r.cy(), 1.0 + 0.025 * k, 0.0, 0.0);
        if k > 0.001 {
            self.gfx.shadow(r, R_CTRL, 6.0 * k, 16.0 * k, (if t.dark { 0.55 } else { 0.22 }) * k);
            // the surface stays solid until the block has nearly landed (no row shows through it)
            let solid = (k * 2.5).min(1.0);
            self.gfx.fill_round(r, R_CTRL, t.card.a(solid));
            self.gfx.stroke_round(r, R_CTRL, t.stroke.a(t.stroke.3 * solid), 1.0);
        }
    }

    pub fn paint_side(&mut self, t: &Theme) {
        let sw = if self.side_overlay() { self.look.side_w } else { self.side_w() };
        // floating: a card with a margin from the window's edges (not over the content, where it is a panel already)
        let float = self.look.side_float && !self.side_overlay();
        let (card, pad) = side_card(float, self.top(), sw, self.h);
        if float {
            self.gfx.shadow(card, R_CARD, 0.0, 2.0, if t.dark { 0.28 } else { 0.06 });
            self.gfx.fill_round(card, R_CARD, t.card.a(self.panel_alpha().max(0.6)));
            self.gfx.stroke_round(card, R_CARD, t.stroke, 1.0);
        }
        // while the sidebar opens from / closes to the rail its card is narrower than its content: the rows keep their
        // full width and the card's edge cuts them (no squeezed text)
        let full_w = if self.sb.width.settled() { sw } else { self.look.side_w };
        let (full, _) = side_card(float, self.top(), full_w, self.h);
        let x = card.x + pad;
        let w = full.w - 2.0 * pad;
        let cut = !self.sb.width.settled();
        if cut {
            self.gfx.clip(Rect::new(card.x, card.y, card.w, card.h));
        }
        // how far it has turned into the rail (0 at rest)
        let k = if cut {
            let rail_w = if self.look.side_float { crate::app::RAIL_W + 4.0 } else { crate::app::RAIL_W };
            ((self.look.side_w - sw) / (self.look.side_w - rail_w).max(1.0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.sb.morph = k;
        let lerp = |a: f32, b: f32| a + (b - a) * k;
        let calm = k <= 0.0;
        let mut y = card.y + if float { 4.0 } else { 8.0 };
        // the menu button: collapse to icons (remembered), or close the overlay
        // collapse (or close the overlay): E8A0 reads as an arrow into the edge
        self.icon_btn(Rect::new(x, y, 40.0, 32.0), 0xE8A0, 16.0, t.text2, Hit::Side(usize::MAX), R_CTRL, t);
        y += lerp(45.0, 38.0);
        let settings_y = card.b() - if float { 4.0 } else { 8.0 } - 32.0;
        // thin lines under the menu button and over Settings: the scrolling places sit between them
        let (lx, lw) = (lerp(x + 4.0, x + 8.0), lerp(w - 8.0, 24.0));
        self.gfx.fill(Rect::new(lx, y - lerp(7.0, 2.0), lw, 1.0), t.divider);
        self.gfx.fill(Rect::new(lx, settings_y - 5.0, lw, 1.0), t.divider);
        let bottom_limit = settings_y - 8.0;
        // everything between the toggle and Settings scrolls (wheel / touchpad with momentum); nothing is dropped
        let area = Rect::new(card.x, y - 2.0, card.w, (bottom_limit - y + 2.0).max(0.0));
        self.side_area = area;
        self.side_edge_scroll(area, false);
        y -= self.rail_scroll;
        self.gfx.clip(area);
        let vis = |r: Rect| r.b() > area.y + 1.0 && r.y < area.b() - 1.0;
        let mut reveal: Option<Rect> = None;
        let fs = self.look.ui_text();
        // This PC is the drives' group now (its title opens This PC). While the sidebar turns into the rail, the
        // rail's This PC icon fades in above the groups.
        let pc_sel = self.pane().loc == Loc::ThisPc;
        if !calm {
            let rr = Rect::new(x, y, 40.0, lerp(32.0, 36.0));
            self.gfx.opacity_layer(rr.inset(-2.0, -2.0), k);
            self.nav_bg(rr, pc_sel, Hit::SideThisPc, t);
            self.gfx.glyph(0xE7F8, rr, 16.0, t.text2);
            self.gfx.pop_layer();
        }
        let origin = y + lerp(0.0, 38.0);
        let (shown, tops_now, offs) = self.side_frame(false, origin, area, sw);
        let lifted = self.side_lifted(false);
        let dragging = self.sb.drag.as_ref().is_some_and(|d| d.live);
        for (gi, g) in shown.iter().enumerate() {
            if lifted == Some(What::Group(g.g)) {
                continue;
            }
            let gy = origin + tops_now[gi];
            if g.head > 0.0 {
                if calm {
                    let hr = Rect::new(x, gy, w, g.head);
                    self.side_head(g.g, hr, !dragging && vis(Rect::new(x, gy + 2.0, w, g.head - 4.0)), t);
                    if pc_sel && g.g == Grp::Drives {
                        reveal = Some(hr);
                    }
                } else {
                    // the header fades and flattens away as the rail comes
                    let hr = Rect::new(x, gy, w, g.head);
                    self.gfx.opacity_layer(hr, (1.0 - k) * (1.0 - k));
                    self.side_head(g.g, Rect::new(x, gy - 30.0 + g.head, w, 30.0), false, t);
                    self.gfx.pop_layer();
                }
            }
            // folding or opening: the rows show through a window as tall as the share that is open, fading with it
            let folding = g.open < 0.999 && !g.rows.is_empty();
            if folding {
                let win = Rect::new(x - 4.0, gy + g.head, w + 8.0, g.rows_h());
                self.gfx.clip(win);
                self.gfx.opacity_layer(win, g.open);
            }
            for (ri, row) in g.rows.iter().enumerate() {
                if lifted.as_ref().is_some_and(|l| *l == What::Item(g.g, row.key.clone())) {
                    continue;
                }
                let r = Rect::new(x + SIDE_INDENT * (1.0 - k), gy + offs[gi][ri], w - SIDE_INDENT, row.h);
                if !calm {
                    // the full row fades out and the rail's icon fades in at the same place, both moving to the
                    // rail's spot
                    self.gfx.opacity_layer(r.inset(-2.0, -2.0), 1.0 - k);
                    self.side_row(r, row.hit, fs, t);
                    self.gfx.pop_layer();
                    if !g.g.history() {
                        let rr = Rect::new(x, r.y, 40.0, (row.h - 2.0).max(0.0));
                        self.gfx.opacity_layer(rr.inset(-2.0, -2.0), k);
                        self.rail_row(rr, row.hit, t);
                        self.gfx.pop_layer();
                    }
                    // a drive's badge is the same thing in both: it travels, neither fades
                    if let Hit::Side(i) = row.hit
                        && let Some(d) = i.checked_sub(self.side.len()).and_then(|i| self.drives.get(i)).cloned()
                    {
                        self.drive_badge(&d, r.x + lerp(BADGE_X, 20.0), r.cy() - k, lerp(BADGE_R, BADGE_RAIL), t);
                    }
                    continue;
                }
                if self.side_row(r, row.hit, fs, t) && !folding {
                    reveal = Some(r);
                }
                if vis(r) && !folding {
                    self.hit(r, row.hit);
                    // after the row's own hit, so a press on the button is the button's (never opens the bin)
                    if !dragging {
                        self.side_bin_btn(r, row.hit, t);
                    }
                }
            }
            if folding {
                self.gfx.pop_layer();
                self.gfx.unclip();
            }
            // the rail's thin line under a group fades in
            if !calm && g.tail > 0.0 && !g.g.history() && gi + 1 < shown.len() {
                self.gfx.fill(Rect::new(x + 8.0, gy + g.head + g.rows_h() + lerp(3.0, 6.0), 24.0, 1.0), t.divider.a(t.divider.3 * k));
            }
        }
        // the lifted block over the others
        if let Some(what) = lifted {
            let (k, _) = self.side_lift();
            match &what {
                What::Group(gg) => {
                    if let Some(gi) = shown.iter().position(|x| x.g == *gg) {
                        let g = &shown[gi];
                        let gy = origin + tops_now[gi];
                        let card = Rect::new(x - 2.0, gy + 2.0, w + 4.0, g.head + g.rows_h() - 2.0);
                        self.lift_card(card, k, t);
                        self.side_head(g.g, Rect::new(x, gy, w, g.head), false, t);
                        for (ri, row) in g.rows.iter().enumerate() {
                            self.side_row(Rect::new(x + SIDE_INDENT, gy + offs[gi][ri], w - SIDE_INDENT, row.h), row.hit, fs, t);
                        }
                        self.gfx.pop_xf();
                    }
                }
                What::Item(gg, key) => {
                    if let Some(gi) = shown.iter().position(|x| x.g == *gg)
                        && let Some(ri) = shown[gi].rows.iter().position(|r| r.key == *key)
                    {
                        let row = &shown[gi].rows[ri];
                        let r = Rect::new(x + SIDE_INDENT, origin + tops_now[gi] + offs[gi][ri], w - SIDE_INDENT, row.h);
                        self.lift_card(r, k, t);
                        self.side_row(r, row.hit, fs, t);
                        self.gfx.pop_xf();
                    }
                }
            }
        }
        self.gfx.unclip();
        let content = 36.0 + shown.iter().map(|g| g.h()).sum::<f32>() + 4.0;
        self.side_scrolled(area, content, reveal);
        let r = Rect::new(x, settings_y, w, 32.0);
        let sel = self.pane().loc == Loc::Settings;
        if !calm {
            self.gfx.opacity_layer(r.inset(-2.0, -2.0), 1.0 - k);
        }
        self.nav_bg(r, sel, Hit::SideSettings, t);
        self.gfx.glyph(0xE713, Rect::new(r.x + 10.0, r.y, 16.0, r.h), 16.0, t.text2);
        self.gfx.text("Settings", Rect::new(r.x + 38.0, r.y, r.w - 46.0, r.h), Font::Ui, fs, 400, Align::Left, t.text);
        if !calm {
            self.gfx.pop_layer();
            let rr = Rect::new(x, settings_y - lerp(0.0, 4.0), 40.0, lerp(32.0, 36.0));
            self.gfx.opacity_layer(rr.inset(-2.0, -2.0), k);
            self.nav_bg(rr, sel, Hit::SideSettings, t);
            self.gfx.glyph(0xE713, rr, 16.0, t.text2);
            self.gfx.pop_layer();
        }
        self.hit(r, Hit::SideSettings);
        if cut {
            self.gfx.unclip();
        }
        // the edge: drag to resize (double-click: default width)
        let er = Rect::new(sw - 4.0, self.top(), 8.0, self.h - self.top());
        let ek = if self.side_drag.is_some() { 1.0 } else { self.hk(Hit::SideEdge) };
        let ex = if float { card.r() + 1.0 } else { sw - 1.0 };
        self.gfx.fill(Rect::new(ex, card.y, 2.0, card.h), t.accent.a(0.6 * ek));
        self.hit(er, Hit::SideEdge);
    }

    /// A group's header: its title (a click opens the group's page: This PC, or This PC at the libraries / the
    /// Pinned or Recent tab; the handle that moves the whole group) and its chevron (a click folds or opens the
    /// group), like the navigation pane of Explorer.
    fn side_head(&mut self, g: Grp, r: Rect, hit: bool, t: &Theme) {
        let h = Hit::SideGroup(g.id());
        let fh = Hit::SideFold(g.id());
        let hr = Rect::new(r.x, r.y + 4.0, r.w, r.h - 6.0);
        // This PC's drives switched off: nothing to fold, the header is only the way to This PC
        let can_fold = g != Grp::Drives || self.look.show_drives;
        let cr = Rect::new(hr.r() - 30.0, hr.y + 1.0, 26.0, hr.h - 2.0);
        let tr = if can_fold { Rect::new(hr.x, hr.y, (cr.x - 2.0 - hr.x).max(0.0), hr.h) } else { hr };
        // the page it opens is shown: the title looks like the selected row
        let sel = g == Grp::Drives && self.pane().loc == Loc::ThisPc;
        let (hk, fk, fpk) = (self.hk(h), self.hk(fh), self.pk(fh));
        self.nav_bg(tr, sel, h, t);
        let tc = if sel { t.text } else { t.text3.mix(t.text, hk * 0.6) };
        // an icon before the title (it is a place that opens, like the rows; Sajjad, 2026-12-08), the title in the
        // middle of its hover box, not on its bottom edge
        let glyph = match g {
            Grp::Drives => 0xE7F8,
            Grp::Libs => 0xE8F1,
            Grp::Pinned => 0xE718,
            Grp::Recent => 0xE81C,
            Grp::Frequent => 0xE734,
        };
        self.gfx.glyph(glyph, Rect::new(r.x + 10.0, hr.y, 16.0, hr.h), 14.0, tc);
        self.gfx.text(g.title(), Rect::new(r.x + 34.0, hr.y, (tr.w - 36.0).max(0.0), hr.h), Font::Ui, 12.0, 600, Align::Left, tc);
        if can_fold {
            // the chevron's own hover and press (it is its own button)
            self.gfx.fill_round(cr, R_SMALL, t.hover.a(t.hover.3 * fk));
            self.gfx.fill_round(cr, R_SMALL, t.press.a(t.press.3 * fpk * 0.7));
            // down when open, right when folded (it turns as the group folds); faint until the pointer is on the
            // header, always shown when folded
            let folded = self.look.side_folded.iter().any(|f| f == g.name());
            let open = self.sb.open.get(&g).map(|f| f.value / 100.0).unwrap_or(if folded { 0.0 } else { 1.0 }).clamp(0.0, 1.0);
            let a = 0.45 + 0.55 * hk.max(fk).max(1.0 - open);
            self.gfx.push_rotate(cr.cx(), cr.cy(), -90.0 * (1.0 - open));
            self.gfx.glyph(0xE70D, cr, 10.0, t.text3.mix(t.text, fk * 0.6).a(t.text3.3 * a));
            self.gfx.pop_xf();
        }
        if hit {
            self.hit(tr, h);
            if can_fold {
                self.hit(cr, fh);
            }
        }
    }

    /// One row of the full sidebar (a pinned place, drive, library or recent item). True when it is the place shown.
    fn side_row(&mut self, r: Rect, h: Hit, fs: f32, t: &Theme) -> bool {
        let (sn, dn) = (self.side.len(), self.drives.len());
        match h {
            Hit::Side(i) if i < sn => {
                let (name, glyph, color, loc) = self.side[i].clone();
                let sel = self.side_selected(&loc);
                self.nav_bg(r, sel, h, t);
                if glyph == 0 {
                    let p = loc.path().map(|p| p.to_path_buf()).unwrap_or_default();
                    let (a, m) = self.dir_attrs(&p);
                    self.item_icon_a(&p, "", true, a, m, Kind::Folder, Rect::new(r.x + 10.0, r.cy() - 8.0, 16.0, 16.0), t);
                } else {
                    let c = if color == 0 { t.text2 } else { C::hex(color) };
                    let c = if t.dark && color != 0 { c.mix(C::hex(0xFFFFFF), 0.25) } else { c };
                    self.gfx.glyph(glyph, Rect::new(r.x + 10.0, r.y, 16.0, r.h), 16.0, c);
                }
                self.gfx.text(&name, Rect::new(r.x + 38.0, r.y, r.w - 46.0, r.h), Font::Ui, fs, 400, Align::Left, t.text);
                sel
            }
            Hit::Side(i) if i < sn + dn => {
                let d = self.drives[i - sn].clone();
                let loc = Loc::Folder(d.root.clone().into());
                let sel = self.side_selected(&loc);
                self.nav_bg(r, sel, h, t);
                let name = crate::drives::drive_name(&d);
                if self.sb.morph <= 0.0 {
                    self.drive_badge(&d, r.x + BADGE_X, r.cy(), BADGE_R, t);
                }
                let locked = self.bde_glyph(std::path::Path::new(&d.root)) == Some(0xE72E);
                let tx = r.x + BADGE_X + BADGE_R + 8.0;
                let text_w = (r.r() - 8.0 - tx).max(20.0);
                let sub = if locked {
                    "Locked".to_string()
                } else if d.read_only {
                    if d.total > 0 { format!("{} \u{00B7} read-only", fmt::size(d.total)) } else { "Read-only".into() }
                } else if d.total > 0 {
                    format!("{} free", fmt::size(d.free))
                } else {
                    String::new()
                };
                if sub.is_empty() {
                    self.gfx.text(&name, Rect::new(tx, r.y, text_w, r.h), Font::Ui, fs, 400, Align::Left, t.text);
                } else {
                    self.gfx.text(&name, Rect::new(tx, r.y + 6.0, text_w, 18.0), Font::Ui, fs, 400, Align::Left, t.text);
                    self.gfx.text(&sub, Rect::new(tx, r.y + 24.0, text_w, 15.0), Font::Ui, 11.0, 400, Align::Left, t.text3);
                }
                sel
            }
            Hit::Side(i) if i >= sn + dn + self.recent.len() => {
                let Some(p) = self.frequent.get(i - sn - dn - self.recent.len()).cloned() else { return false };
                let sel = matches!(&self.pane().loc, Loc::Folder(d) if *d == p);
                self.nav_bg(r, sel, h, t);
                let (a, m) = self.dir_attrs(&p);
                self.item_icon_a(&p, "", true, a, m, Kind::Folder, Rect::new(r.x + 10.0, r.cy() - 8.0, 16.0, 16.0), t);
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned());
                self.gfx.text(&name, Rect::new(r.x + 38.0, r.y, r.w - 46.0, r.h), Font::Ui, fs, 400, Align::Left, t.text);
                sel
            }
            Hit::Side(i) => {
                let Some(r0) = self.recent.get(i - sn - dn).cloned() else { return false };
                self.nav_bg(r, false, h, t);
                ficons::draw(&self.gfx, t, ficons::kind_of(&r0.name, r0.is_dir), Rect::new(r.x + 10.0, r.cy() - 8.0, 16.0, 16.0));
                self.gfx.text(&r0.name, Rect::new(r.x + 38.0, r.y, r.w - 46.0, r.h), Font::Ui, fs, 400, Align::Left, t.text);
                false
            }
            Hit::SideLib(i) => {
                let Some(l) = fmcore::libraries::all().get(i).cloned() else { return false };
                let sel = matches!(&self.pane().loc, Loc::Lib(id, _) if *id == l.id);
                self.nav_bg(r, sel, h, t);
                let (g, _) = lib_glyph(l.look());
                self.gfx.glyph(g, Rect::new(r.x + 10.0, r.y, 16.0, r.h), 16.0, lib_color(&l.kind, t));
                self.gfx.text(&l.name, Rect::new(r.x + 38.0, r.y, r.w - 46.0, r.h), Font::Ui, fs, 400, Align::Left, t.text);
                sel
            }
            _ => false,
        }
    }

    /// A drive as one round badge, the same on the full sidebar and on the rail: the letter over a small drawing of the
    /// device (disk, USB stick, network node, disc), and a rim that fills clockwise with the used space (red over
    /// 90 %). A phone has no letter: its glyph fills the badge. BitLocker's padlock sits on the rim's top right.
    fn drive_badge(&mut self, d: &fmcore::shell::Drive, cx: f32, cy: f32, rad: f32, t: &Theme) {
        let bde = self.bde_glyph(std::path::Path::new(&d.root));
        // a disc or mounted ISO is always full, a locked drive cannot be read: an empty rim
        let used = if d.total > 0 && !d.read_only && bde != Some(0xE72E) { (1.0 - d.free as f32 / d.total as f32).clamp(0.0, 1.0) } else { 0.0 };
        let f = self.sb.rim.entry(d.root.clone()).or_insert_with(|| {
            let mut f = Follow::default();
            f.set(used * 100.0);
            f
        });
        if f.target != used * 100.0 {
            f.to(used * 100.0);
        }
        if f.step() {
            self.anim();
        }
        let shown = self.sb.rim[&d.root].value / 100.0;
        let z = rad / BADGE_R;
        let line = 2.2 * z;
        self.gfx.ellipse(cx, cy, rad - line * 0.5, t.accent.a(if t.dark { 0.14 } else { 0.10 }), true, 1.0);
        self.gfx.ring(cx, cy, rad - line * 0.5, shown, line, t.track, t.danger.mix(t.accent, ((0.92 - shown) / 0.02).clamp(0.0, 1.0)));
        if d.kind == "phone" {
            self.gfx.glyph(0xE8EA, Rect::new(cx - rad, cy - rad, rad * 2.0, rad * 2.0), 13.5 * z, t.text);
        } else {
            let letter = d.root.chars().next().unwrap_or(' ').to_uppercase().to_string();
            self.gfx.text(&letter, Rect::new(cx - rad, cy - (4.4 + 9.0) * z, rad * 2.0, 18.0 * z), Font::Ui, 12.0 * z, 700, Align::Center, t.text);
            let (y, c) = (cy + 5.4 * z, t.text2);
            let bar = |x: f32, w: f32, h: f32| Rect::new(cx + x * z, y - h * 0.5 * z, w * z, h * z);
            match d.kind {
                "removable" => {
                    self.gfx.fill_round(bar(-4.6, 6.0, 3.6), 1.1 * z, c);
                    self.gfx.fill(bar(2.0, 2.6, 2.0), c);
                }
                "network" => {
                    self.gfx.fill(bar(-5.0, 10.0, 1.0), c);
                    self.gfx.fill_round(bar(-1.9, 3.8, 3.8), 1.0 * z, c);
                }
                "cdrom" => {
                    self.gfx.ellipse(cx, y, 2.7 * z, c, true, 1.0);
                    self.gfx.ellipse(cx, y, 0.9 * z, t.card, true, 1.0);
                }
                _ => {
                    self.gfx.fill_round(bar(-5.0, 10.0, 3.2), 1.4 * z, c);
                    self.gfx.ellipse(cx + 3.0 * z, y, 0.8 * z, t.card, true, 1.0);
                }
            }
        }
        if let Some(g) = bde {
            let (lx, ly) = (cx + rad * 0.74, cy - rad * 0.70);
            self.gfx.ellipse(lx, ly, 6.2 * z, t.card, true, 1.0);
            self.lock_badge(lx, ly, 4.0 * z, g, t.card, t);
        }
    }

    /// The small Empty button at the right end of the Recycle Bin row (only while the bin holds something).
    fn side_bin_btn(&mut self, r: Rect, h: Hit, t: &Theme) {
        let Hit::Side(i) = h else { return };
        if self.side.get(i).is_none_or(|s| s.3 != Loc::RecycleBin) || self.bin_items.unwrap_or(0) == 0 || r.w < 120.0 {
            return;
        }
        let br = Rect::new(r.r() - 4.0 - 26.0, r.cy() - 13.0, 26.0, 26.0);
        self.icon_btn(br, crate::cleanup_page::BROOM, 13.0, t.text2, Hit::SideBinEmpty, R_CTRL, t);
    }

    /// One icon of the rail.
    fn rail_row(&mut self, r: Rect, h: Hit, t: &Theme) {
        let (sn, dn) = (self.side.len(), self.drives.len());
        match h {
            Hit::Side(i) if i < sn => {
                let (_, glyph, color, loc) = self.side[i].clone();
                let sel = self.side_selected(&loc);
                self.nav_bg(r, sel, h, t);
                if glyph == 0 {
                    let p = loc.path().map(|p| p.to_path_buf()).unwrap_or_default();
                    let (a, m) = self.dir_attrs(&p);
                    self.item_icon_a(&p, "", true, a, m, Kind::Folder, Rect::new(r.cx() - 8.0, r.cy() - 8.0, 16.0, 16.0), t);
                } else {
                    let c = if color == 0 { t.text2 } else { C::hex(color) };
                    self.gfx.glyph(glyph, r, 16.0, c);
                }
            }
            Hit::Side(i) if i < sn + dn => {
                let d = self.drives[i - sn].clone();
                let sel = self.side_selected(&Loc::Folder(d.root.clone().into()));
                self.nav_bg(r, sel, h, t);
                if self.sb.morph <= 0.0 {
                    self.drive_badge(&d, r.cx(), r.cy(), BADGE_RAIL, t);
                }
            }
            Hit::SideLib(i) => {
                let Some(l) = fmcore::libraries::all().get(i).cloned() else { return };
                let sel = matches!(&self.pane().loc, Loc::Lib(id, _) if *id == l.id);
                self.nav_bg(r, sel, h, t);
                self.gfx.glyph(lib_glyph(l.look()).0, r, 16.0, lib_color(l.look(), t));
            }
            _ => {}
        }
    }

    pub fn paint_rail(&mut self, t: &Theme) {
        self.sb.morph = 0.0;
        if self.side_hidden() {
            return;
        }
        let float = self.look.side_float;
        let x = if float { SIDE_MARGIN + 4.0 } else { 6.0 };
        if float {
            let card = Rect::new(SIDE_MARGIN, self.top() + SIDE_MARGIN, 48.0, (self.h - self.top() - 2.0 * SIDE_MARGIN).max(0.0));
            self.gfx.shadow(card, R_CARD, 0.0, 2.0, if t.dark { 0.28 } else { 0.06 });
            self.gfx.fill_round(card, R_CARD, t.card.a(self.panel_alpha().max(0.6)));
            self.gfx.stroke_round(card, R_CARD, t.stroke, 1.0);
        }
        let bottom = self.h - if float { SIDE_MARGIN + 4.0 } else { 8.0 };
        let mut y = self.top() + if float { SIDE_MARGIN + 4.0 } else { 8.0 };
        let r = Rect::new(x, y, 40.0, 36.0);
        // the menu button: full sidebar / rail
        // expand: E89F reads as an arrow out of the edge
        self.icon_btn(r, 0xE89F, 16.0, t.text2, Hit::Side(usize::MAX), R_CTRL, t);
        y += 38.0;
        // thin lines under the menu button and over Settings (as on the full sidebar)
        self.gfx.fill(Rect::new(x + 8.0, y - 2.0, 24.0, 1.0), t.divider);
        self.gfx.fill(Rect::new(x + 8.0, bottom - 40.0, 24.0, 1.0), t.divider);
        // everything between the menu button and Settings scrolls when the window is short (nothing is dropped)
        let limit = bottom - 40.0;
        let area = Rect::new(0.0, y, x + 46.0, (limit - y).max(0.0));
        self.side_area = area;
        self.side_edge_scroll(area, true);
        y -= self.rail_scroll;
        self.gfx.clip(area);
        let vis = |r: Rect| r.y >= area.y - 1.0 && r.b() <= area.b() + 1.0;
        // a row cut by the edge of the area fades with the part that shows (never a sliver of half an icon)
        let fade = |r: Rect| ((r.b().min(area.b()) - r.y.max(area.y)) / r.h).clamp(0.0, 1.0);
        let r = Rect::new(x, y, 40.0, 36.0);
        let sel = self.pane().loc == Loc::ThisPc;
        let f = fade(r);
        if f > 0.02 {
            if f < 0.99 {
                self.gfx.opacity_layer(r.inset(-2.0, -2.0), f * f);
            }
            self.nav_bg(r, sel, Hit::SideThisPc, t);
            self.gfx.glyph(0xE7F8, r, 16.0, t.text2);
            if f < 0.99 {
                self.gfx.pop_layer();
            }
        }
        if vis(r) {
            self.hit(r, Hit::SideThisPc);
        }
        let origin = y + 38.0;
        let rw = self.side_w();
        let (shown, tops_now, offs) = self.side_frame(true, origin, area, rw);
        let lifted = self.side_lifted(true);
        for (gi, g) in shown.iter().enumerate() {
            let gy = origin + tops_now[gi];
            for (ri, row) in g.rows.iter().enumerate() {
                if lifted.as_ref().is_some_and(|l| *l == What::Item(g.g, row.key.clone())) {
                    continue;
                }
                let r = Rect::new(x, gy + offs[gi][ri], 40.0, 36.0);
                let f = fade(r);
                if f > 0.02 {
                    if f < 0.99 {
                        self.gfx.opacity_layer(r.inset(-2.0, -2.0), f * f);
                    }
                    self.rail_row(r, row.hit, t);
                    if f < 0.99 {
                        self.gfx.pop_layer();
                    }
                }
                if vis(r) {
                    self.hit(r, row.hit);
                }
            }
            if g.tail > 0.0 {
                self.gfx.fill(Rect::new(x + 8.0, gy + g.rows_h() + 6.0, 24.0, 1.0), t.divider);
            }
        }
        if let Some(What::Item(gg, key)) = lifted {
            let (k, _) = self.side_lift();
            if let Some(gi) = shown.iter().position(|x| x.g == gg)
                && let Some(ri) = shown[gi].rows.iter().position(|r| r.key == key)
            {
                let r = Rect::new(x, origin + tops_now[gi] + offs[gi][ri], 40.0, 36.0);
                self.lift_card(r, k, t);
                self.rail_row(r, shown[gi].rows[ri].hit, t);
                self.gfx.pop_xf();
            }
        }
        self.gfx.unclip();
        let content = 38.0 + shown.iter().map(|g| g.h()).sum::<f32>();
        self.side_scrolled(area, content, None);
        let max = self.rail_max;
        // a soft hint that more is above / below
        if self.rail_scroll > 0.5 {
            self.gfx.glyph(0xE70E, Rect::new(x, area.y - 2.0, 40.0, 10.0), 8.0, t.text3);
        }
        if self.rail_scroll < max - 0.5 {
            self.gfx.glyph(0xE70D, Rect::new(x, area.b() - 8.0, 40.0, 10.0), 8.0, t.text3);
        }
        let r = Rect::new(x, bottom - 36.0, 40.0, 36.0);
        let sel = self.pane().loc == Loc::Settings;
        self.nav_bg(r, sel, Hit::SideSettings, t);
        self.gfx.glyph(0xE713, r, 16.0, t.text2);
        self.hit(r, Hit::SideSettings);
    }
}

// ------------------------------------------------------------------ the pointer
impl App {
    /// A press on a sidebar row or group header that can move: wait to see whether it becomes a drag (true; the click
    /// happens on release). False for everything else (the caller clicks it now).
    pub fn side_press(&mut self, h: Hit, x: f32, y: f32) -> bool {
        self.sb.drag = None;
        let Some(geo) = self.sb.geo.clone() else { return false };
        if !geo.area.has(x, y) {
            return false;
        }
        let gt = tops(&geo.groups);
        for (gi, g) in geo.groups.iter().enumerate() {
            if h == Hit::SideGroup(g.g.id()) {
                if geo.groups.len() < 2 {
                    return false;
                }
                self.sb.drag = Some(Drag { what: What::Group(g.g), hit: h, x0: x, y0: y, live: false, grab: y - geo.origin - gt[gi], rail: geo.rail, from: gi, to: Some(gi) });
                return true;
            }
            if !g.g.sortable() {
                continue;
            }
            if let Some(ri) = g.rows.iter().position(|r| r.hit == h) {
                if g.rows.len() < 2 {
                    return false;
                }
                let ro = offsets(g);
                self.sb.drag = Some(Drag { what: What::Item(g.g, g.rows[ri].key.clone()), hit: h, x0: x, y0: y, live: false, grab: y - geo.origin - gt[gi] - ro[ri], rail: geo.rail, from: ri, to: Some(ri) });
                return true;
            }
        }
        false
    }

    /// The pointer moved with the button down after such a press: past the drag distance the block lifts and
    /// follows. True when the sidebar took the move.
    pub fn side_drag_move(&mut self, x: f32, y: f32) -> bool {
        let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDRAG).max(2) as f32 / self.scale(), GetSystemMetrics(SM_CYDRAG).max(2) as f32 / self.scale()) };
        let Some(d) = self.sb.drag.as_mut() else { return false };
        if !d.live {
            if (x - d.x0).abs() <= dx && (y - d.y0).abs() <= dy {
                return true;
            }
            d.live = true;
            self.sb.settle = None;
            self.sb.lift.set(0.0);
            self.sb.lift.to(100.0);
            self.press_f.only(None);
            self.hov_f.only(None);
            self.hover = Hit::None;
            self.tip = None;
        }
        self.anim();
        self.invalidate();
        true
    }

    /// The button came up: a click when there was no drag, else drop the block where it is (or back, outside).
    pub fn side_release(&mut self, x: f32, y: f32) -> bool {
        let Some(d) = self.sb.drag.take() else { return false };
        if !d.live {
            match d.hit {
                Hit::Side(i) => self.side_click(i),
                Hit::SideLib(i) => self.lib_side_click(i),
                Hit::SideGroup(id) => self.side_open_group(id),
                _ => {}
            }
            return true;
        }
        self.my = y;
        if let Some(to) = self.side_drop_at(&d, x, y)
            && to != d.from
        {
            self.side_commit(&d.what, d.from, to);
        }
        self.side_settle(d);
        true
    }

    /// Fold a sidebar group to its header, or open it again (remembered in the settings).
    pub fn side_fold(&mut self, id: u8) {
        let Some(g) = Grp::from_id(id) else { return };
        let was = self.look.side_folded.iter().any(|f| f == g.name());
        self.look.set(if was { "unfold" } else { "fold" }, g.name());
        self.look_changed();
        self.invalidate();
    }

    /// A group's title was clicked: open its page. This PC for This PC; This PC at the Libraries, Pinned or Recent
    /// tab for those (Explorer opens the group's content the same way).
    pub fn side_open_group(&mut self, id: u8) {
        let Some(g) = Grp::from_id(id) else { return };
        // a group's title opens its own page, like a virtual folder (Sajjad, 2026-12-08); This PC stays This PC
        let loc = match g {
            Grp::Libs => Loc::Quick(3),
            Grp::Pinned => Loc::Quick(2),
            Grp::Recent => Loc::Quick(0),
            Grp::Frequent => Loc::Quick(1),
            Grp::Drives => Loc::ThisPc,
        };
        // a group's page opens in its own tab (or goes back to it); This PC opens in place
        match loc {
            Loc::ThisPc if self.pane().loc == Loc::ThisPc => self.anim(),
            Loc::ThisPc => self.go(loc),
            _ => self.new_tab(loc),
        }
        self.invalidate();
    }

    /// This PC and every sidebar group page: list them again (a tab, the recent list or the pins changed).
    pub fn relist_pc(&mut self) {
        for t in 0..self.tabs.len() {
            for p in 0..self.tabs[t].panes.len() {
                if matches!(self.tabs[t].panes[p].loc, Loc::ThisPc | Loc::Quick(_)) {
                    self.load(t, p, true);
                }
            }
        }
    }

    /// One of This PC's tabs (Recent / Frequent / Pinned) was clicked.
    pub fn pc_set_tab(&mut self, k: u8) {
        if self.look.pc_quick_tab() == Some(k) {
            return;
        }
        self.look.pc_tab = k;
        self.pc_tab_at = std::time::Instant::now();
        self.save_look();
        self.relist_pc();
        self.anim();
        self.invalidate();
    }

    /// Esc, a right-click or a lost capture during a drag: the block goes back to its place.
    pub fn side_cancel(&mut self) -> bool {
        match self.sb.drag.take() {
            Some(d) if d.live => {
                self.side_settle(d);
                true
            }
            _ => false,
        }
    }

    fn side_settle(&mut self, d: Drag) {
        self.sb.settle = Some((d.what, d.rail));
        self.sb.lift.to(0.0);
        self.anim();
        self.invalidate();
    }

    /// Save the new order: the shown block at `from` now at `to` (among the groups shown, or its group's rows).
    fn side_commit(&mut self, what: &What, from: usize, to: usize) {
        let Some(geo) = self.sb.geo.clone() else { return };
        // read the file again: what unpinning or removing a library dropped from it stays dropped
        let mut o = SideOrder::load();
        match what {
            What::Group(_) => {
                let shown: Vec<&str> = geo.groups.iter().map(|g| g.g.name()).collect();
                o.move_group(&shown, from, to);
            }
            What::Item(g, _) => {
                if let Some(gr) = geo.groups.iter().find(|x| x.g == *g) {
                    let keys: Vec<String> = gr.rows.iter().map(|r| r.key.clone()).collect();
                    o.move_item(g.name(), &keys, from, to);
                }
            }
        }
        if let Err(e) = o.save() {
            self.toast("The sidebar order was not saved: ", &e, false);
        }
        self.sb.order = o;
    }

    /// The sidebar as shown, for `gui state` and `gui sideorder`: groups and their item keys in order.
    pub fn side_json(&self) -> serde_json::Value {
        let rail = self.rail() && !self.side_overlay();
        let groups = self.side_groups(rail);
        let mut items = serde_json::Map::new();
        for g in &groups {
            items.insert(g.g.name().into(), json!(g.rows.iter().map(|r| r.key.clone()).collect::<Vec<_>>()));
        }
        let drag = self.sb.drag.as_ref().map(|d| {
            let what = match &d.what {
                What::Group(g) => format!("group {}", g.name()),
                What::Item(g, k) => format!("{} {k}", g.name()),
            };
            json!({"what": what, "live": d.live, "from": d.from, "to": d.to})
        });
        json!({"rail": rail, "groups": groups.iter().map(|g| g.g.name()).collect::<Vec<_>>(), "items": items, "drag": drag,
            "settling": self.sb.settle.is_some(), "saved": self.sb.order.to_json()})
    }

    /// `gui sideorder [reset | group FROM TO | move GROUP FROM TO]` (places among the shown ones; tests, agents).
    pub fn side_ipc(&mut self, arg: &str) -> String {
        let v: Vec<&str> = arg.split_whitespace().collect();
        let n = |s: Option<&&str>| s.and_then(|x| x.parse::<usize>().ok());
        let err = |e: &str| json!({"ok": false, "error": e}).to_string();
        let rail = self.rail() && !self.side_overlay();
        let groups = self.side_groups(rail);
        let shown: Vec<&str> = groups.iter().map(|g| g.g.name()).collect();
        match v.first().copied() {
            None => {}
            Some("reset") => {
                self.sb.order = SideOrder::default();
                if let Err(e) = self.sb.order.save() {
                    return err(&e);
                }
            }
            Some("group") => {
                let (Some(a), Some(b)) = (n(v.get(1)), n(v.get(2))) else { return err("group FROM TO") };
                if a >= shown.len() {
                    return err("no such group");
                }
                let mut o = SideOrder::load();
                o.move_group(&shown, a, b);
                let _ = o.save();
                self.sb.order = o;
            }
            Some("move") => {
                let (Some(g), Some(a), Some(b)) = (v.get(1).and_then(|s| Grp::from_name(s)), n(v.get(2)), n(v.get(3))) else {
                    return err("move drives|libraries|pinned FROM TO");
                };
                let Some(gr) = groups.iter().find(|x| x.g == g && x.g.sortable()) else { return err("that group is not shown") };
                if a >= gr.rows.len() {
                    return err("no such item");
                }
                let keys: Vec<String> = gr.rows.iter().map(|r| r.key.clone()).collect();
                let mut o = SideOrder::load();
                o.move_item(g.name(), &keys, a, b);
                let _ = o.save();
                self.sb.order = o;
            }
            Some(_) => return err("sideorder [reset | group FROM TO | move GROUP FROM TO]"),
        }
        self.invalidate();
        json!({"ok": true, "sidebar": self.side_json()}).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grp(g: Grp, n: usize, h: f32) -> Group {
        Group { g, head: 30.0, rows: (0..n).map(|i| Row { key: format!("{i}"), hit: Hit::Side(i), h }).collect(), tail: 6.0, open: 1.0 }
    }

    #[test]
    fn layout_and_moves() {
        let gs = vec![grp(Grp::Drives, 4, 46.0), grp(Grp::Libs, 3, 32.0), grp(Grp::Pinned, 4, 32.0)];
        // tops: Drives 0, Libraries 30 + 184 + 6 = 220, Pinned 220 + 30 + 96 + 6 = 352
        assert_eq!(tops(&gs), vec![0.0, 220.0, 352.0]);
        assert_eq!(offsets(&gs[1]), vec![30.0, 62.0, 94.0]);
        // Libraries to the top: it starts at 0 and Drives follows it
        let m = moved_vec(&gs, 1, 0);
        assert_eq!(m.iter().map(|g| g.g).collect::<Vec<_>>(), vec![Grp::Libs, Grp::Drives, Grp::Pinned]);
        assert_eq!(tops(&m), vec![0.0, 132.0, 352.0]);
        assert_eq!(moved_vec(&[1, 2, 3], 0, 9), vec![2, 3, 1]);
        assert_eq!(moved_vec(&[1, 2, 3], 7, 0), vec![1, 2, 3]);
    }

    #[test]
    fn floating_card_keeps_a_margin() {
        let (c, pad) = side_card(true, 100.0, 260.0, 800.0);
        assert_eq!((c.x, c.y, c.r(), c.b(), pad), (SIDE_MARGIN, 100.0 + SIDE_MARGIN, 256.0, 800.0 - SIDE_MARGIN, 4.0));
        let (c, pad) = side_card(false, 100.0, 260.0, 800.0);
        assert_eq!((c.x, c.y, c.w, c.h, pad), (0.0, 100.0, 260.0, 700.0, 6.0));
        assert_eq!(Grp::from_id(Grp::Pinned.id()), Some(Grp::Pinned));
        assert_eq!(Grp::from_id(9), None);
    }

    #[test]
    fn rail_dividers_only_between_groups() {
        let mut gs = vec![grp(Grp::Pinned, 2, 38.0), grp(Grp::Drives, 2, 38.0)];
        rail_tails(&mut gs);
        assert_eq!(gs.iter().map(|g| g.tail).collect::<Vec<_>>(), vec![16.0, 0.0]);
    }

    #[test]
    fn springs_stand_still_unless_something_moves() {
        let mut pos = HashMap::new();
        let mut busy = false;
        assert_eq!(spring_to(&mut pos, "a", 10.0, false, &mut busy), 10.0);
        // a new layout without a drag: it jumps (no slide when a drive appears or the window changes)
        assert_eq!(spring_to(&mut pos, "a", 50.0, false, &mut busy), 50.0);
        assert!(!busy);
        // during a drag it slides there
        let v = spring_to(&mut pos, "a", 100.0, true, &mut busy);
        assert!(busy && v < 100.0);
        assert_eq!(Grp::from_name("libraries"), Some(Grp::Libs));
        assert!(!Grp::Recent.sortable());
    }
}
