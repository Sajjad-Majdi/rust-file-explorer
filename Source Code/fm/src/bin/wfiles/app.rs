//! The window: state, custom frame (tabs in the title bar), Mica, DPI, background work, the `wfm gui` pipe and
//! offscreen screenshots. Painting is in paint.rs, input and actions in input.rs.
use crate::fmt::Field;
use crate::gfx::{Gfx, Rect};
use crate::jobs;
use crate::model::*;
use crate::preview;
use crate::theme::{self, Theme};
use fmcore::shell::Drive;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

pub const TITLE_H: f32 = 40.0;
/// caption button width (Windows 11: 46 px; they span the title bar height)
pub const CAP_W: f32 = 46.0;
pub const BAR_H: f32 = 48.0;
/// the command bar under the address bar (Settings > Layout > Toolbar: Command bar)
pub const CMD_H: f32 = 44.0;
pub const RAIL_W: f32 = 52.0;
pub const STATUS_H: f32 = 30.0;
pub const HEADER_H: f32 = 34.0;
pub const ROW2_H: f32 = 46.0;
pub const STRIP_H: f32 = 48.0;
pub const PANE_HEAD_H: f32 = 40.0;
pub const WHATIS_W: f32 = 320.0;
/// the Details pane (Alt+Shift+P)
pub const DETAILS_W: f32 = 300.0;

/// lParam of the key messages `wfm gui keys` posts (never produced by a real keyboard)
pub const TEST_KEY: isize = 0x7E57_0001;
pub const WM_BG: u32 = WM_APP + 1;
pub const WM_IPC: u32 = WM_APP + 2;
pub const WM_JOB: u32 = WM_APP + 3;
pub const WM_MOUSELEAVE: u32 = 0x02A3;
pub const WM_NCMOUSELEAVE: u32 = 0x02A2;
pub const T_ANIM: usize = 1;
pub const T_RELIST: usize = 2;
pub const T_SEARCH: usize = 3;
pub const T_TOAST: usize = 4;
pub const T_MARQ: usize = 5;
pub const T_CARET: usize = 9;
/// size-map value of a folder with no entries at all
pub const EMPTY_DIR: u64 = u64::MAX;
/// tooltip delay (one shot)
pub const T_TIP: usize = 10;
/// one-shot: give start-up pages back once the window has settled
pub const T_TRIM: usize = 11;
/// one-shot: a slow second click on a selected item's name starts the rename (unless a double-click came first)
pub const T_RENAME: usize = 12;
/// one-shot: a drag rests on another tab long enough to open it (as in Explorer)
pub const T_DRAGTAB: usize = 13;
/// while a selecting drag rests past an end of a text box: the text scrolls under it
pub const T_FIELD: usize = 14;
/// one-shot: the Recent folder changed (a file was opened somewhere): read the recent items again
pub const T_RECENT: usize = 41;
/// the libraries are listed once more: Everything hears of a change a moment after it happened
pub const T_LIBS: usize = 43;

/// Results of background work, applied on the UI thread.
pub enum Msg {
    /// the update check and download (upd.rs)
    Upd(crate::upd::UpdMsg),
    Cleanup(u64, crate::cleanup_page::Update),
    Listed { tab: u64, pane: usize, seq: u64, res: Result<Vec<Item>, String>, ms: f64 },
    Sizes { dir: PathBuf, seq: u64, sizes: HashMap<String, u64>, done: bool },
    /// search results: Everything's matches and (ranked off the UI thread) the rows to show
    /// search results; `ai` = the AI's note when "AI Search" made them
    Found { tab: u64, pane: usize, seq: u64, res: Result<(u32, Vec<Item>), String>, rows: Vec<Item>, ai: Option<String>, done: bool, complete: bool },
    /// a drive list (which read, the drives)
    Drives(u64, Vec<Drive>),
    /// the phones plugged in (which read, the list)
    Phones(u64, Vec<fmcore::shell::Drive>),
    /// an eject finished (drive root, how it was ejected)
    Ejected { root: String, res: Result<fmcore::volume::Eject, String> },
    /// a Format Drive dialog closed
    Formatted(fmcore::util::Res<()>),
    /// a disc image was mounted (its new drive)
    Mounted { path: PathBuf, res: Result<String, String> },
    Recent(Vec<fmcore::pins::Recent>),
    /// the frequent folders (fmcore::frequent), best first, existing ones only
    Frequent(Vec<PathBuf>),
    /// something changed in Windows' Recent folder
    RecentDirty,
    /// an archive needs its password (again, when `wrong`): show the password box
    AskPassword { name: String, then: PwThen, wrong: bool },
    /// a file taken out of an archive (to the temp folder) is ready: open it
    OpenTemp(PathBuf),
    Thumb { path: PathBuf, img: Option<(u32, u32, Vec<u8>)> },
    /// a real shell icon (cache key, pixel size, premultiplied pixels)
    Icon { key: String, px: u32, img: Option<crate::sicons::Img> },
    /// Details-view metadata values read off the UI thread
    Meta { key: crate::cols::MetaKey, keys: Vec<&'static str>, vals: HashMap<String, String> },
    /// sub-folders that complete the typed path (address bar)
    PathSug { seq: u64, items: Vec<String> },
    /// the wallpaper grid (Accent = Follow desktop)
    Wall(Option<theme::Wall>),
    Changed { dir: PathBuf },
    /// the shell's own entries and the apps that open the file (with their icons), for the "Open with" submenu
    ShellMenu { seq: u64, items: Vec<fmcore::menu::MenuItem>, apps: Vec<(fmcore::shell::Handler, Option<fmcore::menu::Icon>)> },
    Preview { seq: u64, data: preview::Data },
    WhatIs { path: PathBuf, res: Result<crate::ai::FileAnswer, String> },
    Names { seq: u64, res: Result<Vec<String>, String> },
    Toast { text: String, undo: bool },
    /// an error for the user (red mark, short text)
    ToastErr(String),
    /// a folder picked for the open library editor
    LibFolder(PathBuf),
    /// the Recycle Bin's item count (fmcore::recycle::count)
    BinCount(Option<u64>),
    Refresh,
    EvStatus { running: bool, total: u32 },
    KeyTest(Result<(), String>),
    OpenWith { path: PathBuf, apps: Vec<fmcore::shell::Handler> },
    AiFlags { ai: bool },
    /// the sign-in window (or a sign-out) of an AI site is done: Err = what went wrong
    AiSign(Result<(), String>),
    /// the picture viewer's "Show in folder": the picture's folder here, the picture selected, this window in front
    ViewerReveal(PathBuf),
    /// the Details pane's properties of `path` (answer `seq`)
    Props { path: PathBuf, seq: u64, res: Result<Vec<fmcore::props::Prop>, String> },
    /// a property was saved into the file (or not)
    PropSaved { path: PathBuf, res: Result<(), String> },
    /// a folder's first pictures (for its preview in Grid view)
    Peek { dir: PathBuf, files: Vec<PathBuf> },
    /// a worker that has nothing to report (its window opened, e.g. Windows' BitLocker wizard)
    Nothing,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Hit {
    Cleanup(crate::cleanup_page::Target),
    /// the Quick settings button (sliders, right of the address bar) and the controls of its panel
    QuickBtn,
    Qs(u8),
    /// the search strip's "AI Search" button
    Ask,
    /// "Turn on AI Search" under empty results (AI features off)
    AiOffer,
    /// Settings > Search folder tree: tick box / expand arrow of row i
    PlaceChk(usize),
    PlaceExp(usize),
    None,
    Tab(usize),
    TabClose(usize),
    TabAdd,
    /// the arrows of a tab strip that is too long for the title bar (-1 left, 1 right)
    TabScroll(i8),
    Min,
    Max,
    Close,
    Back,
    Fwd,
    Up,
    Omni,
    Crumb(usize),
    OmniSearch,
    OmniClear,
    New,
    ViewBtn,
    Side(usize),
    /// a library row of the sidebar (index in fmcore::libraries::all())
    SideLib(usize),
    /// a group header of the sidebar (crate::sidebar::Grp id): drag it to move the whole group
    SideGroup(u8),
    /// the chevron of a group header: folds or opens the group (the header itself opens the group's page)
    SideFold(u8),
    /// This PC: the Recent (0) / Frequent (1) / Pinned (2) tab
    PcTab(u8),
    /// Settings > Libraries: 0 edit / 1 remove library i, 2 new, 3 restore the built-in ones
    LibSet(u8, usize),
    /// the library editor: 0 cancel, 1 save, 2 remove, 3 add folder, 10 name box, 11 types box, 40+ icon, 60+ row x
    LibDlg(u8),
    /// the toolbar button inside a library: its settings (the editor)
    LibEditBtn,
    /// contextual library toolbar action (0 Play all, 1 Shuffle, 2 Slideshow)
    LibAct(u8),
    /// the title of shelf k in pane p (a library's File view on shelves): a click folds or opens it
    Shelf(usize, usize),
    /// the small Empty button at the right end of the sidebar's Recycle Bin row
    SideBinEmpty,
    /// Settings: category i of the list on the left
    SetCat(u8),
    SideThisPc,
    SideSettings,
    SideEdge,
    /// header divider on the right edge of a column (pane, ColId::to_u8())
    ColEdge(usize, u8),
    /// column header button (pane, ColId::to_u8())
    Header(usize, u8),
    /// empty area of the column header strip (right-click opens column chooser)
    HeaderBg(usize),
    /// horizontal scrollbar of a Details pane
    HScroll(usize),
    /// "Choose columns" modal dialog controls: 0 cancel, 1 OK, 2 move up, 3 move down, 4 reset defaults
    ColDlg(u8),
    /// row i in the "Choose columns" modal dialog
    ColDlgRow(usize),
    Row(usize, usize),
    ListBg(usize),
    PaneHead(usize),
    Xfer,
    Scope(u8),
    Filter(u8),
    MenuItem(usize),
    MenuQuick(u8),
    SubItem(usize),
    /// the pin action of an "Open with" app row
    SubPin(usize),
    Drop(usize),
    Pv(u8),
    Job(u64, u8),
    Clash(u64, u8),
    SameChoice(u64),
    XferHead(u8),
    Toast(u8),
    /// the update card: 0 Update / Try again, 1 Later
    Upd(u8),
    Pal(usize),
    Dlg(u8),
    DlgRow(usize),
    Set(u8),
    WhatIs(u8),
    Scroll(usize),
    /// an address bar suggestion
    Sug(usize),
    /// the status bar's view toggles at the bottom right (0 Details, 1 Grid)
    ViewQuick(u8),
    /// the Sort button of the top bar
    SortBtn,
    /// command bar buttons: 0 cut, 1 copy, 2 paste, 3 rename, 4 share, 5 delete, 6 more (...), 7 Details pane
    Cmd(u8),
    /// Details pane: 0 close
    Dp(u8),
    /// Details pane: the value of property row i (editable ones open a text box)
    DpRow(usize),
    Block,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Cleanup(crate::cleanup_page::Command),
    Open,
    /// search results and libraries: the file's own folder, with the file selected
    OpenLocation,
    OpenNewTab,
    /// "Open in Windows File Explorer" (folders and drives): always Windows' own Explorer
    OpenInExplorer,
    OpenWith,
    Preview,
    ExtractTo,
    ExtractHere,
    /// inside an archive: extract the picked items (or all of it) next to the archive
    ArcExtractSel,
    /// the Compress box (format, level, password)
    CompressDlg,
    /// WinRAR's own "Archive name and parameters" window (only offered when WinRAR is installed)
    CompressRar,
    WhatIs,
    CopyPath,
    Cut,
    Copy,
    Paste,
    /// paste into the selected folder (its own menu only)
    PasteInto,
    Eject,
    FormatDrive,
    /// BitLocker on the drive: 0 unlock (Windows' prompt), 1 lock, 2 Manage BitLocker
    Bde(u8),
    EmptyBin,
    Rename,
    Delete,
    DeleteForGood,
    Zip,
    NewFolder,
    NewDocument(&'static str, &'static str),
    NewMenu,
    Properties,
    /// "Run as administrator" (programs and scripts): the shell's runas verb, right under Open
    RunAsAdmin,
    SelectAll,
    Terminal,
    CopyToMenu,
    /// "Add to library" submenu (folders)
    AddToLibMenu,
    /// "Exclude from library" (folders inside a library)
    LibExclude,
    MoveToMenu,
    CopyOther,
    MoveOther,
    BatchRename,
    Split,
    Settings,
    Undo,
    Pin,
    /// "name - Shortcut.lnk" next to the item (or on the desktop where the folder cannot take it)
    CreateShortcut,
    /// put the item on the Start menu (All apps and search), or take it off
    StartMenu,
    Restore,
    ViewMenu,
    SortMenu,
    Transfers,
    Palette,
    Refresh,
    ToggleHidden,
    /// show or hide the Details pane (Alt+Shift+P)
    DetailsPane,
    /// Windows' Share sheet for the selection
    Share,
    /// tab menu (the tab is App::menu_tab)
    TabNew,
    TabClose,
    TabCloseOthers,
    TabCloseRight,
    TabDuplicate,
    /// sidebar menu (the item is App::menu_side)
    SideOpen,
    SideNewTab,
    SideUnpin,
    SideEject,
    SideFormatDrive,
    SideBde(u8),
    SideCopyPath,
    SideProps,
    SideEmptyBin,
    /// a library's menu (the library is App::menu_side): edit it, remove it
    LibEdit,
    LibRemove,
    /// turn a library off (kept, not shown in the sidebar or on This PC; on again in Settings > Libraries)
    LibHide,
    /// column header right-click menu actions (ColId::to_u8())
    ColToggle(u8),
    ColFitOne(u8),
    ColFitAll,
    ColReset,
    ColMore,
    /// "More options ›" (the shell's other verbs, Send to)
    MoreMenu,
    /// the menu of a text box (the box is App::menu_field), the EDIT control's own entries
    EditUndo,
    EditCut,
    EditCopy,
    EditPaste,
    EditDelete,
    EditSelectAll,
    None,
}

#[derive(Clone, Debug)]
pub struct MItem {
    pub label: String,
    pub glyph: u32,
    pub keys: String,
    pub act: Act,
    /// shell verb / text (Act::None + shell) or a value for dropdowns
    pub shell: Option<String>,
    pub value: i64,
    pub bold: bool,
    pub enabled: bool,
    pub sep: bool,
    pub sub: bool,
    pub checked: bool,
    /// the shell entry's own icon
    pub icon: Option<std::sync::Arc<fmcore::menu::Icon>>,
    /// a colour swatch instead of a glyph (accent picker)
    pub swatch: Option<u32>,
    /// an "Open with" app row: it has the pin action ("Always open .ext files with ...") with this tooltip
    pub pin: Option<String>,
}

impl MItem {
    pub fn new(label: &str, glyph: u32, act: Act) -> MItem {
        MItem { label: label.into(), glyph, keys: String::new(), act, shell: None, value: 0, bold: false, enabled: true, sep: false, sub: false, checked: false, icon: None, swatch: None, pin: None }
    }
    pub fn keys(mut self, k: &str) -> MItem {
        self.keys = k.into();
        self
    }
    pub fn sep(mut self) -> MItem {
        self.sep = true;
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropKind {
    CleanupScope,
    CleanupHidden,
    New,
    View,
    Sort,
    FType,
    FSize,
    FDate,
    Theme,
    Lang,
    OpenWith,
    Insert,
    Style,
    Digits,
    CopyTo,
    MoveTo,
    AddToLib,
    More,
    /// the command bar's "..." menu
    CmdMore,
    Shell,
    Look(u8),
}

pub struct CtxMenu {
    pub x: f32,
    pub y: f32,
    pub items: Vec<MItem>,
    pub paths: Vec<PathBuf>,
    pub bg: bool,
    pub seq: u64,
    /// the shell entries are still loading (only the "Open with" submenu shows it; the menu never changes size)
    pub loading: bool,
    pub shell: Vec<fmcore::menu::MenuItem>,
    pub apps: Vec<(fmcore::shell::Handler, Option<std::sync::Arc<fmcore::menu::Icon>>)>,
    /// our own less used entries (Compress, Pin, shortcuts): they open "More options"
    pub more: Vec<MItem>,
    pub at: Instant,
}

pub struct DropMenu {
    pub kind: DropKind,
    pub anchor: Rect,
    pub items: Vec<MItem>,
    pub width: f32,
    pub at: Instant,
    /// a submenu of the context menu (stays with it)
    pub child: bool,
    /// the button that opened it: a click on that button while it is open only closes it
    pub by: Hit,
}

pub struct Pv {
    pub idx: usize,
    pub path: PathBuf,
    pub data: Option<preview::Data>,
    pub scroll: f32,
    pub at: Instant,
    pub from: Rect,
}

pub struct PItem {
    pub label: String,
    pub sub: String,
    pub folder: bool,
    pub glyph: u32,
    pub act: Act,
    pub loc: Option<Loc>,
    pub keys: Vec<&'static str>,
    pub hl: Vec<usize>,
}

pub struct Palette {
    pub field: Field,
    pub sel: usize,
    pub items: Vec<PItem>,
    pub at: Instant,
}

pub struct Rename {
    pub mode: u8,
    pub pattern: Field,
    pub find: Field,
    pub repl: Field,
    pub start: Field,
    pub digits: usize,
    pub focus: u8,
    pub items: Vec<Item>,
    pub rows: Vec<(String, String, Option<(u32, u32)>)>,
    pub problem: Option<String>,
    pub ai: Option<Vec<String>>,
    pub ai_busy: bool,
    pub ai_err: Option<String>,
    pub style: usize,
    pub seq: u64,
    pub at: Instant,
}

pub struct WhatIs {
    pub item: Item,
    pub answer: Option<Result<crate::ai::FileAnswer, String>>,
    pub facts: Vec<(String, String)>,
}

pub struct Toast {
    pub text: String,
    pub bold: String,
    pub undo: bool,
    pub err: bool,
    pub at: Instant,
    pub hover: bool,
}

pub struct Inline {
    pub pane: usize,
    pub path: PathBuf,
    pub field: Field,
}

/// The text boxes that take clicks, drags and the text menu like an EDIT control (masked boxes are `None`).
/// `Ren`: the rename dialog's pattern (0), start (1), find (2) and replace (3) boxes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FieldId {
    None,
    Inline,
    Path,
    Search,
    Palette,
    Ren(u8),
    /// the Details pane's value being edited
    Dp,
    /// the library editor: 0 name, 1 file types
    Lib(u8),
    /// the archive password box
    Pw,
    /// the Compress box: 0 name, 1 password, 2 password again
    Comp(u8),
}

/// What the password box goes on with once a password is typed.
#[derive(Clone, Debug)]
pub enum PwThen {
    /// run this Extract job again with the password
    Job(crate::jobs::ArcJob),
    /// list the inside of an archive whose names are encrypted
    Browse { tab: u64, pane: usize, seq: u64, archive: PathBuf },
    /// open one file from inside an archive
    Open { archive: PathBuf, inside: String },
}

/// The password box for an archive that needs one. The typed password is masked and never logged; once it opens the
/// archive it is kept in memory for that archive while the window runs (never on disk).
pub struct PwAsk {
    /// the archive's file name, shown in the box
    pub name: String,
    pub then: PwThen,
    pub field: Field,
    /// the last password did not open it
    pub wrong: bool,
    /// the eye button: the password is shown as typed
    pub show: bool,
}

/// The "Compress" box: format, level, optional password (ZIP / 7z) and, for 7z, encrypted names.
#[derive(Clone)]
pub struct CompDlg {
    /// when it opened (the pop-in)
    pub at: std::time::Instant,
    pub srcs: Vec<PathBuf>,
    pub dir: PathBuf,
    /// the new archive's name (the extension follows the format)
    pub name: Field,
    /// 0 ZIP, 1 7z, 2 tar.gz, 3 tar.zst
    pub fmt: u8,
    /// 0 store, 1 fast, 2 normal, 3 smallest
    pub level: u8,
    pub pw: Field,
    /// the password typed again (they must match)
    pub pw2: Field,
    /// show the password as text
    pub show: bool,
    /// 7z: encrypt the file names too
    pub names: bool,
    /// split into volumes: 0 no, 1 100 MB, 2 1 GB, 3 4 GB
    pub split: u8,
    /// the field with the keys: 0 name, 1 password, 2 again
    pub focus: u8,
}

/// Where a text box's text was drawn this frame (the text area, not the border) and its font size.
#[derive(Clone, Copy, Debug)]
pub struct FieldGeo {
    pub id: FieldId,
    pub r: Rect,
    pub size: f32,
}

pub struct DragIn {
    pub paths: Vec<PathBuf>,
    pub x: f32,
    pub y: f32,
    /// the folder under the pointer that lights up (a folder row / tile, sidebar place, tab, address crumb)
    pub target: Option<PathBuf>,
    /// where a drop goes now (the lit folder, else the pane's own folder)
    pub dest: Option<PathBuf>,
    pub effect: u32,
    /// the source gave a drag image (the shell draws it, with our "Move to ..." line): no card of our own
    pub image: bool,
    /// what is lit, and since when (resting on another tab opens it)
    pub hl: Hit,
    pub hl_at: Instant,
    /// a test drag inside this window (`wfm gui drag`): no OLE, the mouse handlers drive it
    pub internal: bool,
}

#[derive(Clone)]
pub struct UiSettings {
    pub sizes: bool,
    pub ext: bool,
    pub hidden: bool,
    pub ask_delete: bool,
    pub scope_pc: bool,
    /// pictures open in the built-in viewer (else in the Windows default app)
    pub viewer: bool,
}

pub struct SetState {
    pub ev_running: Option<bool>,
    pub ev_total: u32,
    pub msg: Option<String>,
    pub msg_ok: bool,
}

pub struct App {
    pub cleanup: crate::cleanup_page::Page,
    pub hwnd: HWND,
    pub gfx: Gfx,
    pub t: Theme,
    pub ui: UiSettings,
    /// Settings > Search: the rules for This PC searches
    pub sp: SearchPrefs,
    /// Settings > Search folder tree: open folders, their sub-folders (read once), the rows as painted
    pub place_open: HashSet<PathBuf>,
    pub place_kids: HashMap<PathBuf, Vec<PathBuf>>,
    pub place_rows: Vec<PathBuf>,
    pub tabs: Vec<Tab>,
    pub cur: usize,
    pub next_id: u64,
    pub w: f32,
    pub h: f32,
    pub hits: Vec<(Rect, Hit)>,
    pub hover: Hit,
    pub nc_hover: Hit,
    pub nc_down: Hit,
    pub pressed: Hit,
    pub mx: f32,
    pub my: f32,
    pub drives: Vec<Drive>,
    /// the live drive list: notices, re-reads, ejects (drives.rs)
    pub dw: crate::drives::DriveWatch,
    pub recent: Vec<fmcore::pins::Recent>,
    /// watches Windows' Recent folder, so a file opened anywhere shows up at once (no restart)
    pub recent_watch: Option<fmcore::watch::Watcher>,
    pub frequent: Vec<PathBuf>,
    /// folders opened count for Frequent (off while the window starts and brings back its tabs)
    pub counting: bool,
    /// This PC opened from a sidebar group title: scroll to its section once it is listed (3 the tabs; 0 the top)
    pub pc_jump: Option<u8>,
    /// when This PC's tab last changed (its tiles fade in), and the chosen tab's highlight (x, width) sliding
    pub pc_tab_at: Instant,
    pub pc_tab_f: (crate::motion::Follow, crate::motion::Follow),
    pub side: Vec<(String, u32, u32, Loc)>,
    /// the tab / sidebar item a tab or sidebar menu is for
    pub menu_tab: Option<usize>,
    /// attributes and change time of pinned folders (their own icons)
    pub dir_attr: HashMap<PathBuf, (u32, u64)>,
    /// the tooltip shown now: (target, text, where the pointer was)
    pub tip: Option<(Hit, String, f32, f32)>,
    /// address bar: folders that complete the typed path, the picked one, and which request they answer
    pub sug: Vec<String>,
    pub sug_sel: Option<usize>,
    pub sug_seq: u64,
    /// rows and tabs drawn this frame with the width their name had (for tooltips of cut names)
    pub name_w: Vec<(Hit, f32)>,
    pub menu_side: Option<Loc>,
    /// tab strip that does not fit: scrolled by this much, the most it can scroll, where it shows, and the (active tab, tab count) last brought into view
    pub tab_scroll: f32,
    pub tab_max: f32,
    pub tab_strip: Rect,
    pub tab_seen: (usize, usize),
    pub path_edit: Option<Field>,
    pub search_focus: bool,
    pub menu: Option<CtxMenu>,
    /// the right-click menu's width: as wide as its longest row needs (`paint::fit_menu`)
    pub menu_w: f32,
    pub drop: Option<DropMenu>,
    /// the Quick settings panel, while open
    pub qs: Option<crate::quick::Quick>,
    pub sub: Option<DropMenu>,
    pub pv: Option<Pv>,
    pub xfer_open: bool,
    pub palette: Option<Palette>,
    pub rename: Option<Rename>,
    pub whatis: Option<WhatIs>,
    pub dp: DetailsPane,
    pub toast: Option<Toast>,
    /// a newer version offered by the update server (the card at the bottom right)
    pub upd: Option<crate::upd::Upd>,
    /// the result of Settings > About > Check for updates ("Checking...", "Up to date", an error)
    pub upd_note: Option<String>,
    /// the size slider's track as last drawn (Quick settings or the View menu)
    pub size_track: Rect,
    pub gap_track: Rect,
    /// Settings > Recent > Items shown: its track as last drawn
    pub recent_track: Rect,
    pub inline: Option<Inline>,
    /// where the rename box was drawn this frame, and when it last refused a character (the tip under it)
    pub inline_rect: Rect,
    pub inline_tip: Option<Instant>,
    /// the text boxes drawn this frame, the box a selecting drag is in, and the box the open text menu is for
    pub field_geo: Vec<FieldGeo>,
    pub text_drag: Option<FieldGeo>,
    pub menu_field: FieldId,
    pub drag_in: Option<DragIn>,
    pub press: Option<(f32, f32, usize, usize)>,
    pub drag_scroll: Option<(usize, f32, f32)>,
    pub jobs: jobs::Shared,
    pub bg: Arc<Mutex<Vec<Msg>>>,
    pub ipc_in: Arc<Mutex<Vec<(String, std::sync::mpsc::Sender<String>)>>>,
    pub thumbs: HashMap<PathBuf, Option<(u32, u32, Vec<u8>)>>,
    pub bitmaps: HashMap<PathBuf, Option<ID2D1Bitmap>>,
    pub bmp_target: usize,
    pub thumb_q: Arc<(Mutex<Vec<PathBuf>>, Condvar)>,
    /// real file icons (shell), made off the UI thread
    pub icons: crate::sicons::Icons,
    /// Details-view metadata properties loaded off the UI thread
    pub meta: crate::cols::MetaCache,
    /// Windows' app picker was opened: when the window is active again, file-type icons are made anew
    pub assoc_stale: bool,
    /// registry fingerprint of file associations so external default-app changes refresh icons automatically
    pub assoc_sig: u64,
    pub thumb_asked: HashSet<PathBuf>,
    pub sizes: HashMap<PathBuf, HashMap<String, u64>>,
    /// folders whose size pass is still running (their unknown cells show "…")
    pub sizes_busy: HashSet<PathBuf>,
    /// per-directory sequence counter for folder-size passes (rejects stale overlapping replies)
    pub sizes_seq: HashMap<PathBuf, u64>,
    /// monotonic sequence for Space preview / PDF page loads (rejects stale rapid page turns)
    pub pv_seq: u64,
    /// Accent = Follow desktop: the wallpaper as a small colour grid and its colour behind the window now
    pub wall: Option<theme::Wall>,
    pub desk: Option<crate::gfx::C>,
    /// icon rail scroll (short windows) and how far it can go
    pub rail_scroll: f32,
    pub rail_max: f32,
    /// sidebar (expanded or rail) scroll with momentum, its visible area, and "show the selected item" after a move
    pub side_sf: crate::motion::Follow,
    pub side_area: Rect,
    pub side_reveal: bool,
    /// scroll of a menu / dropdown / submenu taller than the window, keyed by when it opened
    pub pop_scroll: [(Option<Instant>, f32, f32); 3],
    pub menu_gen: u64,
    pub recycle: Vec<fmcore::recycle::Recycled>,
    /// items in the Recycle Bin (None until counted): the sidebar's Empty button shows only when it holds some
    pub bin_items: Option<u64>,
    pub set: SetState,
    pub ai_on: bool,
    pub open_with: Option<(PathBuf, Vec<fmcore::shell::Handler>)>,
    pub started: Instant,
    pub first_paint_ms: Option<f64>,
    pub first_list_ms: Option<f64>,
    pub shooting: bool,
    pub mica: bool,
    pub caret_on: bool,
    pub forced_dark: Option<bool>,
    pub last_error: Option<String>,
    pub key_field: Field,
    pub key_focus: bool,
    /// Settings > AI Search: the sign-in window of this site is open (0 = DeepSeek, 1 = Mistral)
    pub ai_signing: Option<u8>,
    /// the library editor (new or edit), the library waiting for "Remove?" and the Settings category shown
    pub lib_edit: Option<crate::libs::LibEdit>,
    pub lib_remove: Option<String>,
    pub set_cat: u8,
    pub confirm: Option<(String, Act)>,
    pub pw_ask: Option<PwAsk>,
    pub comp: Option<CompDlg>,
    /// the Compress box while it fades away after closing
    pub comp_out: Option<(CompDlg, std::time::Instant)>,
    pub pending_rename: Option<PathBuf>,
    pub toast_job: Option<u64>,
    pub shot_hover: bool,
    /// handling a `wfm gui` command (synthetic mouse)
    pub synthetic: bool,
    pub done_seen: HashSet<u64>,
    /// jobs whose clash question was already shown
    pub asked_jobs: HashSet<u64>,
    pub dragging_out: bool,
    /// type-ahead text and when the last letter came
    pub ta_text: String,
    pub ta_at: Option<Instant>,
    /// Settings > Personalize (look.json)
    pub look: crate::look::Look,
    /// hover and press amounts (eased)
    pub hov_f: crate::motion::Fades<Hit>,
    pub press_f: crate::motion::Fades<Hit>,
    /// drop-target light of a folder row / tile, sidebar place, tab or crumb while files are dragged over it
    pub drop_f: crate::motion::Fades<Hit>,
    /// slow double-click rename: the last plain click on a row (item, when), the press that may rename (item, x,
    /// y), and the rename waiting for the double-click time to pass
    pub last_click: Option<(PathBuf, Instant)>,
    pub slow_click: Option<(PathBuf, f32, f32)>,
    pub rename_due: Option<PathBuf>,
    /// a plain press on one item of a multiple selection: a click (no drag) leaves only that item selected
    pub press_collapse: bool,
    /// menus that are closing (painted fading out, without hits)
    pub menu_out: Option<(CtxMenu, Instant)>,
    pub drop_out: Option<(DropMenu, bool, Instant)>,
    /// when the search box turned into AI Search mode (no hits, AI on): drives its icon animation
    pub ai_armed: Option<Instant>,
    pub marquee: Option<Marquee>,
    /// press on the empty part of a row: a drag there starts the marquee, not a drag-out
    pub press_ws: bool,
    /// sidebar edge drag: (start x, start width)
    pub side_drag: Option<(f32, f32)>,
    /// the sidebar's order, its drag and its slides (sidebar.rs)
    pub sb: crate::sidebar::SideState,
    /// the Details columns: a held divider or header, and how they glide (colmove.rs)
    pub cm: crate::colmove::ColMove,
    /// horizontal scrollbar drag: (pane, start x, start hscroll)
    pub hscroll_drag: Option<(usize, f32, f32)>,
    /// "Choose columns" modal dialog
    pub col_chooser: Option<crate::cols::ColChooser>,
    /// the Quick settings size slider is being dragged
    /// the slider being dragged (Q_SIZE or Q_GAP)
    pub qs_drag: Option<u8>,
    /// Grid thumbnails are made at 128 px (at 96 DPI) times this (percent: 100, 150, 200), read by the thumbnail
    /// thread for each request; raised when the Grid size slider needs sharper pictures
    pub thumb_zoom: Arc<std::sync::atomic::AtomicU32>,
    /// narrow window: the sidebar is open (as the rail) although the window is too narrow for it
    pub side_open: bool,
    /// Ctrl / Shift of a test drag (`wfm gui drag ... ctrl`)
    pub test_mods: Option<(bool, bool)>,
    /// height of the Settings page (scroll limit)
    pub settings_h: f32,
    pub caret_timer: bool,
    /// hits are not recorded (painting a closing menu)
    pub no_hits: bool,
    pub offscreen: bool,
    /// the OS can draw a backdrop (Windows 11 22H2+, not --no-mica)
    pub can_mica: bool,
    pub accent_field: Option<Field>,
    /// Settings > Accent > Custom (open while `accent_field` is): the colour field's place and the place picked
    /// (hue, colourfulness; kept so a grey keeps its hue)
    pub pick_rect: Rect,
    pub pick: (f32, f32),
    /// the view each folder was last shown in (views.json)
    pub views: ViewMemory,
    /// Grid view folder previews: a folder's first pictures (None while being looked up), and the lookup queue
    pub peeks: HashMap<PathBuf, Option<Vec<PathBuf>>>,
    pub peek_q: Arc<(Mutex<Vec<PathBuf>>, Condvar)>,
}

/// The Details pane: the item it shows, its properties and the value being edited.
#[derive(Default)]
pub struct DetailsPane {
    /// what the properties are of (the single selected item, else the folder shown)
    pub path: Option<PathBuf>,
    pub props: Vec<fmcore::props::Prop>,
    pub loading: bool,
    pub err: Option<String>,
    pub seq: u64,
    /// (row, text box) of the value being edited
    pub edit: Option<(usize, Field)>,
    /// a value on its way into the file: (row, text shown meanwhile)
    pub saving: Option<(usize, String)>,
    pub scroll: f32,
}

/// Rubber-band selection: start in content coordinates (scroll included), end in window coordinates.
pub struct Marquee {
    pub pane: usize,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub base: HashSet<PathBuf>,
    pub ctrl: bool,
    pub shift: bool,
}

/// WFILES_TRACE is set (read once).
pub fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("WFILES_TRACE").is_ok())
}

pub fn trace(msg: &str) {
    if trace_on() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("wfiles-trace.log")) {
            let warp = unsafe { GetModuleHandleW(w!("d3d10warp.dll")).is_ok() };
            let _ = writeln!(f, "{msg}{}", if warp { "  [warp loaded]" } else { "" });
        }
    }
}

impl App {
    pub fn scale(&self) -> f32 {
        self.gfx.scale()
    }

    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.cur]
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.cur]
    }

    pub fn pane(&self) -> &Pane {
        self.tabs[self.cur].pane()
    }

    pub fn pane_mut(&mut self) -> &mut Pane {
        self.tabs[self.cur].pane_mut()
    }

    pub fn post(&self, m: Msg) {
        post_bg(&self.bg, self.hwnd.0 as isize, m);
    }

    /// Run `f` on a worker thread; its message comes back to the UI thread.
    pub fn spawn(&self, f: impl FnOnce() -> Msg + Send + 'static) {
        let bg = self.bg.clone();
        let hw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let _c = fmcore::util::com();
            let m = f();
            post_bg(&bg, hw, m);
        });
    }

    /// Run a search on THE search thread. Everything answers one IPC query at a time and cannot cancel one, so a
    /// thread per key made old queries queue in front of the newest when typing fast. One thread; per pane only the
    /// newest request waits (a newer one replaces it), and it is sent when the running one is back.
    pub fn spawn_search(&self, tab: u64, pane: usize, f: impl FnOnce() -> Msg + Send + 'static) {
        static WORKER: std::sync::Once = std::sync::Once::new();
        let (m, cv) = &*SEARCH_SLOT;
        {
            let mut q = m.lock().unwrap();
            q.retain(|j| j.0 != (tab, pane));
            q.push(((tab, pane), Box::new(f), self.bg.clone(), self.hwnd.0 as isize));
        }
        cv.notify_one();
        WORKER.call_once(|| {
            std::thread::spawn(|| {
                let _c = fmcore::util::com();
                let (m, cv) = &*SEARCH_SLOT;
                loop {
                    let job = {
                        let mut q = m.lock().unwrap();
                        while q.is_empty() {
                            q = cv.wait(q).unwrap();
                        }
                        q.remove(0)
                    };
                    let (_, f, bg, hw) = job;
                    let msg = f();
                    post_bg(&bg, hw, msg);
                }
            });
        });
    }

    /// Run a phone walk on its own single thread (MTP is serial per device, and a slow walk must never block
    /// Everything searches in other tabs). Per pane only the newest request waits; older queued ones are replaced.
    pub fn spawn_phone_search(&self, tab: u64, pane: usize, f: impl FnOnce() -> Msg + Send + 'static) {
        static WORKER: std::sync::Once = std::sync::Once::new();
        let (m, cv) = &*PHONE_SEARCH_SLOT;
        {
            let mut q = m.lock().unwrap();
            q.retain(|j| j.0 != (tab, pane));
            q.push(((tab, pane), Box::new(f), self.bg.clone(), self.hwnd.0 as isize));
        }
        cv.notify_one();
        WORKER.call_once(|| {
            std::thread::spawn(|| {
                let _c = fmcore::util::com();
                let (m, cv) = &*PHONE_SEARCH_SLOT;
                loop {
                    let job = {
                        let mut q = m.lock().unwrap();
                        while q.is_empty() {
                            q = cv.wait(q).unwrap();
                        }
                        q.remove(0)
                    };
                    let (_, f, bg, hw) = job;
                    let msg = f();
                    post_bg(&bg, hw, msg);
                }
            });
        });
    }

    /// Ask for the next frame (~60 fps). Only called while something moves; the timer stops itself after one tick.
    pub fn anim(&self) {
        unsafe {
            SetTimer(Some(self.hwnd), T_ANIM, 15, None);
        }
    }

    /// Hover amount 0..1 of a hit (eased in and out).
    pub fn hk(&self, h: Hit) -> f32 {
        if self.shooting {
            // `wfm gui shot FILE --hover`: show the hovered item as fully hovered (tests of hover-only UI)
            if self.shot_hover && (self.hover == h || self.nc_hover == h) { 1.0 } else { 0.0 }
        } else {
            self.hov_f.get(h)
        }
    }

    /// Press amount 0..1 of a hit.
    pub fn pk(&self, h: Hit) -> f32 {
        if self.shooting { 0.0 } else { self.press_f.get(h) }
    }

    pub fn save_look(&self) {
        self.look.save();
    }

    /// A Grid size change ended (slider released, arrow key): save it, and when the tiles now need sharper
    /// pictures than the ones made, make them again at the larger size (smaller tiles keep the sharper ones).
    pub fn grid_size_done(&mut self) {
        self.save_look();
        let need = thumb_zoom_for(self.look.grid);
        if need > self.thumb_zoom.load(std::sync::atomic::Ordering::Relaxed) {
            self.thumb_zoom.store(need, std::sync::atomic::Ordering::Relaxed);
            self.thumbs.retain(|_, v| v.is_none());
            self.bitmaps.clear();
            self.thumb_asked.clear();
        }
    }

    /// Backdrop type and the render target's transparency, live.
    pub fn apply_backdrop(&mut self) {
        let on = self.can_mica && self.look.backdrop != 3;
        unsafe {
            if self.can_mica {
                let v: i32 = self.look.dwm_backdrop();
                let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &v as *const i32 as *const _, 4);
            }
        }
        if on != self.mica {
            unsafe {
                let old = SetClassLongPtrW(self.hwnd, GCLP_HBRBACKGROUND, class_brush(on, &self.t).0 as isize);
                if old != 0 && old != GetStockObject(BLACK_BRUSH).0 as usize {
                    let _ = DeleteObject(HGDIOBJ(old as _));
                }
                if on {
                    // what Windows filled with the old colour would show through the panels: clear it
                    let mut rc = RECT::default();
                    let _ = GetClientRect(self.hwnd, &mut rc);
                    let dc = GetDC(Some(self.hwnd));
                    FillRect(dc, &rc, HBRUSH(GetStockObject(BLACK_BRUSH).0));
                    ReleaseDC(Some(self.hwnd), dc);
                }
            }
        }
        self.mica = on;
        self.gfx.set_alpha(on);
        self.gfx.set_see_through(self.look.see_through());
        crate::viewer::sync(self);
        self.invalidate();
    }

    pub fn timer(&self, id: usize, ms: u32) {
        unsafe {
            SetTimer(Some(self.hwnd), id, ms, None);
        }
    }

    /// Is the real pointer over the box a name is being renamed in? (for the I-beam cursor)
    pub fn over_inline(&self) -> bool {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let s = self.scale();
        self.inline_rect.has(pt.x as f32 / s, pt.y as f32 / s)
    }

    /// Is the real pointer on a column's divider? (asked now: this message comes before the mouse move's hover)
    pub fn over_col_edge(&self) -> bool {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let s = self.scale();
        matches!(self.hit_at(pt.x as f32 / s, pt.y as f32 / s), Hit::ColEdge(..))
    }

    /// Is the pointer over a text box (any of them, also the masked key box and the colour code box)? Then it is the
    /// I-beam, as over every Windows text box. Read from the last frame's hits, not the last mouse move.
    pub fn over_text_box(&self) -> bool {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let s = self.scale();
        let (x, y) = (pt.x as f32 / s, pt.y as f32 / s);
        let h = self.hit_at(x, y);
        self.field_under(x, y, h).is_some() || matches!(h, Hit::Set(15) | Hit::Set(50)) || matches!(h, Hit::LibDlg(10 | 11) if self.lib_edit.is_some())
    }

    pub fn dark(&self) -> bool {
        self.t.dark
    }

    /// What is really used to draw the window: the backdrop DWM reports, the render target's alpha mode and the
    /// opacity of each panel (for `wfm gui state` and the transparency proof).
    pub fn surfaces(&self) -> serde_json::Value {
        let mut bd = -1i32;
        unsafe {
            let _ = DwmGetWindowAttribute(self.hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &mut bd as *mut i32 as *mut _, 4);
        }
        let a = self.panel_alpha();
        let tint = self.tint();
        serde_json::json!({
            "dwm_backdrop": bd,
            "frame_extended": self.mica,
            "alpha_mode": if self.gfx.alpha_target { "premultiplied" } else { "ignore (opaque)" },
            "renderer": self.gfx.renderer,
            "titlebar": a, "tabs_active": a, "toolbar": a, "sidebar": a, "content": a, "cards": a, "menus": 1.0, "text": 1.0,
            "tint": {"hue": tint.hue.round(), "accent_chroma": (tint.chroma * 1000.0).round() / 1000.0, "source": if self.look.desktop { "desktop" } else if self.look.accent.is_some() { "accent" } else { "windows accent" }, "strength": crate::look::STRENGTHS[self.look.strength as usize % 3], "surface_chroma": (theme::surface_chroma(tint, self.t.dark, self.look.strength) * 1000.0).round() / 1000.0},
            "window": format!("#{:02X}{:02X}{:02X}", (self.t.mica_a.0 * 255.0).round() as u8, (self.t.mica_a.1 * 255.0).round() as u8, (self.t.mica_a.2 * 255.0).round() as u8),
            "layer": format!("#{:02X}{:02X}{:02X}", (self.t.layer.0 * 255.0).round() as u8, (self.t.layer.1 * 255.0).round() as u8, (self.t.layer.2 * 255.0).round() as u8),
        })
    }

    /// Opacity of every panel over the backdrop (1 when there is no backdrop to show).
    pub fn panel_alpha(&self) -> f32 {
        if self.mica { self.look.layer_alpha() } else { 1.0 }
    }

    /// The palette's base: always the accent (Windows' when Accent = Windows, else the chosen one). Nothing comes
    /// from the wallpaper.
    pub fn tint(&self) -> theme::Tint {
        theme::Tint::of(self.accent_colour())
    }

    /// The one colour the whole window follows: the chosen accent, the wallpaper's colour behind the window
    /// (Follow desktop), or the Windows accent.
    pub fn accent_colour(&self) -> crate::gfx::C {
        if self.look.desktop
            && let Some(c) = self.desk
        {
            return c;
        }
        accent_of(&self.look)
    }

    /// Follow desktop: read the wallpaper (off the UI thread; the cached grid while the file is the same).
    pub fn refresh_desk(&self) {
        if self.look.desktop {
            self.spawn(|| Msg::Wall(theme::cached_wall().or_else(theme::wallpaper_grid)));
        }
    }

    /// Follow desktop: the wallpaper's colour behind the window now, made vivid enough to be an accent.
    pub fn retint(&mut self) {
        if !self.look.desktop {
            return;
        }
        let Some(w) = &self.wall else { return };
        let (win, mon) = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            let hm = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(hm, &mut mi);
            let m = mi.rcMonitor;
            ((r.left as f32, r.top as f32, r.right as f32, r.bottom as f32), (m.left as f32, m.top as f32, m.right as f32, m.bottom as f32))
        };
        let t = w.tint_at(win, mon);
        let c = theme::oklch(0.60, t.chroma.clamp(0.10, 0.16), t.hue);
        if self.desk != Some(c) {
            self.desk = Some(c);
            self.apply_theme();
        }
    }

    pub fn apply_theme(&mut self) {
        let dark = match self.forced_dark {
            Some(d) => d,
            None => match self.look.theme {
                1 => false,
                2 => true,
                _ => theme::system_dark(),
            },
        };
        let custom = if self.look.desktop { self.desk.map(theme::to_hex) } else { self.look.accent };
        self.t = theme::make(dark, custom, self.tint(), self.look.strength);
        self.gfx.corner = if self.look.square { 0.0 } else { 1.0 };
        set_dark_frame(self.hwnd, dark);
        crate::viewer::sync(self);
        self.invalidate();
    }

    /// The sidebar shows as the icon rail: narrow window, split view, or collapsed by its menu button.
    pub fn rail(&self) -> bool {
        self.tab().split() || self.look.side_collapsed || self.auto_rail()
    }

    /// The window is too narrow for the full sidebar plus a usable list (about 600 px): icons only, by itself.
    pub fn auto_rail(&self) -> bool {
        self.w - self.look.side_w < 600.0
    }

    /// Very narrow window: no sidebar in the layout (the menu button in the top bar opens it as an overlay).
    pub fn side_hidden(&self) -> bool {
        self.w < 480.0
    }

    /// The full sidebar is open over the content (narrow window, opened with the menu button).
    pub fn side_overlay(&self) -> bool {
        self.side_open && (self.side_hidden() || (self.auto_rail() && !self.look.side_collapsed && !self.tab().split()))
    }

    /// The sidebar's width in the layout: while it opens from / closes to the icon rail, the width drawn now.
    pub fn side_w(&self) -> f32 {
        if self.sb.width.settled() { self.side_w_rest() } else { self.sb.width.value.max(0.0) }
    }

    /// Moves the sidebar's drawn width on (each frame): the menu button's switch between the full sidebar and the
    /// rail slides; any other change (a window resize, a drag of the edge) is taken at once.
    pub fn side_width_step(&mut self) {
        let target = self.side_w_rest();
        let kick = std::mem::take(&mut self.sb.width_kick);
        let f = &mut self.sb.width;
        if (f.target - target).abs() > 0.5 || !f.settled() {
            if kick || !f.settled() {
                if f.settled() {
                    f.set(f.target);
                }
                f.to(target);
                // quicker than the other springs (about 0.15 s): the whole layout moves with it
                self.sb.busy |= f.step_at(28.0);
            } else {
                f.set(target);
            }
        }
    }

    /// The sidebar's width at rest: none, the rail's, or the full sidebar's.
    pub fn side_w_rest(&self) -> f32 {
        if self.side_hidden() {
            0.0
        } else if self.rail() {
            // the floating rail: its card has a margin on the left
            if self.look.side_float { RAIL_W + 4.0 } else { RAIL_W }
        } else {
            self.look.side_w
        }
    }

    /// Everything above the content: the title bar, the address bar and, with the Command bar toolbar, that bar.
    pub fn top(&self) -> f32 {
        TITLE_H + BAR_H + if self.cmd_bar() { CMD_H } else { 0.0 }
    }

    /// Settings > Layout > Toolbar is "Command bar": Explorer's row of commands under the address bar.
    pub fn cmd_bar(&self) -> bool {
        self.look.toolbar == 1
    }

    /// The Details pane takes the right side of the content (not on Settings / Clean up, nor in a very narrow window).
    pub fn details_shown(&self) -> bool {
        self.look.details && self.details_fit()
    }

    /// There is room for the Details pane here.
    pub fn details_fit(&self) -> bool {
        !matches!(self.pane().loc, Loc::Settings | Loc::Cleanup) && self.main_rect().w > DETAILS_W + 320.0
    }

    /// The content layer (right of the sidebar, below the top bar).
    pub fn main_rect(&self) -> Rect {
        let x = self.side_w();
        Rect::new(x, self.top(), self.w - x, self.h - self.top())
    }

    // ------------------------------------------------------------------ sidebar
    /// Attributes and change time of a folder (for its own icon), read once and kept.
    pub fn dir_attrs(&mut self, p: &Path) -> (u32, u64) {
        if let Some(v) = self.dir_attr.get(p) {
            return *v;
        }
        use std::os::windows::fs::MetadataExt;
        let v = std::fs::metadata(p).map(|m| (m.file_attributes(), m.last_write_time())).unwrap_or((0, 0));
        self.dir_attr.insert(p.to_path_buf(), v);
        v
    }

    pub fn build_side(&mut self) {
        self.dir_attr.clear();
        let mut side = vec![];
        for (name, glyph, color) in [("Desktop", 0xE7F4u32, 0x2E7DD1u32), ("Downloads", 0xE896, 0x2E9E5B), ("Documents", 0xE8A5, 0x3A6FD8)] {
            if let Some(p) = known(name) {
                side.push((name.to_string(), glyph, color, Loc::Folder(p)));
            }
        }
        for p in fmcore::pins::pins() {
            if p.exists && Path::new(&p.path).is_dir() && !side.iter().any(|s| s.3 == Loc::Folder(PathBuf::from(&p.path))) {
                side.push((p.name.clone(), 0, 0, Loc::Folder(PathBuf::from(&p.path))));
            }
        }
        side.push(("Recycle Bin".into(), 0xE74D, 0, Loc::RecycleBin));
        self.side = side;
        // (unpinning drops the pin's place from the saved order)
        self.sb.order = fmcore::sideorder::SideOrder::load();
    }

    // ------------------------------------------------------------------ navigation
    pub fn select_tab(&mut self, i: usize) {
        self.cur = i;
        if self.pane().loc != Loc::Cleanup {
            self.stop_cleanup_review();
        }
    }

    /// A folder the user opened (in place or in a new tab) counts for This PC's Frequent tab; the list is written and
    /// read again off the UI thread, and every This PC that shows Frequent is listed again. Tabs brought back at
    /// start do not count.
    pub fn count_visit(&self, loc: &Loc) {
        if !self.counting {
            return;
        }
        if let Loc::Folder(d) = loc
            && !fmcore::phone::is(d)
        {
            let (d, n) = (d.clone(), self.look.recent_n.clamp(4, 16) as usize);
            self.spawn(move || {
                let _ = fmcore::frequent::bump(&d);
                Msg::Frequent(fmcore::frequent::top(n))
            });
        }
    }

    pub fn new_tab(&mut self, loc: Loc) {
        // Cleanup and a sidebar group's page open once: a second click goes back to the tab already open (Sajjad, 2026-12-08)
        if matches!(loc, Loc::Cleanup | Loc::Quick(_)) && let Some(i) = self.tabs.iter().position(|t| t.pane().loc == loc) {
            self.select_tab(i);
            self.invalidate();
            return;
        }
        self.next_id += 1;
        let view = self.tabs.get(self.cur).map(|t| t.view).unwrap_or(View::Details);
        let tab = Tab { id: self.next_id, panes: vec![Pane::new(loc.clone())], active: 0, view, split_at: Instant::now() };
        let at = if self.tabs.is_empty() { 0 } else { self.cur + 1 };
        self.tabs.insert(at, tab);
        self.apply_view(at);
        self.select_tab(at);
        self.path_edit = None;
        self.load(self.cur, 0, false);
        self.count_visit(&loc);
    }

    /// Cancel any in-flight walk/phone search and drop queued search work for `(tab_id, pane)`.
    pub fn cancel_search(&self, tab_id: u64, pane: usize) {
        if let Ok(mut m) = WALK_STOP.lock()
            && let Some(stop) = m.remove(&(tab_id, pane))
        {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        for slot in [&*SEARCH_SLOT, &*PHONE_SEARCH_SLOT] {
            if let Ok(mut q) = slot.0.lock() {
                q.retain(|j| j.0 != (tab_id, pane));
            }
        }
    }

    pub fn close_tab(&mut self, i: usize) {
        if self.tabs.get(i).is_some_and(|t| t.pane().loc == Loc::Cleanup) {
            if self.cleanup.moving() {
                return;
            }
            self.close_cleanup();
        }
        if let Some(tab) = self.tabs.get(i) {
            let tid = tab.id;
            for p in 0..tab.panes.len() {
                self.cancel_search(tid, p);
            }
        }
        if self.tabs.len() <= 1 {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        self.tabs.remove(i);
        if self.cur >= self.tabs.len() || self.cur > i {
            self.select_tab(self.cur.saturating_sub(1).min(self.tabs.len() - 1));
        }
        self.whatis = None;
        self.invalidate();
    }

    /// Keep the caches bounded over a long session: thumbnails, icons and their GPU bitmaps are dropped (and made
    /// again on demand) once they pass a limit. Called when the folder changes.
    pub fn trim_caches(&mut self) {
        if self.thumbs.len() > 300 {
            self.thumbs.clear();
            self.thumb_asked.clear();
        }
        if self.icons.done.len() > 1500 {
            self.icons.done.clear();
            self.icons.asked.clear();
        }
        if self.bitmaps.len() > 400 {
            self.bitmaps.clear();
        }
        if self.sizes.len() > 200 {
            self.sizes.clear();
        }
        if self.peeks.len() > 1500 {
            self.peeks.clear();
        }
    }

    pub fn go(&mut self, loc: Loc) {
        if self.pane().loc == Loc::Cleanup || loc == Loc::Cleanup {
            if loc == Loc::ThisPc && let Some(i) = self.tabs.iter().position(|t| t.pane().loc == Loc::ThisPc) {
                self.select_tab(i);
                self.invalidate();
            } else if self.pane().loc != loc {
                self.new_tab(loc);
            }
            return;
        }
        self.tip = None;
        self.side_reveal = true;
        self.trim_caches();
        let (t, p) = (self.cur, self.tabs[self.cur].active);
        self.go_in(t, p, loc, true);
    }

    pub fn go_in(&mut self, t: usize, p: usize, loc: Loc, history: bool) {
        // (a phone is not asked on this thread: its page says when it does not answer)
        if let Loc::Folder(dir) = &loc
            && !fmcore::phone::is(dir)
            && !dir.is_dir()
        {
            self.toast_err(&format!("Not found: {}", dir.display()));
            return;
        }
        self.tabs[t].visit(p, loc, history);
        self.after_move(t, p, None);
    }

    /// The tab shows its folder in the view that folder was last shown in (Details when never set).
    pub fn apply_view(&mut self, t: usize) {
        if let Some(v) = self.views.get(&self.tabs[t].pane().loc) {
            self.tabs[t].view = v;
        }
    }

    /// The user picked a view: this tab shows it, and the folder (or drive) opens in it from now on.
    pub fn set_view(&mut self, v: View) {
        self.tab_mut().view = v;
        let loc = self.pane().loc.clone();
        if self.views.set(&loc, v) {
            self.views.save();
        }
    }

    pub fn back(&mut self) {
        if let Some(i) = self.cleanup_back_tab() {
            self.select_tab(i);
            self.invalidate();
            return;
        }
        let (t, p) = (self.cur, self.tabs[self.cur].active);
        if let Some(entry) = self.tabs[t].step(p, true) {
            self.after_move(t, p, entry.into_search());
        }
    }

    pub fn forward(&mut self) {
        let (t, p) = (self.cur, self.tabs[self.cur].active);
        if let Some(entry) = self.tabs[t].step(p, false) {
            self.after_move(t, p, entry.into_search());
        }
    }

    pub fn up(&mut self) {
        let loc = self.pane().loc.clone();
        match loc {
            Loc::Folder(p) => {
                let parent = if fmcore::phone::is(&p) { fmcore::phone::parent(&p) } else { p.parent().map(|x| x.to_path_buf()) };
                let want = Some(p.clone());
                match parent {
                    Some(par) if par.as_os_str().len() > 0 => self.go(Loc::Folder(par)),
                    _ => self.go(Loc::ThisPc),
                }
                self.pane_mut().want = want;
                self.pane_mut().back_anim = true;
            }
            Loc::RecycleBin | Loc::Settings | Loc::Lib(_, None) | Loc::Quick(_) => self.go(Loc::ThisPc),
            // a library's folder: back to the library's list, with that folder selected
            Loc::Lib(id, Some(p)) => {
                self.go(Loc::Lib(id, None));
                self.pane_mut().want = Some(p);
                self.pane_mut().back_anim = true;
            }
            // inside an archive: one folder up, or out to the archive's own folder with the archive selected
            Loc::Archive(a, inner) => {
                let inner = fmcore::archive::norm(&inner);
                let want = Some(crate::arcview::virtual_path(&a, &inner));
                if inner.is_empty() {
                    self.go(a.parent().map(|d| Loc::Folder(d.to_path_buf())).unwrap_or(Loc::ThisPc));
                    self.pane_mut().want = Some(a.clone());
                } else {
                    let up = inner.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default();
                    self.go(Loc::Archive(a, up));
                    self.pane_mut().want = want;
                }
                self.pane_mut().back_anim = true;
            }
            Loc::Cleanup => {}
            Loc::ThisPc => {}
        }
    }

    pub(crate) fn after_move(&mut self, t: usize, p: usize, search: Option<Box<SearchView>>) {
        let restored = search.is_some();
        self.cancel_search(self.tabs[t].id, p);
        // every folder opened counts for This PC's Frequent tab
        let loc = self.tabs[t].panes[p].loc.clone();
        self.count_visit(&loc);
        {
            let pane = &mut self.tabs[t].panes[p];
            pane.search = None;
            pane.sel.clear();
            pane.focus = None;
            pane.anchor = None;
            pane.scroll = 0.0;
            pane.sf.set(0.0);
            pane.sf_written = 0.0;
            pane.error = None;
            pane.watch.clear();
            if let Some(search) = search {
                pane.restore_search(*search);
            }
        }
        if self.tabs[t].active == p {
            self.apply_view(t);
        }
        if t == self.cur {
            if self.pane().loc != Loc::Cleanup {
                self.stop_cleanup_review();
            }
            self.path_edit = None;
            self.search_focus = false;
            self.inline = None;
            if let Some(w) = &self.whatis
                && !self.tabs[t].panes[p].loc.path().map(|d| w.item.path.starts_with(d)).unwrap_or(false)
            {
                self.whatis = None;
            }
        }
        self.load(t, p, restored);
    }

    /// (Re)list a pane. `keep` = refresh in place (watch), keeps selection and scroll.
    pub fn load(&mut self, t: usize, p: usize, keep: bool) {
        let hidden = self.ui.hidden;
        let tab_id = self.tabs[t].id;
        let pane = &mut self.tabs[t].panes[p];
        pane.seq += 1;
        let seq = pane.seq;
        if !keep {
            pane.loading = true;
            pane.shown_at = Instant::now();
        }
        let loc = pane.loc.clone();
        match &loc {
            Loc::Lib(id, None) => {
                let lib = fmcore::libraries::get(id);
                // the library's own view: its folders, or its files in one run or on shelves
                let view = lib.as_ref().map(|l| if !l.files { 0 } else if l.shelves { 2 } else { 1 }).unwrap_or(0);
                if pane.lib_view != view {
                    pane.lib_view = view;
                    pane.items.clear();
                    pane.shelf_all.clear();
                    pane.shelves.clear();
                    pane.sel.clear();
                    pane.focus = None;
                    pane.anchor = None;
                    pane.scroll = 0.0;
                    pane.sf = crate::motion::Follow::default();
                    pane.loading = true;
                }
                self.spawn(move || {
                    let s = Instant::now();
                    let res = match lib {
                        None => Err("This library was removed".to_string()),
                        Some(lib) if view > 0 => fmcore::libraries::files(&lib, Duration::from_secs(8)).map(|(v, _)| v.into_iter().map(lib_file_item).filter(|i| i.attrs & 0x6 != 0x6 && (hidden || i.attrs & 0x2 == 0)).collect()),
                        Some(lib) => fmcore::libraries::folders(&lib, Duration::from_secs(6)).map(|r| r.folders.into_iter().map(lib_folder_item).collect()),
                    };
                    let res = res.map_err(|e| if e.contains("not running") { "Libraries need Everything (voidtools), and it is not running".to_string() } else { e });
                    Msg::Listed { tab: tab_id, pane: p, seq, res, ms: s.elapsed().as_secs_f64() * 1000.0 }
                });
            }
            Loc::Archive(archive, inner) => {
                let (archive, inner) = (archive.clone(), inner.clone());
                self.spawn(move || {
                    let s = Instant::now();
                    match crate::arcview::children(&archive, &inner, None) {
                        Err(e @ (fmcore::archive::Error::NeedPassword | fmcore::archive::Error::WrongPassword)) => Msg::AskPassword {
                            name: fmcore::archive::file_name(&archive),
                            then: PwThen::Browse { tab: tab_id, pane: p, seq, archive },
                            wrong: e == fmcore::archive::Error::WrongPassword,
                        },
                        res => Msg::Listed { tab: tab_id, pane: p, seq, res: res.map_err(|e| crate::arcview::say(&e)), ms: s.elapsed().as_secs_f64() * 1000.0 },
                    }
                });
            }
            Loc::Folder(dir) if fmcore::phone::is(dir) => {
                let dir = dir.clone();
                self.spawn(move || {
                    let s = Instant::now();
                    let res = fmcore::phone::list(&dir).map(|v| v.into_iter().filter(|e| hidden || !e.name.starts_with('.')).map(|e| Item::from_phone(&dir, e)).collect());
                    Msg::Listed { tab: tab_id, pane: p, seq, res, ms: s.elapsed().as_secs_f64() * 1000.0 }
                });
            }
            Loc::Folder(dir) | Loc::Lib(_, Some(dir)) => {
                let lib = loc.lib();
                let dir = dir.clone();
                // the Desktop shows what the real desktop shows: the user's and the Public Desktop's items together
                let public = if known("Desktop").map(|d| fmcore::util::path_eq(&d, &dir)).unwrap_or(false) { public_desktop() } else { None };
                if pane.watch.is_empty() {
                    for w in std::iter::once(dir.clone()).chain(public.clone()) {
                        let bg = self.bg.clone();
                        let hw = self.hwnd.0 as isize;
                        let d2 = dir.clone();
                        if let Ok(x) = fmcore::watch::Watcher::start(&w, false, move |_c| post_bg(&bg, hw, Msg::Changed { dir: d2.clone() })) {
                            pane.watch.push(crate::drives::Watch::new(x, self.hwnd));
                        }
                    }
                }
                let t0 = self.started;
                self.spawn(move || {
                    let s = Instant::now();
                    let res = fmcore::list::list_dir(&dir, hidden).map(|v| {
                        let mut items: Vec<Item> = v.iter().map(|e| Item::from_entry(&dir, e)).collect();
                        if let Some(pd) = &public
                            && let Ok(v2) = fmcore::list::list_dir(pd, hidden)
                        {
                            for e in &v2 {
                                if !items.iter().any(|i| i.name.eq_ignore_ascii_case(&e.name)) {
                                    items.push(Item::from_entry(pd, e));
                                }
                            }
                        }
                        // protected system files (hidden + system, e.g. desktop.ini) stay hidden, as in Explorer
                        items.retain(|i| i.attrs & 0x6 != 0x6);
                        // inside a library: only its kind of file
                        if let Some(l) = &lib {
                            items.retain(|i| !i.is_dir && l.matches_file(&i.name, i.size));
                        }
                        items
                    });
                    let _ = t0;
                    Msg::Listed { tab: tab_id, pane: p, seq, res, ms: s.elapsed().as_secs_f64() * 1000.0 }
                });
            }
            Loc::ThisPc | Loc::Quick(_) => {
                // a sidebar group's own page (Recent / Frequent / Pinned / Libraries) lists only that group
                let only = if let Loc::Quick(k) = &loc { Some(*k) } else { None };
                // the sections the user keeps on this page (Settings > Personalize > This PC)
                let drives: &[_] = if self.look.pc_drives && only.is_none() { &self.drives } else { &[] };
                let items = drives
                    .iter()
                    .map(|d| {
                        Item {
                            name: crate::drives::drive_name(d),
                            path: PathBuf::from(&d.root),
                            is_dir: true,
                            size: if d.total > 0 { Some(d.total) } else { None },
                            modified: 0,
                            attrs: 0,
                            kind: crate::ficons::Kind::Drive,
                            folder: if d.total > 0 { format!("{} free", crate::fmt::size(d.free)) } else { String::new() },
                            hl: vec![],
                            recycled: None,
                            empty: false,
                            count: 0,
                        }
                    })
                    .collect::<Vec<Item>>();
                let mut items = items;
                // Recent, Frequent or Pinned: the items of the tab shown (This PC > the tabs, like Explorer's Home)
                let dir_item = |a: &mut App, name: String, dir: PathBuf| {
                    let (attrs, modified) = a.dir_attrs(&dir);
                    Item {
                        name,
                        path: dir.clone(),
                        is_dir: true,
                        size: None,
                        modified,
                        attrs,
                        kind: crate::ficons::Kind::Folder,
                        folder: dir.parent().map(|x| x.display().to_string()).unwrap_or_default(),
                        hl: vec![],
                        recycled: None,
                        empty: false,
                        count: 0,
                    }
                };
                match only.or(self.look.pc_quick_tab()) {
                    Some(3) => items.extend(fmcore::libraries::all().iter().filter(|l| !l.hidden).map(crate::libs::lib_tile)),
                    Some(0) => {
                        // recently opened items that are still there
                        let recent: Vec<_> = self.recent.iter().filter(|r| r.exists).take(self.look.recent_n.clamp(4, 16) as usize).cloned().collect();
                        for r in recent {
                            let target = PathBuf::from(&r.target);
                            if items.iter().any(|i| i.path == target) {
                                continue;
                            }
                            let (attrs, modified) = if r.is_dir { self.dir_attrs(&target) } else { (0, 0) };
                            items.push(Item {
                                name: r.name.clone(),
                                path: target.clone(),
                                is_dir: r.is_dir,
                                size: None,
                                modified,
                                attrs,
                                kind: if r.is_dir { crate::ficons::Kind::Folder } else { crate::ficons::kind_of(&r.name, false) },
                                folder: target.parent().map(|x| x.display().to_string()).unwrap_or_default(),
                                hl: vec![],
                                recycled: None,
                                empty: false,
                                count: 0,
                            });
                        }
                    }
                    Some(1) => {
                        for dir in self.frequent.clone() {
                            if items.iter().any(|i| i.path == dir) {
                                continue;
                            }
                            let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string());
                            let it = dir_item(self, name, dir);
                            items.push(it);
                        }
                    }
                    Some(2) => {
                        let pins: Vec<(String, PathBuf)> = self.side.iter().filter_map(|(n, _, _, l)| if let Loc::Folder(d) = l { Some((n.clone(), d.clone())) } else { None }).collect();
                        for (name, dir) in pins {
                            let it = dir_item(self, name, dir);
                            items.push(it);
                        }
                    }
                    _ => {}
                }
                self.post(Msg::Listed { tab: tab_id, pane: p, seq, res: Ok(items), ms: 0.0 });
            }
            Loc::RecycleBin => {
                let (items, recs) = recycle_items();
                self.recycle = recs;
                self.refresh_bin();
                self.post(Msg::Listed { tab: tab_id, pane: p, seq, res: Ok(items), ms: 0.0 });
            }
            Loc::Settings => {
                pane.loading = false;
                self.refresh_settings();
            }
            Loc::Cleanup => pane.loading = false,
        }
        self.invalidate();
    }

    pub fn refresh_settings(&mut self) {
        self.refresh_cleanup_hidden();
        self.spawn(|| {
            let running = fmcore::evipc::available();
            let total = if running { fmcore::evipc::query("", 0, app_req(), 1, false, Duration::from_secs(2)).map(|r| r.total).unwrap_or(0) } else { 0 };
            Msg::EvStatus { running, total }
        });
    }

    /// Folder sizes of `dir` from the Everything index: one subtree query, summed per child folder.
    /// Folder sizes of `dir`, off the UI thread, streamed as they come: one Everything query per child folder
    /// (only the sizes of its files, through the IPC: about as fast as `wfm info`); a folder outside the index gets
    /// a short walk (the whole pass stops walking after 4 s). Truly empty folders (no entries) are marked
    /// EMPTY_DIR. Unknown stays unknown (the cell shows "…" while the pass runs, then nothing).
    pub fn ask_sizes(&mut self, dir: &Path) {
        if !self.ui.sizes {
            return;
        }
        let dir = dir.to_path_buf();
        let entry = self.sizes_seq.entry(dir.clone()).or_insert(0);
        *entry += 1;
        let seq = *entry;
        self.sizes_busy.insert(dir.clone());
        let bg = self.bg.clone();
        let hw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let mut sizes: HashMap<String, u64> = HashMap::new();
            let child_dirs: Vec<String> = std::fs::read_dir(&dir)
                .map(|rd| rd.flatten().filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false)).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            let mut last_post = Instant::now();
            let mut outside = vec![];
            for name in &child_dirs {
                let p = dir.join(name);
                let key = name.to_lowercase();
                if std::fs::read_dir(&p).map(|mut r| r.next().is_none()).unwrap_or(false) {
                    sizes.insert(key, EMPTY_DIR);
                    continue;
                }
                let q = format!("{} file:", fmcore::evipc::quote(&format!("{}\\", p.display())));
                match fmcore::evipc::size_sum(&q, 4_000_000, Duration::from_secs(4)) {
                    Ok(Some((n, sum))) if n > 0 => {
                        sizes.insert(key, sum);
                    }
                    // nothing indexed under a non-empty folder: outside the index (walked below)
                    _ => outside.push(name.clone()),
                }
                if last_post.elapsed() > Duration::from_millis(250) {
                    last_post = Instant::now();
                    post_bg(&bg, hw, Msg::Sizes { dir: dir.clone(), seq, sizes: sizes.clone(), done: false });
                }
            }
            for name in outside {
                let left = Duration::from_secs(4).saturating_sub(t0.elapsed());
                if left.is_zero() {
                    break;
                }
                let f = fmcore::info::folder_size(&dir.join(&name), false, left.min(Duration::from_millis(1500)));
                if f.complete {
                    sizes.insert(name.to_lowercase(), f.bytes);
                }
            }
            trace(&format!("sizes {}: {} of {} folders in {:.0} ms", dir.display(), sizes.len(), child_dirs.len(), t0.elapsed().as_secs_f64() * 1000.0));
            post_bg(&bg, hw, Msg::Sizes { dir, seq, sizes, done: true });
        });
    }

    /// The real folders behind a place: the Desktop is the user's Desktop plus the Public Desktop.
    pub fn sources(&self, dir: Option<PathBuf>) -> Vec<PathBuf> {
        let Some(d) = dir else { return vec![] };
        let mut v = vec![d.clone()];
        if known("Desktop").map(|k| fmcore::util::path_eq(&k, &d)).unwrap_or(false)
            && let Some(p) = public_desktop()
        {
            v.push(p);
        }
        v
    }

    /// The user's own places for ranking (lower case, trailing backslash): known folders, pins, recent places.
    fn own_places(&self) -> Vec<String> {
        let mut v: Vec<String> = vec![];
        let mut add = |p: &Path| {
            let mut s = p.to_string_lossy().to_lowercase();
            if !s.ends_with('\\') {
                s.push('\\');
            }
            v.push(s);
        };
        for (_, _, _, l) in &self.side {
            if let Loc::Folder(p) = l {
                add(p);
            }
        }
        if let Some(p) = public_desktop() {
            add(&p);
        }
        for r in &self.recent {
            if let Some(p) = Path::new(&r.target).parent() {
                add(p);
            }
        }
        v
    }

    /// The search box text changed by typing, pasting or deleting. Asks again only when the words changed (a space or
    /// a caret move asks nothing). With AI Search on, a sentence (3+ words), or words typed onto an AI answer or onto
    /// a search that found nothing, wait for a short pause first; the list below keeps its last answer meanwhile, so
    /// describing a file in your own words does not make the results blink on every word. Plain file-name typing
    /// still asks at once on every key.
    pub fn search_typed(&mut self) {
        let ai_on = self.ai_on;
        let dir = self.pane().dir();
        let tab_id = self.tab().id;
        let p = self.tab().active;
        let Some(s) = self.pane().search.as_ref() else { return };
        let words = fold_words(&s.field.text);
        if !words.is_empty() && words == s.asked {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_SEARCH);
            }
            self.invalidate();
            return;
        }
        let in_phone = dir.as_deref().is_some_and(fmcore::phone::is) && !s.pc;
        let can_refine = s.can_refine(s.field.text.trim(), plain_words(s.field.text.trim()));
        if in_phone && !words.is_empty() && !can_refine {
            // stop any previous phone walk immediately and wait briefly so typing a word does not restart MTP per key
            self.cancel_search(tab_id, p);
            self.timer(T_SEARCH, 250);
            self.invalidate();
            return;
        }
        let calm = ai_on && !in_phone && !words.is_empty() && (s.ai.is_some() || s.was_empty || words.split(' ').count() >= 3);
        if calm {
            self.timer(T_SEARCH, 350);
        } else {
            self.start_search();
        }
        self.invalidate();
    }

    /// The pause after typing is over: search, unless the words are the ones already asked for.
    pub fn search_due(&mut self) {
        let Some(s) = self.pane().search.as_ref() else { return };
        let words = fold_words(&s.field.text);
        if words.is_empty() || words != s.asked {
            self.start_search();
        }
    }

    pub fn start_search(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_SEARCH);
        }
        let here = self.sources(self.pane().dir());
        // a place Everything does not index (a DVD, a mounted ISO, a FAT / exFAT stick): its folders are walked
        let walk = !self.pane().search.as_ref().is_some_and(|s| s.pc) && !here.is_empty() && here.iter().all(|d| fmcore::phone::is(d) || self.unindexed(d));
        let own = self.own_places();
        let sp = self.sp.clone();
        let show_hidden = self.ui.hidden;
        let tab_id = self.tab().id;
        let p = self.tab().active;
        // the pane's previous folder walk (if one runs) stops: this search replaces it
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(old) = WALK_STOP.lock().unwrap().insert((tab_id, p), stop.clone()) {
            old.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let Some(s) = self.pane_mut().search.as_mut() else { return };
        let seq = s.next_request();
        let words = s.field.text.trim().to_string();
        // "Show them for this search" holds for that search only: other words bring the hint row back
        if !s.asked.is_empty() && !fold_words(&words).starts_with(&s.asked) {
            s.junk = sp.junk;
        }
        // a search inside a system / temp folder (AppData, Temp) shows what is there: the hint row would hide it all
        s.scope_junk = !(s.pc || here.is_empty()) && here.iter().any(|d| crate::rank::junk(d));
        s.asked = fold_words(&words);
        if words.is_empty() {
            s.items.clear();
            s.all.clear();
            s.total = 0;
            s.busy = false;
            s.was_empty = false;
            s.done_words.clear();
            s.pending_words.clear();
            s.note.clear();
            self.invalidate();
            return;
        }
        // more letters typed onto a search whose answer was complete (every match came back): filter those rows
        // right here, no query, no wait
        if s.can_refine(&words, plain_words(&words)) {
            let lw = words.to_lowercase();
            let ws: Vec<&str> = lw.split_whitespace().collect();
            s.all.retain(|i| {
                let n = i.name.to_lowercase();
                ws.iter().all(|w| n.contains(w))
            });
            for i in s.all.iter_mut() {
                i.hl = match_ranges(&i.name, &words);
            }
            s.total = s.all.len() as u32;
            s.done_words = words;
            s.open.clear();
            s.rearrange();
            s.was_empty = s.items.is_empty();
            let pn = self.pane_mut();
            pn.scroll = 0.0;
            pn.sel.clear();
            pn.focus = None;
            pn.anchor = None;
            self.invalidate();
            return;
        }
        s.busy = true;
        s.own = own.clone();
        s.open.clear();
        let (junk, open) = (s.junk || s.scope_junk, s.open.clone());
        let mut q = s.query_with(&here, &sp);
        // a whole-PC search follows Settings > Search (a ticked-out folder's own row is dropped after the query)
        let whole = s.pc || here.is_empty();
        // the folders ticked in Settings under an unticked parent: the query cannot return their own rows, they are
        // put into the answer below (only when a folder passes the type / size / date filters)
        let own_rows = if whole && s.folder_rows_ok(&sp) && plain_words(&words.replace(' ', "")) { sp.own_rows(&words) } else { vec![] };
        // hidden items stay out of search unless "Show hidden files" is on (also everything inside hidden folders,
        // filtered below: Everything cannot ask about parents)
        if !show_hidden {
            // anything named with a dot (.vscode) or inside one (a path holding "\."); NOT attrib:H, which makes
            // Everything read every match from disk when attributes are not indexed (0.7 s, or a time-out for "a").
            // Hidden items go below, from the attributes the results already carry.
            q += " !\\.";
        }
        // not for 1-2 letters: they match millions and are rarely the final word
        let prefix = (plain_words(&words) && words.chars().count() >= 3).then(|| format!("startwith:{}{}", fmcore::evipc::quote(&words), &q[words.len().min(q.len())..]));
        let (ftype, fsize, fdate) = (s.ftype, s.fsize, s.fdate);
        let phone_dir = (!s.pc).then(|| here.first().filter(|d| fmcore::phone::is(d)).cloned()).flatten();
        s.pending_words = words.clone();
        if let Some(d) = phone_dir {
            // show any matching direct children of the already-loaded phone folder at once while MTP walks subfolders
            let now_ft = fmcore::util::now_ft();
            let ws: Vec<String> = words.split_whitespace().map(str::to_string).collect();
            let ws_lc: Vec<String> = ws.iter().map(|w| w.to_lowercase()).collect();
            let seed_folder = fmcore::phone::display(&d);
            let mut seed: Vec<Item> = vec![];
            let mut seen: HashSet<String> = HashSet::new();
            let loaded_items: Vec<Item> = if !self.pane().loading { self.pane().items.clone() } else { vec![] };
            for it in loaded_items {
                if !show_hidden && it.name.starts_with('.') {
                    continue;
                }
                let n = it.name.to_lowercase();
                if !ws_lc.iter().all(|w| n.contains(w.as_str())) {
                    continue;
                }
                if !matches_search_filters(ftype, fsize, fdate, &it.name, it.is_dir, it.size, it.modified, now_ft) {
                    continue;
                }
                let key = it.path.to_string_lossy().to_lowercase();
                if seen.insert(key) {
                    let mut it = it;
                    it.folder = seed_folder.clone();
                    it.hl = match_ranges(&it.name, &words);
                    seed.push(it);
                }
            }
            let seed_rows = crate::rank::arrange(&seed, &words, &own, junk, &open, now_ft);
            if let Some(s) = self.pane_mut().search.as_mut() {
                s.was_empty = false;
                s.done_words.clear();
                s.note.clear();
                s.ai = None;
                s.total = seed.len() as u32;
                s.all = seed.clone();
                s.items = seed_rows;
            }
            let pn = self.pane_mut();
            pn.scroll = 0.0;
            pn.sel.clear();
            pn.focus = None;
            pn.anchor = None;
            self.invalidate();
            let bg = self.bg.clone();
            let hw = self.hwnd.0 as isize;
            let has_filters = ftype + fsize + fdate > 0 || !show_hidden;
            let cap = if has_filters { 1000 } else { 300 };
            self.spawn_phone_search(tab_id, p, move || {
                let mut all = seed;
                let mut seen = seen;
                let outcome = fmcore::phone::search_stream(&d, &ws, cap, Duration::from_secs(20), &stop, |batch| {
                    let mut added = false;
                    for (f, e) in batch {
                        if all.len() >= 300 {
                            break;
                        }
                        if !show_hidden && e.name.starts_with('.') {
                            continue;
                        }
                        if !matches_search_filters(ftype, fsize, fdate, &e.name, e.is_dir, e.size, e.modified, now_ft) {
                            continue;
                        }
                        let path = f.join(&e.name);
                        let key = path.to_string_lossy().to_lowercase();
                        if !seen.insert(key) {
                            continue;
                        }
                        all.push(Item {
                            kind: crate::ficons::kind_of(&e.name, e.is_dir),
                            hl: match_ranges(&e.name, &words),
                            size: if e.is_dir { e.size.filter(|sz| *sz > 0) } else { e.size },
                            modified: e.modified,
                            attrs: 0,
                            folder: fmcore::phone::display(f),
                            is_dir: e.is_dir,
                            name: e.name.clone(),
                            path,
                            recycled: None,
                            empty: false,
                            count: 0,
                        });
                        added = true;
                    }
                    if added && !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let rows = crate::rank::arrange(&all, &words, &own, junk, &open, now_ft);
                        post_bg(&bg, hw, Msg::Found { tab: tab_id, pane: p, seq, res: Ok((all.len() as u32, all.clone())), rows, ai: None, done: false, complete: false });
                    }
                });
                if outcome == fmcore::phone::SearchStop::Cancelled {
                    return Msg::Nothing;
                }
                let complete = outcome == fmcore::phone::SearchStop::Complete && all.len() < 300;
                if outcome == fmcore::phone::SearchStop::TimedOut && all.is_empty() {
                    return Msg::Found { tab: tab_id, pane: p, seq, res: Err("Search stopped after 20 s — no matches found yet".into()), rows: vec![], ai: None, done: true, complete: false };
                }
                let rows = crate::rank::arrange(&all, &words, &own, junk, &open, now_ft);
                Msg::Found { tab: tab_id, pane: p, seq, res: Ok((all.len() as u32, all)), rows, ai: None, done: true, complete }
            });
            return;
        }
        self.spawn_search(tab_id, p, move || {
            // the 200 newest matches (attributes are not indexed: every extra row is read from disk), then a fast
            // second look (~20 ms) for names that START with the words: they rank best and may be older
            let req = fmcore::evipc::REQ_NAME | fmcore::evipc::REQ_PATH | fmcore::evipc::REQ_SIZE | fmcore::evipc::REQ_MODIFIED | fmcore::evipc::REQ_ATTRS;
            let mut r = if walk { Err(String::new()) } else { fmcore::evipc::query(&q, 200, req, fmcore::evipc::SORT_DATE_MODIFIED_DESC, false, Duration::from_secs(3)) };
            if let (Ok(r1), Some(pq)) = (r.as_mut(), prefix.as_ref())
                && r1.total as usize > r1.items.len()
                && let Ok(r2) = fmcore::evipc::query(pq, 100, req, fmcore::evipc::SORT_DATE_MODIFIED_DESC, false, Duration::from_secs(2))
            {
                let seen: HashSet<String> = r1.items.iter().map(|i| i.full().to_lowercase()).collect();
                r1.items.extend(r2.items.into_iter().filter(|i| !seen.contains(&i.full().to_lowercase())));
            }
            let item = |name: String, path: PathBuf, folder: String, is_dir: bool, size: Option<u64>, modified: u64, attrs: u32| Item {
                kind: crate::ficons::kind_of(&name, is_dir),
                hl: match_ranges(&name, &words),
                size: if is_dir { size.filter(|s| *s > 0) } else { size },
                modified,
                attrs,
                folder,
                is_dir,
                name,
                path,
                recycled: None,
                empty: false,
                count: 0,
            };
            let (res, complete): (Result<(u32, Vec<Item>), String>, bool) = match r {
                Ok(r) => {
                    let n = r.items.len();
                    // folders read once per run of the app (each keystroke searches again)
                    let mut cache = HIDDEN_DIRS.lock().unwrap();
                    let mut items: Vec<Item> = r
                        .items
                        .into_iter()
                        .filter(|i| !whole || sp.keeps(Path::new(&i.full())))
                        .filter(|i| show_hidden || i.attrs & 0x2 == 0 && !i.name.starts_with('.') && !in_hidden_folder(Path::new(&i.path), &mut cache))
                        .map(|i| item(i.name.clone(), PathBuf::from(i.full()), i.path.clone(), i.is_dir, i.size, i.modified, i.attrs))
                        .collect();
                    let gone = (n - items.len()) as u32;
                    // a ticked folder's own row (see `own_rows`): only when it exists, is a folder, is not hidden
                    // and is not in the answer already
                    let mut added = 0u32;
                    for p in &own_rows {
                        use std::os::windows::fs::MetadataExt;
                        let (Some(name), Some(parent)) = (p.file_name().map(|n| n.to_string_lossy().to_string()), p.parent()) else { continue };
                        if items.iter().any(|i| fmcore::util::path_eq(&i.path, p)) {
                            continue;
                        }
                        let Ok(md) = std::fs::metadata(p) else { continue };
                        if !md.is_dir() {
                            continue;
                        }
                        let attrs = md.file_attributes();
                        if !show_hidden && (attrs & 0x2 != 0 || name.starts_with('.') || p.to_string_lossy().contains("\\.") || in_hidden_folder(parent, &mut cache)) {
                            continue;
                        }
                        items.push(item(name, p.clone(), parent.to_string_lossy().to_string(), true, None, md.last_write_time(), attrs));
                        added += 1;
                    }
                    (Ok((r.total.saturating_sub(gone) + added, items)), true)
                }
                // Everything not running, or a place it does not index: the folder walk from fmcore (slower, this
                // place only: every real folder; stopped by a newer search)
                Err(_) => {
                    let mut all = vec![];
                    let mut err = None;
                    for dir in if here.is_empty() { vec![None] } else { here.iter().cloned().map(Some).collect() } {
                        if let Some(d) = dir.as_ref().filter(|d| fmcore::phone::is(d)) {
                            let ws: Vec<String> = words.split_whitespace().map(str::to_string).collect();
                            let found = fmcore::phone::search(d, &ws, 300, Duration::from_secs(12), &stop);
                            all.extend(found.into_iter().filter(|(_, e)| show_hidden || !e.name.starts_with('.')).map(|(f, e)| {
                                let p = f.join(&e.name);
                                item(e.name, p, fmcore::phone::display(&f), e.is_dir, e.size, e.modified, 0)
                            }));
                            continue;
                        }
                        let q = fmcore::search::Query { words: words.split_whitespace().map(|s| s.to_string()).collect(), in_dir: dir, top: 300, engine: fmcore::search::Engine::Walk, walk_limit_ms: 3000, stop: Some(stop.clone()), ..Default::default() };
                        match fmcore::search::search(&q) {
                            Ok(f) => all.extend(f.hits.into_iter().filter(|h| show_hidden || h.attrs & 0x2 == 0 && !h.name.starts_with('.')).map(|h| {
                                let folder = Path::new(&h.path).parent().map(|p| p.display().to_string()).unwrap_or_default();
                                item(h.name.clone(), PathBuf::from(&h.path), folder, h.is_dir, h.size, h.modified, h.attrs)
                            })),
                            Err(e) => err = Some(e),
                        }
                    }
                    let now_ft = fmcore::util::now_ft();
                    all.retain(|i| matches_search_filters(ftype, fsize, fdate, &i.name, i.is_dir, i.size, i.modified, now_ft));
                    let complete = all.len() < 300 && !stop.load(std::sync::atomic::Ordering::Relaxed);
                    match err {
                        Some(e) if all.is_empty() => (Err(e), false),
                        _ => (Ok((all.len() as u32, all)), complete),
                    }
                }
            };
            let rows = match &res {
                Ok((_, all)) => crate::rank::arrange(all, &words, &own, junk, &open, fmcore::util::now_ft()),
                Err(_) => vec![],
            };
            Msg::Found { tab: tab_id, pane: p, seq, res, rows, ai: None, done: true, complete }
        });
    }

    /// An error toast: red mark, the message made short (full paths become file names).
    pub fn toast_err(&mut self, e: &str) {
        let text = humanize(e);
        self.toast(&text, "", false);
        if let Some(t) = self.toast.as_mut() {
            t.err = true;
        }
    }

    pub fn toast(&mut self, text: &str, bold: &str, undo: bool) {
        self.toast = Some(Toast { text: text.into(), bold: bold.into(), undo, err: false, at: Instant::now(), hover: false });
        self.timer(T_TOAST, 500);
        self.anim();
        self.invalidate();
    }

    // ------------------------------------------------------------------ background messages
    pub fn take_bg(&mut self) {
        let msgs: Vec<Msg> = std::mem::take(&mut *self.bg.lock().unwrap());
        for m in msgs {
            self.apply(m);
        }
        self.invalidate();
    }

    pub fn find_pane(&mut self, tab: u64, pane: usize) -> Option<(usize, usize)> {
        let t = self.tabs.iter().position(|t| t.id == tab)?;
        (pane < self.tabs[t].panes.len()).then_some((t, pane))
    }

    fn apply(&mut self, m: Msg) {
        match m {
            Msg::Cleanup(id, update) => self.cleanup_updated(id, update),
            Msg::Upd(m) => self.upd_apply(m),
            Msg::LibFolder(p) => self.lib_folder_add(p),
            Msg::BinCount(n) => {
                if n != self.bin_items {
                    self.bin_items = n;
                    self.invalidate();
                }
            }
            Msg::Listed { tab, pane, seq, res, ms } => {
                let Some((t, p)) = self.find_pane(tab, pane) else { return };
                if self.tabs[t].panes[p].seq != seq {
                    return;
                }
                let dir = self.tabs[t].panes[p].dir();
                let sizes = dir.as_ref().and_then(|d| self.sizes.get(d)).cloned();
                let pn = &mut self.tabs[t].panes[p];
                pn.loading = false;
                match res {
                    Ok(mut items) => {
                        if let Some(s) = &sizes {
                            for it in items.iter_mut().filter(|i| i.is_dir) {
                                let v = s.get(&it.name.to_lowercase()).copied();
                                it.empty = v == Some(EMPTY_DIR);
                                it.size = v.map(|x| if x == EMPTY_DIR { 0 } else { x });
                            }
                        }
                        if pn.lib_view == 2 && pn.loc.is_lib_list() {
                            // File view on shelves: shelves A-Z, files A-Z on each, folded ones kept folded
                            let roots = pn.loc.lib().map(|l| l.paths).unwrap_or_default();
                            pn.shelf_all = items;
                            pn.reshelve(&roots);
                        } else {
                            pn.items = items;
                            pn.shelves.clear();
                            pn.shelf_all.clear();
                            pn.sort_items_with_meta(Some(&self.meta));
                        }
                        pn.error = None;
                        let searching = pn.searching();
                        if !searching {
                            let names: HashSet<PathBuf> = pn.items.iter().map(|i| i.path.clone()).collect();
                            pn.sel.retain(|s| names.contains(s));
                            if let Some(w) = pn.want.take()
                                && let Some(i) = pn.items.iter().position(|it| fmcore::util::path_eq(&it.path, &w))
                            {
                                pn.sel.clear();
                                pn.sel.insert(pn.items[i].path.clone());
                                pn.focus = Some(i);
                                pn.anchor = Some(i);
                                pn.kb = true;
                                self.scroll_to(t, p, i);
                            }
                        }
                        if self.first_list_ms.is_none() {
                            self.first_list_ms = Some(self.started.elapsed().as_secs_f64() * 1000.0);
                            trace(&format!("first list {:.1} ms (list itself {ms:.1} ms)", self.first_list_ms.unwrap()));
                        }
                        if !searching && let Some(d) = dir.filter(|d| matches!(self.tabs[t].panes[p].loc, Loc::Folder(_)) && !fmcore::phone::is(d)) {
                            self.ask_sizes(&d);
                        }
                        if let Some(pr) = self.pending_rename.take() {
                            if self.tabs[t].panes[p].items.iter().any(|i| i.path == pr) {
                                self.inline_rename_pub(pr);
                            } else {
                                self.pending_rename = Some(pr);
                            }
                        }
                    }
                    Err(e) => {
                        pn.items.clear();
                        pn.shelves.clear();
                        pn.shelf_all.clear();
                        pn.error = Some(e);
                        // its drive was ejected or unplugged (or the folder deleted): up to what still exists, no error page
                        self.left_gone_folder(t, p);
                    }
                }
                self.anim();
            }
            Msg::Sizes { dir, seq, sizes, done } => {
                if self.sizes_seq.get(&dir).copied().unwrap_or(0) != seq {
                    return;
                }
                if done {
                    self.sizes_busy.remove(&dir);
                }
                for tab in &mut self.tabs {
                    for pn in &mut tab.panes {
                        if pn.dir().map(|d| fmcore::util::path_eq(&d, &dir)).unwrap_or(false) {
                            for it in pn.items.iter_mut().filter(|i| i.is_dir) {
                                let v = sizes.get(&it.name.to_lowercase()).copied();
                                it.empty = v == Some(EMPTY_DIR);
                                it.size = v.map(|x| if x == EMPTY_DIR { 0 } else { x });
                            }
                            if pn.sort.0 == SortCol::Size {
                                pn.sort_items();
                            }
                        }
                    }
                }
                self.sizes.insert(dir, sizes);
            }
            Msg::Found { tab, pane, seq, res, rows, ai, done, complete } => {
                let Some((t, p)) = self.find_pane(tab, pane) else { return };
                let Some(s) = self.tabs[t].panes[p].search.as_mut() else { return };
                if s.seq != seq {
                    return;
                }
                let was_empty_before = s.all.is_empty();
                s.busy = !done;
                // the words this answer is for (a later keystroke may filter it locally only when the walk finished completely)
                if done {
                    s.done_words = if ai.is_none() && complete && res.is_ok() { std::mem::take(&mut s.pending_words) } else { String::new() };
                }
                s.ai = ai;
                match res {
                    Ok((total, items)) => {
                        s.total = total;
                        s.all = items;
                        s.items = rows;
                        s.note.clear();
                        s.was_empty = done && s.ai.is_none() && s.items.is_empty();
                    }
                    Err(e) => {
                        s.items.clear();
                        s.all.clear();
                        s.total = 0;
                        s.note = e;
                        s.was_empty = false;
                    }
                }
                let pn = &mut self.tabs[t].panes[p];
                // keep scroll/selection intact while more streaming results arrive for the same query
                if (done && was_empty_before) || (done && pn.sel.is_empty() && pn.scroll == 0.0) || (!done && was_empty_before) {
                    pn.scroll = 0.0;
                    // new results select nothing (the keys stay in the search box; Enter opens the first result)
                    pn.sel.clear();
                    pn.focus = None;
                    pn.anchor = None;
                }
            }
            Msg::Drives(seq, d) => self.drives_arrived(seq, d),
            Msg::Phones(seq, d) => self.phones_arrived(seq, d),
            Msg::Ejected { root, res } => self.ejected(root, res),
            Msg::Formatted(res) => {
                if let Err(e) = res {
                    self.toast_err(&e);
                }
                self.drives_changed();
                self.hold_again_soon();
            }
            Msg::Mounted { path, res } => self.mounted(path, res),
            Msg::Recent(r) => {
                let same = r.len() == self.recent.len() && r.iter().zip(&self.recent).all(|(a, b)| a.target == b.target && a.used == b.used && a.exists == b.exists);
                if !same {
                    self.recent = r;
                    // This PC lists them too: list it again where it is open
                    if self.tabs.iter().any(|t| t.panes.iter().any(|p| (p.loc == Loc::ThisPc && self.look.pc_recent) || p.loc == Loc::Quick(0))) {
                        self.timer(T_RELIST, 60);
                    }
                    self.invalidate();
                }
            }
            Msg::RecentDirty => self.timer(T_RECENT, 300),
            Msg::Frequent(f) => {
                if f != self.frequent {
                    self.frequent = f;
                    if self.tabs.iter().any(|t| t.panes.iter().any(|p| (p.loc == Loc::ThisPc && self.look.pc_quick_tab() == Some(1)) || p.loc == Loc::Quick(1))) {
                        self.timer(T_RELIST, 60);
                    }
                    self.invalidate();
                }
            }
            Msg::AskPassword { name, then, wrong } => {
                if let PwThen::Browse { tab, pane, seq, .. } = &then {
                    let live = self.find_pane(*tab, *pane).is_some_and(|(t, p)| self.tabs[t].panes[p].seq == *seq);
                    if !live {
                        return;
                    }
                }
                self.toast = None;
                self.pw_ask = Some(PwAsk { name, then, field: Field::default(), wrong, show: false });
                self.invalidate();
            }
            Msg::OpenTemp(p) => {
                self.toast = None;
                if let Err(e) = fmcore::shell::open_file(&p) {
                    self.toast_err(&e);
                }
            }
            Msg::Thumb { path, img } => {
                self.thumbs.insert(path.clone(), img);
                self.bitmaps.remove(&path);
            }
            Msg::Icon { key, px, img } => {
                self.icons.done.insert((key, px), img);
            }
            Msg::Meta { key, keys, vals } => {
                self.meta.insert(key, keys, vals);
            }
            Msg::Wall(w) => {
                if w.is_some() {
                    self.wall = w;
                    self.retint();
                }
            }
            Msg::PathSug { seq, items } => {
                if seq == self.sug_seq && self.path_edit.is_some() {
                    self.sug = items;
                    self.sug_sel = None;
                }
            }
            Msg::Changed { dir } => {
                let _ = dir;
                self.timer(T_RELIST, 180);
            }
            Msg::ShellMenu { seq, items, apps } => {
                if let Some(m) = self.menu.as_mut()
                    && m.seq == seq
                {
                    m.loading = false;
                    m.shell = items;
                    m.apps = apps.into_iter().map(|(h, i)| (h, i.map(std::sync::Arc::new))).collect();
                    if let Some(p) = m.paths.first() {
                        self.open_with = Some((p.clone(), m.apps.iter().map(|a| a.0.clone()).collect()));
                    }
                    // an open "Open with" submenu fills in place (only it may grow)
                    let fresh = crate::input::open_with_items(m);
                    if let Some(s) = self.sub.as_mut()
                        && s.child
                    {
                        match s.kind {
                            DropKind::OpenWith => s.items = fresh,
                            DropKind::More => s.items = crate::input::more_items(m),
                            _ => {}
                        }
                    }
                }
            }
            Msg::Preview { seq, data } => {
                if seq == self.pv_seq
                    && let Some(pv) = self.pv.as_mut()
                    && pv.path == data.path
                {
                    self.bitmaps.remove(&PathBuf::from(format!("pv:{}", data.path.display())));
                    pv.data = Some(data);
                }
            }
            Msg::WhatIs { path, res } => {
                if let Some(w) = self.whatis.as_mut()
                    && w.item.path == path
                {
                    w.answer = Some(res.map_err(|e| fmcore::ai::plain(&e, "AI")));
                }
            }
            Msg::Names { seq, res } => {
                if let Some(r) = self.rename.as_mut()
                    && r.seq == seq
                {
                    r.ai_busy = false;
                    match res {
                        Ok(n) => {
                            r.ai = Some(n);
                            r.ai_err = None;
                        }
                        Err(e) => r.ai_err = Some(fmcore::ai::plain(&e, "AI")),
                    }
                    crate::input::rename_preview(self);
                }
            }
            Msg::Toast { text, undo } => {
                self.toast(&text, "", undo);
                // a delete, an undo or a restore may have filled or emptied the Recycle Bin
                self.refresh_bin();
                // and a library has no folder to watch: its page is listed again
                if self.tabs.iter().any(|t| t.panes.iter().any(|p| p.loc.is_lib_list())) {
                    self.timer(T_RELIST, 300);
                }
            }
            Msg::ToastErr(e) => self.toast_err(&e),
            Msg::Refresh => self.refresh_all(),
            Msg::Nothing => {}
            Msg::ViewerReveal(p) => self.reveal_picture(&p),
            Msg::Props { path, seq, res } => {
                if seq == self.dp.seq && self.dp.path.as_ref() == Some(&path) {
                    self.dp.loading = false;
                    self.dp.saving = None;
                    match res {
                        Ok(v) => {
                            self.dp.props = v;
                            self.dp.err = None;
                        }
                        Err(e) => self.dp.err = Some(e),
                    }
                }
            }
            Msg::PropSaved { path, res } => {
                match res {
                    Ok(()) => {
                        // the file changed: its row (date, size, the columns of its properties) is read again
                        self.meta.changed(&path);
                        self.restat(&path);
                        self.refresh_all();
                        // read again without closing a box opened meanwhile (Tab to the next value)
                        if self.dp.path.as_ref() == Some(&path) {
                            self.dp.seq += 1;
                            let seq = self.dp.seq;
                            self.spawn(move || Msg::Props { res: fmcore::props::read(&path), path, seq });
                        }
                    }
                    Err(e) => {
                        self.dp.saving = None;
                        self.toast_err(&e);
                    }
                }
            }
            Msg::Peek { dir, files } => {
                self.peeks.insert(dir, Some(files));
            }
            Msg::EvStatus { running, total } => {
                self.set.ev_running = Some(running);
                self.set.ev_total = total;
            }
            Msg::KeyTest(r) => {
                self.set.msg_ok = r.is_ok();
                self.set.msg = Some(match r {
                    Ok(()) => "The key works".into(),
                    Err(e) => e,
                });
            }
            Msg::AiFlags { ai } => {
                self.ai_on = ai;
            }
            Msg::AiSign(r) => {
                self.ai_signing = None;
                self.refresh_ai_flags();
                if let Err(e) = r {
                    self.toast_err(&e);
                }
            }
            Msg::OpenWith { path, apps } => {
                self.open_with = Some((path, apps));
                crate::input::show_open_with(self);
            }
        }
    }

    pub fn refresh_ai_flags(&mut self) {
        self.ai_on = crate::ai::enabled();
        if !self.ai_on {
            self.stop_cleanup_review();
        }
    }

    /// Read the properties of `path` for the Details pane (off the UI thread; a newer request wins).
    pub fn dp_load(&mut self, path: PathBuf) {
        self.dp.seq += 1;
        let seq = self.dp.seq;
        self.dp.path = Some(path.clone());
        self.dp.loading = true;
        self.dp.edit = None;
        self.dp.err = None;
        self.dp.scroll = 0.0;
        self.spawn(move || Msg::Props { res: fmcore::props::read(&path), path, seq });
    }

    /// The first pictures of a folder for its Grid view preview: None until known (looked up off the UI thread,
    /// newest request first, so the tiles on screen come first while scrolling).
    pub fn peek(&mut self, dir: &Path) -> Option<Vec<PathBuf>> {
        if let Some(v) = self.peeks.get(dir) {
            return v.clone();
        }
        self.peeks.insert(dir.to_path_buf(), None);
        let (m, cv) = &*self.peek_q;
        m.lock().unwrap().push(dir.to_path_buf());
        cv.notify_one();
        None
    }

    /// Read the recent items again (off the UI thread) and watch Windows' Recent folder from now on. The folder may be
    /// missing while Windows' "Show recently opened items" is off: the watch then starts on a later call.
    pub fn recent_reload(&mut self) {
        if self.recent_watch.is_none()
            && let Some(d) = fmcore::pins::recent_dir().filter(|d| d.is_dir())
        {
            let (bg, hw) = (self.bg.clone(), self.hwnd.0 as isize);
            self.recent_watch = fmcore::watch::Watcher::start(&d, false, move |_c| post_bg(&bg, hw, Msg::RecentDirty)).ok();
        }
        let (n, kinds) = (self.look.recent_n.clamp(4, 16) as usize, self.look.recent_kinds);
        self.spawn(move || {
            // read more than shown: the kinds switched off are dropped first
            let all = fmcore::pins::recent(48).unwrap_or_default();
            Msg::Recent(all.into_iter().filter(|r| kinds & (1 << crate::look::recent_kind(r.is_dir, &r.target)) != 0).take(n).collect())
        });
        self.spawn(move || Msg::Frequent(fmcore::frequent::top(n)));
    }

    pub fn refresh_all(&mut self) {
        // folder previews are looked up again (their pictures may have changed)
        self.peeks.retain(|_, v| v.is_none());
        for t in 0..self.tabs.len() {
            for p in 0..self.tabs[t].panes.len() {
                // (This PC too: its Recent and Frequent tabs follow what was just opened)
                if matches!(self.tabs[t].panes[p].loc, Loc::Folder(_) | Loc::RecycleBin | Loc::Lib(_, _) | Loc::ThisPc | Loc::Quick(_)) {
                    self.load(t, p, true);
                }
            }
        }
        if self.tabs.iter().any(|t| t.panes.iter().any(|p| p.loc.is_lib_list())) {
            self.timer(T_LIBS, 1500);
        }
    }

    /// List the libraries' own pages again (their rows come from Everything).
    pub fn refresh_libs(&mut self) {
        for t in 0..self.tabs.len() {
            for p in 0..self.tabs[t].panes.len() {
                if self.tabs[t].panes[p].loc.is_lib_list() {
                    self.load(t, p, true);
                }
            }
        }
    }

    /// A file was written by us: its time and size in every list that shows it.
    fn restat(&mut self, path: &Path) {
        let Ok(m) = std::fs::metadata(path) else { return };
        let (size, time) = (m.len(), std::os::windows::fs::MetadataExt::last_write_time(&m));
        for pn in self.tabs.iter_mut().flat_map(|t| t.panes.iter_mut()) {
            let found = pn.search.iter_mut().flat_map(|s| s.items.iter_mut());
            for it in pn.items.iter_mut().chain(pn.shelf_all.iter_mut()).chain(found).filter(|i| i.path == path) {
                (it.size, it.modified) = (Some(size), time);
            }
        }
    }

    pub fn scroll_to(&mut self, t: usize, p: usize, i: usize) {
        let (y, h, view_h) = crate::paint::row_geom(self, t, p, i);
        let pane = &mut self.tabs[t].panes[p];
        if y < pane.scroll {
            pane.scroll = y;
        } else if y + h > pane.scroll + view_h {
            pane.scroll = y + h - view_h;
        }
        pane.scroll = pane.scroll.max(0.0);
    }

    /// Bitmap for a thumbnail (made for the current render target).
    pub fn thumb_bitmap(&mut self, path: &Path) -> Option<ID2D1Bitmap> {
        if self.bmp_target != self.gfx.target_id() {
            self.bitmaps.clear();
            self.bmp_target = self.gfx.target_id();
        }
        if let Some(b) = self.bitmaps.get(path) {
            return b.clone();
        }
        match self.thumbs.get(path) {
            Some(Some((w, h, px))) => {
                let b = self.gfx.make_bitmap(*w, *h, px);
                self.bitmaps.insert(path.to_path_buf(), b.clone());
                b
            }
            Some(None) => None,
            None => {
                if !self.thumb_asked.contains(path) {
                    self.thumb_asked.insert(path.to_path_buf());
                    let (m, cv) = &*self.thumb_q;
                    m.lock().unwrap().push(path.to_path_buf());
                    cv.notify_one();
                }
                None
            }
        }
    }

    /// The real (shell) icon of a file as a bitmap at `size` DIP, or None while it loads (or for folders).
    pub fn icon_bitmap(&mut self, path: &Path, name: &str, is_dir: bool, attrs: u32, modified: u64, size: f32) -> Option<ID2D1Bitmap> {
        let key = crate::sicons::key_of(path, name, is_dir, attrs, modified)?;
        let px = crate::sicons::bucket(size * self.gfx.scale());
        if self.bmp_target != self.gfx.target_id() {
            self.bitmaps.clear();
            self.bmp_target = self.gfx.target_id();
        }
        let bkey = PathBuf::from(format!("icon|{px}|{key}"));
        if let Some(b) = self.bitmaps.get(&bkey) {
            return b.clone();
        }
        let k = (key, px);
        match self.icons.done.get(&k) {
            Some(Some((w, h, img))) => {
                let b = self.gfx.make_bitmap(*w, *h, img);
                self.bitmaps.insert(bkey, b.clone());
                b
            }
            Some(None) => None,
            None => {
                if self.icons.asked.insert(k.clone()) {
                    let (m, cv) = &*self.icons.q;
                    m.lock().unwrap().push((k.0, k.1, path.to_path_buf()));
                    cv.notify_one();
                }
                None
            }
        }
    }

    /// Draw an item's icon: the shell's when ready, else the vector icon of its type.
    pub fn item_icon(&mut self, path: &Path, name: &str, is_dir: bool, kind: crate::ficons::Kind, r: crate::gfx::Rect, t: &crate::theme::Theme) {
        self.item_icon_a(path, name, is_dir, 0, 0, kind, r, t)
    }

    /// Same, knowing the item's attributes and time (folders with their own icon: read-only / system + desktop.ini).
    #[allow(clippy::too_many_arguments)]
    pub fn item_icon_a(&mut self, path: &Path, name: &str, is_dir: bool, attrs: u32, modified: u64, kind: crate::ficons::Kind, r: crate::gfx::Rect, t: &crate::theme::Theme) {
        // a DVD drive or a mounted ISO: the disc, as in the sidebar and on This PC
        if kind == crate::ficons::Kind::Drive && self.is_disc(path) {
            return crate::ficons::disc(&self.gfx, t, r);
        }
        match self.icon_bitmap(path, name, is_dir, attrs, modified, r.w) {
            Some(b) => self.gfx.bitmap(&b, r, 1.0),
            None => crate::ficons::draw(&self.gfx, t, kind, r),
        }
    }

    // ------------------------------------------------------------------ screenshot
    pub fn shot(&mut self, path: &str) -> Result<(), String> {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
            let dc = CreateCompatibleDC(None);
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| e.message())?;
            let old = SelectObject(dc, bmp.into());
            if !self.gfx.begin_offscreen(dc, w as u32, h as u32) {
                return Err("offscreen target failed".into());
            }
            self.shooting = true;
            self.paint();
            self.shooting = false;
            self.gfx.end_offscreen();
            let _ = GdiFlush();
            let n = (w * h * 4) as usize;
            let mut px = std::slice::from_raw_parts(bits as *const u8, n).to_vec();
            for p in px.chunks_exact_mut(4) {
                p[3] = 255;
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            self.invalidate();
            let img = fmcore::thumb::Image { width: w as u32, height: h as u32, bgra: px };
            fmcore::thumb::save_png(&img, Path::new(path))
        }
    }

    pub fn state_json(&self) -> serde_json::Value {
        use serde_json::json;
        let q = self.jobs.0.lock().unwrap();
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .map(|t| {
                json!({
                    "title": t.title(), "view": t.view.name(), "split": t.split(), "active_pane": t.active,
                    "panes": t.panes.iter().map(|p| json!({
                        "location": p.loc.display(),
                        "items": p.items.len(),
                        "rows": p.rows().len(),
                        "first_rows": p.rows().iter().take(12).map(|i| i.name.clone()).collect::<Vec<_>>(),
                        "selected": p.selected().iter().map(|i| i.name.clone()).collect::<Vec<_>>(),
                        "search": p.search.as_ref().map(|s| json!({"text": s.field.text, "this_pc": s.pc, "total": s.total, "busy": s.busy, "note": s.note})),
                        "loading": p.loading, "error": p.error, "scroll": p.scroll,
                        "folder_sizes_known": p.items.iter().filter(|i| i.is_dir && i.size.is_some()).count(),
                        "back": p.back.len(), "forward": p.fwd.len(), "watching": p.watch.len(),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let overlay = if self.pv.is_some() {
            "preview"
        } else if self.menu.is_some() {
            "menu"
        } else if self.lib_edit.is_some() {
            "library"
        } else if self.rename.is_some() {
            "rename"
        } else if self.palette.is_some() {
            "palette"
        } else if self.xfer_open {
            "transfers"
        } else if self.drop.is_some() {
            "dropdown"
        } else {
            ""
        };
        let details = self.details_shown().then(|| {
            let props: Vec<_> = self.dp.props.iter().map(|p| json!({"key": p.key, "label": p.label, "value": p.value, "writable": p.writable})).collect();
            let editing = self.dp.edit.as_ref().map(|e| json!({"key": self.dp.props.get(e.0).map(|p| p.key.clone()), "text": e.1.text}));
            json!({"path": self.dp.path, "loading": self.dp.loading, "error": self.dp.err, "editing": editing, "saving": self.dp.saving.as_ref().map(|s| s.1.clone()), "props": props})
        });
        let previews: HashMap<String, usize> = self.peeks.iter().filter_map(|(k, v)| v.as_ref().filter(|v| !v.is_empty()).map(|v| (k.display().to_string(), v.len()))).collect();
        let mut v = json!({
            "ok": true, "tabs": tabs, "current_tab": self.cur, "overlay": overlay,
            "menu_items": self.menu.as_ref().map(|m| m.items.iter().map(|i| i.label.clone()).collect::<Vec<_>>()),
            "dropdown": self.drop.as_ref().map(|d| d.items.iter().map(|i| i.label.clone()).collect::<Vec<_>>()),
            "path_edit": self.path_edit.as_ref().map(|f| f.text.clone()),
            "inline_rename": self.inline.as_ref().map(|f| f.field.text.clone()),
            "inline_edit": self.inline.as_ref().map(|f| json!({"anchor": f.field.anchor, "caret": f.field.caret, "selected": f.field.selected(), "scroll": f.field.scroll, "can_undo": f.field.can_undo(), "rect": [self.inline_rect.x, self.inline_rect.y, self.inline_rect.w, self.inline_rect.h]})),
            "path_sel": self.path_edit.as_ref().map(|f| json!([f.anchor, f.caret])),
            "search_sel": self.pane().search.as_ref().map(|s| json!([s.field.anchor, s.field.caret])),
            "drag": self.drag_in.as_ref().map(|d| json!({"items": d.paths.len(), "lit": format!("{:?}", d.hl), "target": d.target, "dest": d.dest, "effect": d.effect})),
            "whatis": self.whatis.as_ref().map(|w| json!({"path": w.item.path, "answer": w.answer.as_ref().map(|a| match a { Ok(a) => json!({"what": a.what, "actions": a.actions}), Err(e) => json!({"error": e}) })})),
            "rename_rows": self.rename.as_ref().map(|r| r.rows.iter().map(|x| format!("{} -> {}", x.0, x.1)).collect::<Vec<_>>()),
            "rename_problem": self.rename.as_ref().and_then(|r| r.problem.clone()),
            "preview": self.pv.as_ref().map(|p| json!({"path": p.path, "loaded": p.data.is_some(), "kind": p.data.as_ref().map(|d| format!("{:?}", d.kind)), "meta": p.data.as_ref().map(|d| d.meta.clone())})),
            "toast": self.toast.as_ref().map(|t| format!("{}{}", t.text, t.bold)),
            "jobs": q.jobs.iter().map(|j| json!({"id": j.id, "title": j.title(), "state": format!("{:?}", j.state), "done": j.done, "total": j.total, "clashes": j.open_clashes(), "identical_skipped": j.identical, "errors": j.errors, "dest": j.dest})).collect::<Vec<_>>(),
            "theme": if self.t.dark { "dark" } else { "light" }, "mica": self.mica, "hwnd": self.hwnd.0 as isize,
            "look": self.look.to_json(), "marquee": self.marquee.is_some(), "hover": format!("{:?}", self.hover),
            "surfaces": self.surfaces(),
            "size": [self.w, self.h], "rail": self.rail(),
            "drives": self.drives.len(), "drive_list": self.drives_json(), "sidebar": self.side.iter().map(|s| s.0.clone()).collect::<Vec<_>>(),
            "ai_buttons": self.ai_on,
            "cleanup": self.cleanup_status(),
            "first_paint_ms": self.first_paint_ms, "first_list_ms": self.first_list_ms,
            "last_error": self.last_error,
            "viewer": crate::viewer::state(),
            "picture_viewer": self.ui.viewer,
            "details": details,
            "folder_previews": previews,
            "views_remembered": self.views.to_json()["views"].as_array().map(|a| a.len()).unwrap_or(0),
        });
        // (one json! of everything goes past the macro's recursion limit)
        let more = json!({
            "libraries": crate::libs::lib_json(),
            "lib_editor": self.lib_edit.as_ref().map(|e| json!({"id": e.id, "name": e.name.text, "types": e.exts.text, "folders": e.paths, "excluded": e.excluded, "icon": e.icon, "first": e.first, "focus": e.focus, "error": e.err})),
            "confirm": self.confirm.as_ref().map(|c| c.0.clone()),
            "settings_category": SET_CATS[self.set_cat as usize % SET_CATS.len()].2,
            "caption_hover": format!("{:?}", self.nc_hover), "caption_fade": [self.hov_f.get(Hit::Min), self.hov_f.get(Hit::Max), self.hov_f.get(Hit::Close)],
            "sidebar": self.side_json(),
            "bin_items": self.bin_items,
            "lib_view": self.pane().lib_view, "shelves": self.pane().shelves.iter().map(|s| json!({"name": s.name, "files": s.total, "folded": s.closed})).collect::<Vec<_>>()
        });
        if let (Some(o), Some(m)) = (v.as_object_mut(), more.as_object()) {
            o.extend(m.clone());
        }
        v
    }
}

/// "already exists: C:\\Users\\x\\a.md" -> "Already exists: a.md" (paths shortened to their names).
pub fn humanize(e: &str) -> String {
    // a path starts at "X:\" or "\\" and runs to a quote, ": ", ", ", " to <another path>", or the end, so
    // names with spaces ("a b.txt", "Program Files") stay whole
    let cs: Vec<char> = e.chars().collect();
    let starts = |i: usize| -> bool {
        (i + 2 < cs.len() && cs[i].is_ascii_alphabetic() && cs[i + 1] == ':' && cs[i + 2] == '\\' && (i == 0 || !cs[i - 1].is_alphanumeric()))
            || (i + 1 < cs.len() && cs[i] == '\\' && cs[i + 1] == '\\' && (i == 0 || cs[i - 1] == ' ' || cs[i - 1] == '"'))
    };
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        if !starts(i) {
            out.push(cs[i]);
            i += 1;
            continue;
        }
        let mut j = i + 2;
        // a bare drive root before a space ("G:\ is in use ...") is the whole path
        let bare_root = cs[i] != '\\' && i + 3 < cs.len() && cs[i + 3] == ' ';
        if bare_root {
            j = i + 3;
        }
        while !bare_root && j < cs.len() {
            let rest: String = cs[j..cs.len().min(j + 4)].iter().collect();
            if cs[j] == '"' || cs[j] == '\'' || rest.starts_with(": ") || rest.starts_with(", ") || (rest.starts_with(" to ") && starts(j + 4)) {
                break;
            }
            j += 1;
        }
        let path: String = cs[i..j].iter().collect();
        let path = path.trim_end_matches(['.', ')', ' ']);
        let name = Path::new(path.trim_end_matches('\\')).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string());
        // drop quotes that already wrapped the path
        if out.ends_with('"') || out.ends_with('\'') {
            out.pop();
        }
        out += &format!("\u{201C}{name}\u{201D}");
        i = i + path.chars().count();
        if i < cs.len() && (cs[i] == '"' || cs[i] == '\'') {
            i += 1;
        }
    }
    let mut c = out.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => out,
    }
}

#[cfg(test)]
mod humanize_tests {
    #[test]
    fn paths_with_spaces() {
        assert_eq!(super::humanize(r"already exists: C:\Users\x\a b.txt"), "Already exists: \u{201C}a b.txt\u{201D}");
        assert_eq!(super::humanize(r#"cannot open "C:\Program Files\App\x y.dll": access denied"#), "Cannot open \u{201C}x y.dll\u{201D}: access denied");
        assert_eq!(super::humanize(r"cannot move C:\a b\c d.txt to D:\e f\g: in use"), "Cannot move \u{201C}c d.txt\u{201D} to \u{201C}g\u{201D}: in use");
        assert_eq!(super::humanize("no path here"), "No path here");
        // a bare drive root ends at its backslash (the sentence after it is not a path)
        assert_eq!(super::humanize(r"G:\ is in use. Close the files, then try again."), "\u{201C}G:\\\u{201D} is in use. Close the files, then try again.");
        assert_eq!(super::humanize(r"cannot open G:\: access denied"), "Cannot open \u{201C}G:\\\u{201D}: access denied");
    }
}

/// The chosen accent colour, else the Windows accent, else Windows' default blue (Follow desktop starts here
/// until the wallpaper is read).
pub fn accent_of(look: &crate::look::Look) -> crate::gfx::C {
    look.accent.map(crate::gfx::C::hex).or_else(theme::windows_accent_base).unwrap_or(crate::gfx::C::hex(0x0067C0))
}

/// The palette's base for a look (start-up: Follow desktop uses its cached wallpaper colour when there is one).
pub fn tint_for(look: &crate::look::Look) -> theme::Tint {
    theme::Tint::of(accent_of(look))
}

/// Give the pages this window is not using now back to Windows (EmptyWorkingSet): they come back on demand.
/// Private memory is unchanged; only what sits in RAM shrinks.
pub fn trim_memory() {
    unsafe {
        let _ = windows::Win32::System::Threading::SetProcessWorkingSetSize(windows::Win32::System::Threading::GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

pub fn app_req() -> u32 {
    fmcore::evipc::REQ_NAME
}

pub fn post_bg(bg: &Arc<Mutex<Vec<Msg>>>, hw: isize, m: Msg) {
    bg.lock().unwrap().push(m);
    unsafe {
        let _ = PostMessageW(Some(HWND(hw as *mut _)), WM_BG, WPARAM(0), LPARAM(0));
    }
}

pub fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

pub fn set_dark_frame(hwnd: HWND, dark: bool) {
    let v: i32 = dark as i32;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const i32 as *const _, 4);
    }
}

pub fn mods() -> (bool, bool, bool) {
    unsafe { (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0, GetKeyState(VK_MENU.0 as i32) < 0) }
}

fn app_of(hw: isize) -> Option<&'static mut App> {
    unsafe {
        let p = GetWindowLongPtrW(HWND(hw as *mut _), GWLP_USERDATA) as *mut App;
        if p.is_null() { None } else { Some(&mut *p) }
    }
}

fn sink_of(hw: isize) -> Option<&'static mut dyn crate::dnd::Sink> {
    app_of(hw).map(|a| a as &mut dyn crate::dnd::Sink)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
        if ptr.is_null() {
            if msg == WM_NCCALCSIZE && wp.0 != 0 {
                return LRESULT(0);
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let app = &mut *ptr;
        let s = app.scale();
        match msg {
            WM_NCCALCSIZE if wp.0 != 0 => {
                if IsZoomed(hwnd).as_bool() {
                    let p = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                    let dpi = GetDpiForWindow(hwnd);
                    let f = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    let fy = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    p.rgrc[0].left += f;
                    p.rgrc[0].right -= f;
                    p.rgrc[0].top += fy;
                    p.rgrc[0].bottom -= fy;
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let (sx, sy) = lparam_xy(lp);
                let mut pt = POINT { x: sx, y: sy };
                let _ = ScreenToClient(hwnd, &mut pt);
                let (x, y) = (pt.x as f32 / s, pt.y as f32 / s);
                let maxed = IsZoomed(hwnd).as_bool();
                let b = 6.0;
                if !maxed {
                    let (l, r, t, bt) = (x < b, x > app.w - b, y < b, y > app.h - b);
                    let code = match (l, r, t, bt) {
                        (true, _, true, _) => HTTOPLEFT,
                        (_, true, true, _) => HTTOPRIGHT,
                        (true, _, _, true) => HTBOTTOMLEFT,
                        (_, true, _, true) => HTBOTTOMRIGHT,
                        (true, ..) => HTLEFT,
                        (_, true, ..) => HTRIGHT,
                        (_, _, true, _) => HTTOP,
                        (.., true) => HTBOTTOM,
                        _ => 0,
                    };
                    if code != 0 {
                        return LRESULT(code as isize);
                    }
                }
                if y < TITLE_H {
                    return LRESULT(match app.hit_at(x, y) {
                        Hit::Min => HTMINBUTTON,
                        Hit::Max => HTMAXBUTTON,
                        Hit::Close => HTCLOSE,
                        Hit::None => {
                            if app.menu.is_some() || app.drop.is_some() || app.palette.is_some() {
                                HTCLIENT
                            } else {
                                HTCAPTION
                            }
                        }
                        _ => HTCLIENT,
                    } as isize);
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_NCMOUSEMOVE => {
                let h = match wp.0 as u32 {
                    HTMINBUTTON => Hit::Min,
                    HTMAXBUTTON => Hit::Max,
                    HTCLOSE => Hit::Close,
                    _ => Hit::None,
                };
                if h != app.nc_hover {
                    if trace_on() {
                        trace(&format!("{:?} WM_NCMOUSEMOVE {h:?} (was {:?})", app.started.elapsed(), app.nc_hover));
                    }
                    app.nc_hover = h;
                    app.hover = Hit::None;
                    app.nc_hover_changed();
                    track_nc_leave(hwnd);
                    app.invalidate();
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_NCMOUSELEAVE => {
                // posted when the pointer leaves a caption button: out of the window, into the client area, or onto
                // the next button, and only after the move that already lit the new place. So the hover follows where
                // the pointer is now, never "nothing" (it put out Max when coming from Min)
                let was = app.nc_hover;
                app.nc_hover = caption_under_cursor(app, hwnd);
                if trace_on() {
                    trace(&format!("{:?} WM_NCMOUSELEAVE: was {was:?}, pointer on {:?}", app.started.elapsed(), app.nc_hover));
                }
                if app.nc_hover != Hit::None {
                    track_nc_leave(hwnd);
                }
                app.nc_hover_changed();
                app.invalidate();
                LRESULT(0)
            }
            WM_NCLBUTTONDOWN => match wp.0 as u32 {
                HTMINBUTTON | HTMAXBUTTON | HTCLOSE => {
                    app.nc_down = match wp.0 as u32 {
                        HTMINBUTTON => Hit::Min,
                        HTMAXBUTTON => Hit::Max,
                        HTCLOSE => Hit::Close,
                        _ => Hit::None,
                    };
                    app.invalidate();
                    LRESULT(0)
                }
                _ => {
                    app.close_popups();
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
            },
            WM_NCLBUTTONUP => {
                let d = std::mem::replace(&mut app.nc_down, Hit::None);
                match (wp.0 as u32, d) {
                    (HTMINBUTTON, Hit::Min) => {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                    }
                    (HTMAXBUTTON, Hit::Max) => {
                        let _ = ShowWindow(hwnd, if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                    }
                    (HTCLOSE, Hit::Close) => {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    _ => return DefWindowProcW(hwnd, msg, wp, lp),
                }
                LRESULT(0)
            }
            WM_NCLBUTTONDBLCLK => DefWindowProcW(hwnd, msg, wp, lp),
            // no WS_SYSMENU (it makes DWM draw its own caption buttons under ours): the window menu by hand
            WM_NCRBUTTONUP if wp.0 as u32 == HTCAPTION => {
                let (x, y) = lparam_xy(lp);
                show_window_menu(hwnd, x, y);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp);
                app.mouse_move(x as f32 / s, y as f32 / s, wp.0 as u32 & 1 != 0);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                // the pointer left the client area. Moving from inside the window onto a caption button, Windows
                // posts this AFTER the WM_NCMOUSEMOVE that lit the button: clearing every hover here put out the red
                // Close hover (it only showed when the pointer came from outside the window). Keep the button the
                // pointer is on now.
                app.hover = Hit::None;
                let was = app.nc_hover;
                app.nc_hover = caption_under_cursor(app, hwnd);
                if trace_on() {
                    trace(&format!("{:?} WM_MOUSELEAVE: caption hover was {was:?}, pointer on {:?}", app.started.elapsed(), app.nc_hover));
                }
                if app.nc_hover != Hit::None {
                    track_nc_leave(hwnd);
                }
                app.nc_hover_changed();
                app.invalidate();
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = lparam_xy(lp);
                let (c, sh, _) = mods();
                SetCapture(hwnd);
                app.mouse_down(x as f32 / s, y as f32 / s, c, sh, msg == WM_LBUTTONDBLCLK);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                app.nc_down = Hit::None;
                let (x, y) = lparam_xy(lp);
                app.mouse_up(x as f32 / s, y as f32 / s);
                let _ = ReleaseCapture();
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                app.middle_click(x as f32 / s, y as f32 / s);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                app.right_click(x as f32 / s, y as f32 / s);
                LRESULT(0)
            }
            WM_XBUTTONUP => {
                if (wp.0 >> 16) & 0xFFFF == 1 {
                    app.back();
                } else {
                    app.forward();
                }
                app.invalidate();
                LRESULT(1)
            }
            WM_MOUSEWHEEL => {
                let d = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
                let mut pt = POINT { x: lparam_xy(lp).0, y: lparam_xy(lp).1 };
                let _ = ScreenToClient(hwnd, &mut pt);
                app.wheel(pt.x as f32 / s, pt.y as f32 / s, d);
                LRESULT(0)
            }
            WM_MOUSEHWHEEL => {
                let d = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
                let mut pt = POINT { x: lparam_xy(lp).0, y: lparam_xy(lp).1 };
                let _ = ScreenToClient(hwnd, &mut pt);
                app.hwheel(pt.x as f32 / s, pt.y as f32 / s, d);
                LRESULT(0)
            }
            WM_SYSKEYDOWN if wp.0 == 0x73 => {
                // Alt+F4 (no system menu to do it for us)
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            WM_SYSCHAR if wp.0 == 0x20 => {
                // Alt+Space: the window menu under the top-left corner
                let mut pt = POINT { x: 8, y: (TITLE_H * s) as i32 };
                let _ = ClientToScreen(hwnd, &mut pt);
                show_window_menu(hwnd, pt.x, pt.y);
                LRESULT(0)
            }
            WM_CONTEXTMENU if lp.0 == -1 || (lp.0 & 0xFFFF_FFFF) == 0xFFFF_FFFF => {
                app.keyboard_menu();
                app.invalidate();
                LRESULT(0)
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                // External capture loss (Alt+Tab, UAC, OLE drag, popup): cleanly cancel any in-progress drag or press
                if app.sb.drag.is_some() && GetKeyState(VK_LBUTTON.0 as i32) < 0 {
                    app.side_cancel();
                }
                if app.cm.head.is_some() {
                    app.col_cancel();
                }
                let had_drag = app.marquee.is_some()
                    || app.side_drag.is_some()
                    || app.cm.drag.is_some()
                    || app.qs_drag.is_some()
                    || app.drag_scroll.is_some()
                    || app.hscroll_drag.is_some()
                    || app.text_drag.is_some();
                if had_drag {
                    app.mouse_up(app.mx, app.my);
                }
                app.press = None;
                app.press_ws = false;
                app.press_collapse = false;
                app.slow_click = None;
                app.pressed = Hit::None;
                app.press_f.only(None);
                app.nc_down = Hit::None;
                app.invalidate();
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let (c, sh, alt) = mods();
                if app.key(wp.0 as u16, c, sh, alt || msg == WM_SYSKEYDOWN) {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_CHAR => {
                if let Some(c) = char::from_u32(wp.0 as u32) {
                    app.char_in(c);
                }
                LRESULT(0)
            }
            WM_SYSCHAR => LRESULT(0),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                app.paint();
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                // minimised: nothing is drawn, so the pages can go back to Windows until it is restored
                if wp.0 == SIZE_MINIMIZED as usize {
                    trim_memory();
                } else if app.mica && app.gfx.composed() {
                    // the window's own surface lies under the drawn frame: keep it transparent after every resize
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let dc = GetDC(Some(hwnd));
                    FillRect(dc, &rc, HBRUSH(GetStockObject(BLACK_BRUSH).0));
                    ReleaseDC(Some(hwnd), dc);
                }
                app.invalidate();
                LRESULT(0)
            }
            WM_TIMER => {
                app.on_timer(wp.0);
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let mi = &mut *(lp.0 as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                // small enough for a narrow snap column: the sidebar hides, columns drop, the list can shrink to nothing
                mi.ptMinTrackSize = POINT { x: (360.0 * dpi) as i32, y: (200.0 * dpi) as i32 };
                LRESULT(0)
            }
            WM_EXITSIZEMOVE => {
                // Follow desktop: the part of the wallpaper behind the window changed
                app.retint();
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                LRESULT(0)
            }
            WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
                // the Windows theme, accent or default app associations may have changed
                app.apply_theme();
                app.cleanup_motion_changed();
                app.refresh_desk();
                if msg == WM_SETTINGCHANGE && app.assoc_changed() {
                    app.refresh_type_icons();
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) == 0 {
                    app.nc_down = Hit::None;
                    app.close_popups();
                    // the window lost the keys: a rename in progress is kept, as in Explorer
                    app.inline_blur();
                } else {
                    if app.assoc_stale || app.assoc_changed() {
                        // back from Windows' app picker, Windows Settings, or an installer: refresh file-type icons
                        app.assoc_stale = false;
                        app.refresh_type_icons();
                    }
                    // a drive may have come or gone while another window was in front
                    app.drives_on_activate();
                    // and the Recycle Bin may have been filled or emptied elsewhere
                    app.refresh_bin();
                    // and files may have been opened in other apps (also when the Recent folder could not be watched)
                    app.recent_reload();
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_SETCURSOR => {
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                    let cur = match app.hover {
                        _ if app.side_drag.is_some() => IDC_SIZEWE,
                        _ if app.cm.drag.is_some() => IDC_SIZEWE,
                        Hit::SideEdge => IDC_SIZEWE,
                        _ if app.over_col_edge() => IDC_SIZEWE,
                        _ if app.text_drag.is_some() => IDC_IBEAM,
                        _ if app.over_text_box() => IDC_IBEAM,
                        Hit::Omni => IDC_IBEAM,
                        _ if app.path_edit.is_some() && matches!(app.hover, Hit::OmniSearch) => IDC_IBEAM,
                        // the box a name is renamed in is a text field; the rest of its row keeps the arrow (Explorer)
                        Hit::Row(..) if app.inline.is_some() && app.over_inline() => IDC_IBEAM,
                        // buttons and toggles show the hand (Sajjad, 2026-11-25); rows, menus, tabs and the sidebar keep the arrow, as in Explorer
                        Hit::ViewQuick(_) | Hit::ViewBtn | Hit::QuickBtn | Hit::Qs(_) | Hit::New | Hit::Back | Hit::Fwd | Hit::Up | Hit::TabAdd | Hit::TabScroll(_) | Hit::TabClose(_) | Hit::OmniClear
                        | Hit::Crumb(_) | Hit::Ask | Hit::AiOffer | Hit::Scope(_) | Hit::Filter(_) | Hit::Toast(_) | Hit::Dlg(_) | Hit::Set(_) | Hit::WhatIs(_)
                        | Hit::PlaceChk(_) | Hit::PlaceExp(_) | Hit::Xfer | Hit::XferHead(_) | Hit::Job(..) | Hit::Clash(..) | Hit::SameChoice(_)
                        | Hit::Pv(_) | Hit::Cleanup(_) | Hit::SideBinEmpty => IDC_HAND,
                        Hit::LibDlg(k) if k != 10 && k != 11 => IDC_HAND,
                        Hit::LibEditBtn | Hit::LibAct(_) | Hit::ColDlg(_) => IDC_HAND,
                        _ => IDC_ARROW,
                    };
                    SetCursor(LoadCursorW(None, cur).ok());
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            m if m == WM_BG || m == WM_JOB => {
                app.take_bg();
                if m == WM_JOB {
                    app.jobs_changed();
                }
                LRESULT(0)
            }
            WM_DEVICECHANGE => app.on_device_change(wp.0, lp.0),
            m if m == WM_IPC => {
                let jobs: Vec<(String, std::sync::mpsc::Sender<String>)> = app.ipc_in.lock().unwrap().drain(..).collect();
                for (line, tx) in jobs {
                    let r = crate::input::ipc(app, &line);
                    let _ = tx.send(r);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                if !app.cleanup.moving() {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // one process, one message loop: the picture viewer closes with the main window
                crate::viewer::close();
                app.stop_cleanup_review();
                app.drives_watch_stop();
                // remember where we were (start page "Last session"), the tabs and the window's place
                if let Some(p) = app.pane().loc.path() {
                    app.look.last = p.display().to_string();
                }
                if !app.offscreen && std::env::var("WFILES_TEST").is_err() {
                    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                    if GetWindowPlacement(hwnd, &mut wp).is_ok() {
                        let r = wp.rcNormalPosition;
                        app.look.win = Some([r.left, r.top, r.right, r.bottom, (wp.showCmd == SW_SHOWMAXIMIZED.0 as u32 || IsZoomed(hwnd).as_bool()) as i32]);
                    }
                }
                app.look.tabs = app
                    .tabs
                    .iter()
                    .filter_map(|t| match &t.pane().loc {
                        Loc::Folder(p) if fmcore::phone::is(p) => Some("::thispc".to_string()),
                        Loc::Folder(p) => Some(p.display().to_string()),
                        Loc::ThisPc => Some("::thispc".to_string()),
                        Loc::RecycleBin => Some("::bin".to_string()),
                        Loc::Cleanup => Some("::cleanup".to_string()),
                        Loc::Quick(k) => Some(format!("::quick:{k}")),
                        Loc::Lib(id, None) => Some(format!("::lib:{id}")),
                        Loc::Lib(id, Some(p)) => Some(format!("::lib:{id}|{}", p.display())),
                        _ => None,
                    })
                    .collect();
                app.look.tab_cur = app.cur.min(app.look.tabs.len().saturating_sub(1));
                app.save_look();
                crate::dnd::revoke(hwnd);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// The window menu (Restore, Move, Size, Minimize, Maximize, Close) at a screen point.
fn show_window_menu(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let m = GetSystemMenu(hwnd, false);
        if m.is_invalid() {
            return;
        }
        let maxed = IsZoomed(hwnd).as_bool();
        let st = |on: bool| if on { MF_ENABLED } else { MF_GRAYED };
        let _ = EnableMenuItem(m, SC_RESTORE, MF_BYCOMMAND | st(maxed));
        let _ = EnableMenuItem(m, SC_MOVE, MF_BYCOMMAND | st(!maxed));
        let _ = EnableMenuItem(m, SC_SIZE, MF_BYCOMMAND | st(!maxed));
        let _ = EnableMenuItem(m, SC_MAXIMIZE, MF_BYCOMMAND | st(!maxed));
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, hwnd, None);
        if cmd.0 != 0 {
            let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(cmd.0 as usize), LPARAM(0));
        }
    }
}

pub struct Opts {
    pub offscreen: bool,
    pub software: bool,
    pub theme: Option<bool>,
    pub size: Option<(f32, f32)>,
    pub path: Option<String>,
    pub no_mica: bool,
}

/// Create the window and run the message loop.
pub fn run(o: Opts) -> i32 {
    let started = Instant::now();
    // the GPU device loads its driver for ~50 ms: start it now, in parallel with the window
    let mut dev_early = if std::env::var("WFILES_CPU").is_ok() { None } else { Some(crate::gfx::device_early()) };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let cls = w!("WinToolsFiles");
        let cfg = fmcore::pins::config();
        let ui = &cfg["ui"];
        let uis = UiSettings {
            sizes: ui["folder_sizes"].as_bool().unwrap_or(true),
            ext: ui["extensions"].as_bool().unwrap_or(true),
            hidden: ui["hidden"].as_bool().unwrap_or(false),
            ask_delete: ui["ask_delete"].as_bool().unwrap_or(false),
            // search starts in the current folder unless the user picked This PC
            scope_pc: ui["scope_pc"].as_bool().unwrap_or(false),
            viewer: ui["picture_viewer"].as_bool().unwrap_or(true),
        };
        let look = crate::look::Look::load();
        let dark = o.theme.unwrap_or(match look.theme {
            1 => false,
            2 => true,
            _ => theme::system_dark(),
        });
        let t = theme::make(dark, look.accent, tint_for(&look), look.strength);
        // Backdrop (Windows 11 22H2+): DWM draws Mica / Mica Alt / Acrylic where the window is transparent
        let build = os_build();
        let can_mica = !o.no_mica && build >= 22621 && std::env::var("WFILES_NO_MICA").is_err();
        let mica = can_mica && look.backdrop != 3;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(inst.into()), PCWSTR(1 as _)).unwrap_or_default(),
            lpszClassName: cls,
            hbrBackground: class_brush(mica, &t),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let dpi = GetDpiForSystem() as f32 / 96.0;
        let (dw, dh) = o.size.unwrap_or((1180.0, 760.0));
        let (w, h) = ((dw * dpi) as i32, (dh * dpi) as i32);
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        // No WS_SYSMENU: with it DWM paints its own caption buttons into the extended frame, under our buttons
        // (the doubled maximize box and heavy x the owner saw). The window menu is shown by hand instead.
        let mut style = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 & !WS_SYSMENU.0) | WS_CLIPCHILDREN;
        if std::env::var("WFILES_TEST").is_ok() && std::env::var("WFILES_TEST_SYSMENU").is_ok() {
            // tests only: the old style, to compare what DWM draws
            style |= WS_SYSMENU;
        }
        // --offscreen (tests): far off every monitor, no taskbar button, never activated
        let (ex, x, y) = if o.offscreen { (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, -20000, -20000) } else { (WINDOW_EX_STYLE(0), (sw - w) / 2, (sh - h) / 2) };
        let Ok(hwnd) = CreateWindowExW(ex, cls, w!("Rust File Explorer"), style, x, y, w, h, None, None, Some(inst.into()), None) else { return 1 };
        set_dark_frame(hwnd, t.dark);
        if can_mica {
            let v: i32 = look.dwm_backdrop();
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &v as *const i32 as *const _, 4);
            let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 });
        } else {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 1, cyBottomHeight: 0 });
        }
        trace(&format!("{:.1} ms: hwnd", started.elapsed().as_secs_f64() * 1000.0));
        // one renderer: DirectComposition on the GPU (its device is being made since the start of run); the CPU
        // HwndRenderTarget only when that fails or WFILES_CPU is set
        let dev_rx = if std::env::var("WFILES_CPU").is_ok() { None } else { dev_early.take() };
        let Ok(mut gfx) = Gfx::new(hwnd, o.software, mica, dev_rx) else { return 1 };
        gfx.corner = if look.square { 0.0 } else { 1.0 };
        gfx.set_see_through(look.see_through());
        let queue = jobs::new_queue();
        let app_look_win = look.win;
        let app = Box::new(App {
            hwnd,
            gfx,
            t,
            ui: uis,
            sp: SearchPrefs::load(&cfg),
            place_open: HashSet::new(),
            place_kids: HashMap::new(),
            place_rows: vec![],
            tabs: vec![],
            cur: 0,
            next_id: 0,
            w: dw,
            h: dh,
            hits: vec![],
            hover: Hit::None,
            nc_hover: Hit::None,
            nc_down: Hit::None,
            pressed: Hit::None,
            mx: -1.0,
            my: -1.0,
            drives: vec![],
            dw: Default::default(),
            cleanup: crate::cleanup_page::Page::default(),
            recent: vec![],
            recent_watch: None,
            frequent: vec![],
            counting: false,
            pc_jump: None,
            pc_tab_at: Instant::now().checked_sub(std::time::Duration::from_secs(5)).unwrap_or_else(Instant::now),
            pc_tab_f: Default::default(),
            side: vec![],
            menu_tab: None,
            dir_attr: HashMap::new(),
            tip: None,
            sug: vec![],
            sug_sel: None,
            sug_seq: 0,
            name_w: vec![],
            menu_side: None,
            tab_scroll: 0.0,
            tab_max: 0.0,
            tab_strip: Rect::default(),
            tab_seen: (usize::MAX, 0),
            path_edit: None,
            search_focus: false,
            menu: None,
            menu_w: crate::paint::MENU_W,
            drop: None,
            qs: None,
            sub: None,
            pv: None,
            xfer_open: false,
            palette: None,
            rename: None,
            whatis: None,
            dp: DetailsPane::default(),
            toast: None,
            upd: None,
            upd_note: None,
            size_track: Rect::default(),
            recent_track: Rect::default(),
            gap_track: Rect::default(),
            inline: None,
            inline_rect: Rect::default(),
            inline_tip: None,
            field_geo: vec![],
            text_drag: None,
            menu_field: FieldId::None,
            drag_in: None,
            press: None,
            drag_scroll: None,
            jobs: queue.clone(),
            bg: Arc::new(Mutex::new(vec![])),
            ipc_in: Arc::new(Mutex::new(vec![])),
            thumbs: HashMap::new(),
            bitmaps: HashMap::new(),
            bmp_target: 0,
            thumb_q: Arc::new((Mutex::new(vec![]), Condvar::new())),
            icons: crate::sicons::Icons::default(),
            meta: crate::cols::MetaCache::default(),
            assoc_stale: false,
            assoc_sig: assoc_fingerprint(&[]),
            thumb_asked: HashSet::new(),
            sizes: HashMap::new(),
            sizes_busy: HashSet::new(),
            sizes_seq: HashMap::new(),
            pv_seq: 0,
            wall: None,
            desk: None,
            rail_scroll: 0.0,
            rail_max: 0.0,
            side_sf: crate::motion::Follow::default(),
            side_area: Rect::default(),
            side_reveal: true,
            pop_scroll: [(None, 0.0, 0.0); 3],
            menu_gen: 0,
            recycle: vec![],
            bin_items: None,
            set: SetState { ev_running: None, ev_total: 0, msg: None, msg_ok: false },
            ai_on: false,
            open_with: None,
            started,
            first_paint_ms: None,
            first_list_ms: None,
            shooting: false,
            mica,
            caret_on: true,
            forced_dark: o.theme,
            last_error: None,
            key_field: Field::default(),
            key_focus: false,
            ai_signing: None,
            lib_edit: None,
            lib_remove: None,
            set_cat: 0,
            confirm: None,
            pw_ask: None,
            comp: None,
            comp_out: None,
            pending_rename: None,
            toast_job: None,
            shot_hover: false,
            synthetic: false,
            done_seen: HashSet::new(),
            asked_jobs: HashSet::new(),
            dragging_out: false,
            ta_text: String::new(),
            ta_at: None,
            look,
            hov_f: crate::motion::Fades::new(crate::motion::FAST, crate::motion::NORMAL),
            press_f: crate::motion::Fades::new(60.0, crate::motion::NORMAL),
            drop_f: crate::motion::Fades::new(crate::motion::FAST, crate::motion::NORMAL),
            last_click: None,
            slow_click: None,
            rename_due: None,
            press_collapse: false,
            menu_out: None,
            drop_out: None,
            ai_armed: None,
            marquee: None,
            press_ws: false,
            side_drag: None,
            sb: crate::sidebar::SideState { order: fmcore::sideorder::SideOrder::load(), ..Default::default() },
            cm: Default::default(),
            hscroll_drag: None,
            col_chooser: None,
            qs_drag: None,
            thumb_zoom: Arc::new(std::sync::atomic::AtomicU32::new(100)),
            side_open: false,
            test_mods: None,
            settings_h: 0.0,
            caret_timer: false,
            no_hits: false,
            offscreen: o.offscreen,
            can_mica,
            accent_field: None,
            pick_rect: Rect::default(),
            pick: (221.0, 0.82),
            views: ViewMemory::load(),
            peeks: HashMap::new(),
            peek_q: Arc::new((Mutex::new(vec![]), Condvar::new())),
        });
        let ptr = Box::into_raw(app);
        let app = &mut *ptr;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        // first location: the argument (a folder, or a file to select), else the start page from Personalize
        let start = match app.look.start.as_str() {
            "thispc" => Loc::ThisPc,
            "last" => Some(PathBuf::from(&app.look.last)).filter(|p| p.is_dir()).map(Loc::Folder).unwrap_or(Loc::ThisPc),
            p => Some(PathBuf::from(p)).filter(|p| p.is_dir()).map(Loc::Folder).unwrap_or(Loc::ThisPc),
        };
        let reveal = o.path.as_deref().and_then(|p| p.trim_matches('"').strip_prefix("/select,")).map(fmcore::util::abs).filter(|p| p.exists() && p.parent().is_some());
        let (loc, select) = match o.path.as_deref().map(|p| p.trim_matches('"').trim_start_matches("/select,")) {
            // "/select,<item>": its folder, the item selected (a folder item too)
            Some(_) if let Some(r) = &reveal => (Loc::Folder(r.parent().unwrap().to_path_buf()), Some(r.clone())),
            Some(p) if special_loc(p).is_some() => (special_loc(p).unwrap(), None),
            Some(p) if Path::new(p).is_dir() => (Loc::Folder(fmcore::util::abs(p)), None),
            Some(p) if Path::new(p).is_file() => (Loc::Folder(fmcore::util::abs(p).parent().map(|x| x.to_path_buf()).unwrap_or_default()), Some(fmcore::util::abs(p))),
            _ => (start, None),
        };
        trace(&format!("{:.1} ms: app struct", started.elapsed().as_secs_f64() * 1000.0));
        app.build_side();
        app.new_tab(loc);
        // start page "Last session": the other tabs of the last session come back too
        if o.path.is_none() && app.look.start == "last" && (app.look.tabs.len() > 1 || app.look.tabs.first().is_some_and(|s| s == "::cleanup")) {
            let saved = app.look.tabs.clone();
            let cur = app.look.tab_cur.min(saved.len() - 1);
            let locs: Vec<Loc> = saved
                .iter()
                .map(|s| match s.as_str() {
                    "::thispc" => Some(Loc::ThisPc),
                    "::bin" => Some(Loc::RecycleBin),
                    "::cleanup" => Some(Loc::Cleanup),
                    l if l.starts_with("::quick:") => l["::quick:".len()..].parse::<u8>().ok().filter(|k| *k <= 3).map(Loc::Quick),
                    l if l.starts_with("::lib:") => {
                        let (id, dir) = l["::lib:".len()..].split_once('|').map(|(a, b)| (a, Some(PathBuf::from(b)))).unwrap_or((&l["::lib:".len()..], None));
                        fmcore::libraries::get(id).map(|_| Loc::Lib(id.to_string(), dir.filter(|d| d.is_dir())))
                    }
                    p => Some(PathBuf::from(p)).filter(|p| p.is_dir()).map(Loc::Folder),
                })
                .collect::<Option<Vec<_>>>()
                .unwrap_or_default();
            if locs.len() == saved.len() {
                app.tabs.clear();
                for l in locs {
                    app.new_tab(l);
                }
                app.cur = cur;
            }
        }
        app.counting = true;
        trace(&format!("{:.1} ms: side + tab", started.elapsed().as_secs_f64() * 1000.0));
        app.tabs[0].panes[0].want = select;
        // drives (with a time limit for dead network shares) and recent files, off the UI thread
        app.refresh_drives();
        // and from now on every drive that comes or goes (ISO mounted, USB plugged, disc in, network drive mapped ...):
        // registered right after the first frame (the shell registration costs a few ms)
        app.recent_reload();
        app.refresh_bin();
        // Everything's index after a crash: a drive's USN journal id changed since the last start -> one rebuild (a
        // few ioctls on a worker, a moment after the first frame; the first run only saves the ids)
        {
            let (bg, hw) = (app.bg.clone(), app.hwnd.0 as isize);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1500));
                if let Some(text) = fmcore::evindex::startup() {
                    post_bg(&bg, hw, Msg::Toast { text, undo: false });
                }
            });
        }
        app.upd_schedule();
        // Follow desktop: the cached wallpaper grid at once (one small file), else read it off the UI thread
        if app.look.desktop {
            app.wall = theme::cached_wall();
            if app.wall.is_some() {
                app.retint();
            } else {
                app.refresh_desk();
            }
        }
        // the AI switch reads files: keep it off the first frame
        app.spawn(|| Msg::AiFlags { ai: crate::ai::enabled() });
        // thumbnails worker (newest request first)
        {
            {
                let bg = app.bg.clone();
                let hw = hwnd.0 as isize;
                crate::sicons::start(app.icons.q.clone(), move |key, px, img| post_bg(&bg, hw, Msg::Icon { key, px, img }));
            }
            {
                let bg = app.bg.clone();
                let hw = hwnd.0 as isize;
                crate::cols::start_meta_worker(app.meta.q.clone(), move |key, keys, vals| post_bg(&bg, hw, Msg::Meta { key, keys, vals }));
            }
            let q = app.thumb_q.clone();
            let bg = app.bg.clone();
            let hw = hwnd.0 as isize;
            let base = 128.0 * GetDpiForWindow(hwnd) as f32 / 96.0;
            app.thumb_zoom.store(thumb_zoom_for(app.look.grid), std::sync::atomic::Ordering::Relaxed);
            let zoom = app.thumb_zoom.clone();
            std::thread::spawn(move || {
                let _c = fmcore::util::com();
                loop {
                    let path = {
                        let (m, cv) = &*q;
                        let mut g = m.lock().unwrap();
                        while g.is_empty() {
                            g = cv.wait(g).unwrap();
                        }
                        g.pop().unwrap()
                    };
                    let px = (base * zoom.load(std::sync::atomic::Ordering::Relaxed) as f32 / 100.0).round() as u32;
                    let img = fmcore::thumb::thumbnail(&path, px.max(128), fmcore::thumb::ThumbKind::ThumbnailOnly).ok().map(|mut i| {
                        crate::preview::premultiply(&mut i.bgra);
                        (i.width, i.height, i.bgra)
                    });
                    post_bg(&bg, hw, Msg::Thumb { path, img });
                }
            });
        }
        // folder previews (Grid view): a folder's first pictures, newest request first
        {
            let q = app.peek_q.clone();
            let bg = app.bg.clone();
            let hw = hwnd.0 as isize;
            std::thread::spawn(move || loop {
                let dir = {
                    let (m, cv) = &*q;
                    let mut g = m.lock().unwrap();
                    while g.is_empty() {
                        g = cv.wait(g).unwrap();
                    }
                    g.pop().unwrap()
                };
                let files = peek_files(&dir);
                post_bg(&bg, hw, Msg::Peek { dir, files });
            });
        }
        // copy queue worker
        {
            let hw = hwnd.0 as isize;
            // the administrator prompt for a protected folder (C:\ root) opens over this window, in front
            fmcore::ops::set_owner_window(hw);
            jobs::start(queue, move || {
                let _ = PostMessageW(Some(HWND(hw as *mut _)), WM_JOB, WPARAM(0), LPARAM(0));
            });
        }
        // control pipe for `wfm gui ...`
        {
            let ipc_in = app.ipc_in.clone();
            let hw = hwnd.0 as isize;
            std::thread::spawn(move || {
                fmcore::pipe::serve(|line| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    ipc_in.lock().unwrap().push((line, tx));
                    let _ = PostMessageW(Some(HWND(hw as *mut _)), WM_IPC, WPARAM(0), LPARAM(0));
                    rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| r#"{"ok":false,"error":"window busy"}"#.into())
                })
            });
        }
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
        trace(&format!("{:.1} ms: before show", started.elapsed().as_secs_f64() * 1000.0));
        // the window's last place and size (only when it is still on a monitor), unless a size was asked for
        let mut show = if o.offscreen { SW_SHOWNOACTIVATE } else { SW_SHOW };
        if !o.offscreen && o.size.is_none() && std::env::var("WFILES_TEST").is_err()
            && let Some([l, t, r, b, max]) = app_look_win
            && r - l >= 360
            && b - t >= 200
            && !MonitorFromRect(&RECT { left: l, top: t, right: r, bottom: b }, MONITOR_DEFAULTTONULL).is_invalid()
        {
            let wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, showCmd: SW_HIDE.0 as u32, rcNormalPosition: RECT { left: l, top: t, right: r, bottom: b }, ..Default::default() };
            let _ = SetWindowPlacement(hwnd, &wp);
            if max == 1 {
                show = SW_SHOWMAXIMIZED;
            }
        }
        let _ = ShowWindow(hwnd, show);
        trace(&format!("{:.1} ms: shown", started.elapsed().as_secs_f64() * 1000.0));
        let _ = UpdateWindow(hwnd);
        trace(&format!("{:.1} ms: shown + first paint", started.elapsed().as_secs_f64() * 1000.0));
        crate::dnd::register(hwnd, sink_of);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // test key messages (`wfm gui keys`) already carry their WM_CHAR
            if msg.lParam.0 != TEST_KEY {
                let _ = TranslateMessage(&msg);
            }
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(ptr));
        0
    }
}

/// What Windows fills the window's own (GDI) surface with when it grows. Under a see-through window that surface
/// shows through the panels, so it must be transparent black there, or a stripe of the panel colour stays behind
/// after a resize; an opaque window takes its panel colour (no white flash before the first frame).
fn class_brush(see_through: bool, t: &Theme) -> HBRUSH {
    unsafe {
        if see_through {
            HBRUSH(GetStockObject(BLACK_BRUSH).0)
        } else {
            CreateSolidBrush(COLORREF(((t.layer.2 * 255.0) as u32) << 16 | ((t.layer.1 * 255.0) as u32) << 8 | (t.layer.0 * 255.0) as u32))
        }
    }
}

fn os_build() -> u32 {
    // RtlGetVersion is not lied to by compatibility shims
    #[repr(C)]
    struct Osv {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    unsafe extern "system" {
        fn RtlGetVersion(v: *mut Osv) -> i32;
    }
    let mut v = Osv { size: size_of::<Osv>() as u32, major: 0, minor: 0, build: 0, platform: 0, csd: [0; 128] };
    unsafe {
        RtlGetVersion(&mut v);
    }
    v.build
}

/// Is this folder, or any folder above it, hidden (hidden attribute or a dot name like .vscode)? Answers are cached
/// per folder, so a search reads each folder's attributes once.
pub fn in_hidden_folder(dir: &Path, cache: &mut HashMap<PathBuf, bool>) -> bool {
    let mut chain = vec![];
    let mut found = None;
    for a in dir.ancestors() {
        // the drive root itself carries hidden + system on some disks: it never counts
        if a.parent().is_none() || a.as_os_str().is_empty() {
            break;
        }
        if let Some(h) = cache.get(a) {
            found = Some(*h);
            break;
        }
        chain.push(a.to_path_buf());
        let dot = a.file_name().map(|n| n.to_string_lossy().starts_with('.')).unwrap_or(false);
        // GetFileAttributesW reads the attributes without opening the folder (std::fs::metadata opens a handle)
        let attrs = unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(windows::core::PCWSTR(fmcore::util::wide(a.as_os_str()).as_ptr())) };
        if dot || (attrs != u32::MAX && attrs & 0x2 != 0) {
            found = Some(true);
            break;
        }
    }
    let h = found.unwrap_or(false);
    // a hidden folder hides everything below it; a visible chain is visible all the way up
    for c in chain {
        cache.insert(c, h);
    }
    h
}

/// in_hidden_folder answers, kept for the whole run (a folder's hidden flag rarely changes)
pub static HIDDEN_DIRS: std::sync::LazyLock<Mutex<HashMap<PathBuf, bool>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Fast (~0.05 ms, zero shell DLLs) registry fingerprint of Windows file-type associations.
/// Combines last-write times of `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts`
/// and `HKCU\Software\Classes` plus the `ProgId` of `UserChoice` / `UserChoiceLatest` for cached extensions.
pub fn assoc_fingerprint(exts: &[String]) -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW};
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    let hash_key_mtime = |h: &mut u64, sub: &str| {
        let w = fmcore::util::wide(sub);
        let mut hk = HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, windows::core::PCWSTR(w.as_ptr()), Some(0), KEY_READ, &mut hk) }.is_ok() {
            let mut ft = FILETIME::default();
            if unsafe { RegQueryInfoKeyW(hk, None, None, None, None, None, None, None, None, None, None, Some(&mut ft)) }.is_ok() {
                mix(h, &ft.dwLowDateTime.to_le_bytes());
                mix(h, &ft.dwHighDateTime.to_le_bytes());
            }
            unsafe {
                let _ = RegCloseKey(hk);
            }
        }
    };
    let hash_reg_str = |h: &mut u64, sub: &str, val: &str| {
        let w = fmcore::util::wide(sub);
        let mut hk = HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, windows::core::PCWSTR(w.as_ptr()), Some(0), KEY_READ, &mut hk) }.is_ok() {
            let vw = fmcore::util::wide(val);
            let mut buf = [0u8; 256];
            let mut len = buf.len() as u32;
            let mut ty = REG_VALUE_TYPE(0);
            let name = if val.is_empty() { windows::core::PCWSTR::null() } else { windows::core::PCWSTR(vw.as_ptr()) };
            if unsafe { RegQueryValueExW(hk, name, None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len)) }.is_ok() {
                mix(h, &buf[..(len as usize).min(buf.len())]);
            }
            unsafe {
                let _ = RegCloseKey(hk);
            }
        }
    };
    hash_key_mtime(&mut h, r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts");
    hash_key_mtime(&mut h, r"Software\Classes");
    for ext in exts {
        if ext.is_empty() {
            continue;
        }
        mix(&mut h, ext.as_bytes());
        hash_reg_str(&mut h, &format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.{ext}\UserChoice"), "ProgId");
        hash_reg_str(&mut h, &format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.{ext}\UserChoiceLatest\ProgId"), "ProgId");
        hash_reg_str(&mut h, &format!(r"Software\Classes\.{ext}"), "");
    }
    h
}

impl App {
    /// Check if Windows file-type associations changed since the last check.
    pub fn assoc_changed(&mut self) -> bool {
        let mut exts: Vec<String> = self
            .icons
            .done
            .keys()
            .filter_map(|(k, _)| k.strip_prefix("e|").map(String::from))
            .collect();
        exts.sort();
        exts.dedup();
        let sig = assoc_fingerprint(&exts);
        if sig != self.assoc_sig {
            self.assoc_sig = sig;
            true
        } else {
            false
        }
    }

    /// File-type icons are made again (after a default app changed): the shell's own image list is reset,
    /// cached D2D icon bitmaps are dropped, and every per-type icon in the cache is evicted so rows reload cleanly.
    pub fn refresh_type_icons(&mut self) {
        unsafe {
            use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
            // FileIconInit(TRUE) (shell32 ordinal 660): the system image list reloads changed type icons
            if let Ok(h) = GetModuleHandleW(windows::core::w!("shell32.dll"))
                && let Some(f) = GetProcAddress(h, windows::core::PCSTR(660usize as *const u8))
            {
                let f: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
                f(1);
            }
        }
        self.icons.done.retain(|k, _| !k.0.starts_with("e|"));
        self.icons.asked.retain(|k| !k.0.starts_with("e|"));
        // Drop cached GPU bitmaps for per-extension icons (keys look like "icon|20|e|mkv")
        self.bitmaps.retain(|k, _| !k.to_string_lossy().contains("|e|"));
        self.assoc_sig = assoc_fingerprint(&[]);
        self.invalidate();
    }

    /// Effective library profile for Details columns and contextual toolbar actions (None outside a library file view).
    pub fn lib_profile_of(&self, p: usize) -> Option<fmcore::libraries::LibProfile> {
        let pane = self.tab().panes.get(p)?;
        if pane.searching() || pane.lib_list() {
            return None;
        }
        pane.loc.lib().map(|l| l.profile())
    }

    /// Columns currently active in pane `p` (Recycle Bin and library folder lists keep their dedicated layouts).
    pub fn pane_cols(&self, p: usize) -> Vec<crate::cols::ColId> {
        use crate::cols::ColId;
        let Some(pane) = self.tab().panes.get(p) else { return vec![ColId::Name] };
        if pane.loc == Loc::RecycleBin || (pane.lib_list() && !pane.searching()) {
            let mut out = vec![ColId::Name];
            if self.look.col_date {
                out.push(ColId::DateModified);
            }
            out.push(ColId::Type);
            if self.look.col_size {
                out.push(ColId::Size);
            }
            return out;
        }
        self.look.active_cols(self.lib_profile_of(p))
    }

    /// Contextual library toolbar actions: 0 = Play all / Play, 1 = Shuffle, 2 = Slideshow.
    pub fn lib_media_action(&mut self, kind: u8) {
        let pane = self.pane();
        let Some(lib) = pane.loc.lib() else { return };
        let profile = lib.profile();
        let rows = pane.rows();
        let picked: Vec<PathBuf> = {
            let sel = pane.selected();
            let src: Vec<&Item> = if !sel.is_empty() {
                sel.iter().filter(|i| !i.is_dir).collect()
            } else {
                rows.iter().filter(|i| !i.is_dir).collect()
            };
            src.into_iter().map(|i| i.path.clone()).collect()
        };
        if picked.is_empty() {
            self.toast("No media files in this view", "", false);
            return;
        }
        match kind {
            2 if profile == fmcore::libraries::LibProfile::Pictures => {
                crate::viewer::open_slideshow(self, picked);
            }
            0 | 1 => {
                let mut list = picked;
                if kind == 1 && list.len() > 1 {
                    // Fisher-Yates shuffle seeded from current monotonic + wall time
                    let mut seed = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos() as u64)
                        .unwrap_or(0x9e3779b97f4a7c15);
                    for i in (1..list.len()).rev() {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        let j = (seed as usize) % (i + 1);
                        list.swap(i, j);
                    }
                }
                if list.len() == 1 {
                    if let Err(e) = fmcore::shell::open_file(&list[0]) {
                        self.toast_err(&e);
                    }
                    return;
                }
                let dir = std::env::temp_dir().join("RustFileExplorer");
                let _ = std::fs::create_dir_all(&dir);
                let name = if kind == 1 { "shuffle.m3u8" } else { "play-all.m3u8" };
                let playlist = dir.join(name);
                let mut body = String::from("#EXTM3U\r\n");
                for p in &list {
                    body.push_str(&p.to_string_lossy());
                    body.push_str("\r\n");
                }
                if std::fs::write(&playlist, body.as_bytes()).is_ok() {
                    if fmcore::shell::open_file(&playlist).is_err() {
                        // Fallback if no app is registered for .m3u8: open the first track directly
                        if let Err(e) = fmcore::shell::open_file(&list[0]) {
                            self.toast_err(&e);
                        }
                    }
                } else if let Err(e) = fmcore::shell::open_file(&list[0]) {
                    self.toast_err(&e);
                }
            }
            _ => {}
        }
    }
}

/// One search job: (tab, pane), the work, where its message goes.
type SearchJob = ((u64, usize), Box<dyn FnOnce() -> Msg + Send>, Arc<Mutex<Vec<Msg>>>, isize);
/// The waiting searches (at most one per pane) for the single search thread.
static SEARCH_SLOT: std::sync::LazyLock<(Mutex<Vec<SearchJob>>, Condvar)> = std::sync::LazyLock::new(|| (Mutex::new(vec![]), Condvar::new()));
/// Separate single-worker queue for phone (MTP) walks so they never stall Everything searches in other tabs.
static PHONE_SEARCH_SLOT: std::sync::LazyLock<(Mutex<Vec<SearchJob>>, Condvar)> = std::sync::LazyLock::new(|| (Mutex::new(vec![]), Condvar::new()));
/// Per pane (tab id, pane): the stop flag of its newest search's folder walk.
type StopFlag = std::sync::Arc<std::sync::atomic::AtomicBool>;
static WALK_STOP: std::sync::LazyLock<Mutex<HashMap<(u64, usize), StopFlag>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Words with no Everything syntax (no operators, wildcards, quotes, paths or field: terms): safe to filter locally
/// and to use in a startwith: query.
pub fn plain_words(w: &str) -> bool {
    !w.is_empty() && !w.chars().any(|c| matches!(c, ':' | '|' | '!' | '"' | '*' | '?' | '<' | '>' | '/' | '\\'))
}

/// The thumbnail size step (percent of 128 px) that keeps Grid pictures sharp at tile size `z`.
pub fn thumb_zoom_for(z: f32) -> u32 {
    let w = crate::paint::grid_icon(z) + 24.0;
    if w <= 128.0 { 100 } else if w <= 192.0 { 150 } else { 200 }
}

/// One folder of a library as a row: its name, where it is (under the name), its newest file's time, how many of the
/// library's files it holds (Type column) and their size.
pub fn lib_folder_item(f: fmcore::libraries::Folder) -> Item {
    let path = PathBuf::from(&f.path);
    Item {
        name: folder_title(&path),
        folder: path.parent().map(|x| x.display().to_string()).unwrap_or_default(),
        path,
        is_dir: true,
        size: Some(f.bytes),
        modified: f.newest,
        attrs: 0,
        kind: crate::ficons::Kind::Folder,
        hl: vec![],
        recycled: None,
        empty: false,
        count: f.files,
    }
}

/// One file of a library's File view as a row: its name, and its folder under the name.
pub fn lib_file_item(f: fmcore::libraries::LibFile) -> Item {
    let path = PathBuf::from(&f.folder).join(&f.name);
    Item {
        kind: crate::ficons::kind_of(&f.name, false),
        name: f.name,
        folder: f.folder,
        path,
        is_dir: false,
        size: f.size,
        modified: f.modified,
        attrs: f.attrs,
        hl: vec![],
        recycled: None,
        empty: false,
        count: 0,
    }
}

/// Ask for WM_NCMOUSELEAVE when the pointer leaves the caption button it is on.
pub fn track_nc_leave(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// Where the real pointer is in a window's client area (DIPs), when that window is the one under it.
pub fn cursor_in(hwnd: HWND, scale: f32) -> Option<(f32, f32)> {
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).ok()?;
        let top = WindowFromPoint(pt);
        if top != hwnd && GetAncestor(top, GA_ROOT) != hwnd {
            return None;
        }
        let _ = ScreenToClient(hwnd, &mut pt);
        Some((pt.x as f32 / scale, pt.y as f32 / scale))
    }
}

/// The caption button (Min, Max, Close) under the real pointer, as WM_NCHITTEST sees it (the resize edge wins).
pub fn caption_under_cursor(app: &App, hwnd: HWND) -> Hit {
    let Some((x, y)) = cursor_in(hwnd, app.scale()) else { return Hit::None };
    caption_at(app, x, y, unsafe { IsZoomed(hwnd).as_bool() })
}

pub fn caption_at(app: &App, x: f32, y: f32, maxed: bool) -> Hit {
    let b = 6.0;
    if (!maxed && (x < b || x > app.w - b || y < b || y > app.h - b)) || y >= TITLE_H {
        return Hit::None;
    }
    match app.hit_at(x, y) {
        h @ (Hit::Min | Hit::Max | Hit::Close) => h,
        _ => Hit::None,
    }
}

/// Settings categories: (title, glyph, pipe name).
pub const SET_CATS: [(&str, u32, &str); 5] = [
    ("General", 0xE713, "general"),
    ("Appearance", 0xE790, "appearance"),
    ("Libraries", 0xE8F1, "libraries"),
    ("Search and AI", 0xE721, "search"),
    ("Updates", 0xE895, "updates"),
];
