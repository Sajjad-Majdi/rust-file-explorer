//! Phones and cameras (MTP) as folders. An item is addressed by a virtual path, `\\?\phone\<device>\<storage>\...`,
//! made of the names people see; nothing on disk answers to it. Behind it is the item's shell ID list, found by
//! walking down from This PC: the text ("parsing") name of a phone's storage cannot be turned back into an item
//! (`...\SID-{10001,,48582504448}` -> "The parameter is incorrect"), so text names are never trusted here.
//! Every call here talks to the phone (slow): never on a window's thread.
use crate::namespace;
use crate::util::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::{E_ABORT, PROPERTYKEY};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::SystemServices::{SFGAO_FLAGS, SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::core::{GUID, Interface, PCWSTR, implement};

/// The start of every virtual path of a phone item.
pub const PREFIX: &str = r"\\?\phone\";

/// System.FileName, System.Size, System.DateModified, System.FreeSpace, System.Capacity
const K_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x41cf5ae0_f75a_4806_bd87_59c7d9248eb9), pid: 100 };
const K_SIZE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 12 };
const K_TIME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 14 };
const K_FREE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9b174b35_40ff_11d2_a27e_00c04fc30871), pid: 2 };
const K_TOTAL: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9b174b35_40ff_11d2_a27e_00c04fc30871), pid: 3 };

/// A plugged-in phone or camera.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
    /// `\\?\phone\<name>`
    pub path: PathBuf,
    /// free and total bytes over its storages (0 when the phone does not tell, or is locked)
    pub free: u64,
    pub total: u64,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    /// FILETIME, 0 = unknown
    pub modified: u64,
}

/// Is this a virtual path of a phone item?
pub fn is(p: &Path) -> bool {
    p.to_string_lossy().starts_with(PREFIX)
}

/// The names below "This PC": device, storage, folders.
pub fn parts(p: &Path) -> Vec<String> {
    let s = p.to_string_lossy();
    s.strip_prefix(PREFIX).unwrap_or("").split('\\').filter(|x| !x.is_empty()).map(str::to_string).collect()
}

/// The folder above (None for the device itself: above it is This PC).
pub fn parent(p: &Path) -> Option<PathBuf> {
    let v = parts(p);
    (v.len() > 1).then(|| PathBuf::from(format!("{PREFIX}{}", v[..v.len() - 1].join(r"\"))))
}

/// "M2007J20CG\Internal shared storage\DCIM": what people see and type.
pub fn display(p: &Path) -> String {
    parts(p).join(r"\")
}

/// Is any portable device there at all? Asks the device list only (no shell code is loaded, instant).
pub fn plugged() -> bool {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW, CR_SUCCESS};
    let mut n = 0u32;
    let r = unsafe { CM_Get_Device_Interface_List_SizeW(&mut n, &WPD_CLASS, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) };
    r == CR_SUCCESS && n > 1
}

/// GUID_DEVINTERFACE_WPD: the device interface of phones and cameras.
pub const WPD_CLASS: GUID = GUID::from_u128(0x6ac27878_a6fa_4155_ba85_f98f491d4f33);

// ------------------------------------------------------------------ ID lists

/// An absolute ID list, as plain bytes (can be kept and sent between threads).
type Ids = Vec<u8>;

fn cache() -> &'static Mutex<HashMap<String, Ids>> {
    static C: OnceLock<Mutex<HashMap<String, Ids>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Forget the items of phones (one was plugged in or out).
pub fn forget() {
    cache().lock().unwrap().clear();
}

fn cache_key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

fn forget_prefix_in(map: &mut HashMap<String, Ids>, key: &str) {
    let prefix = format!(r"{key}\");
    map.retain(|k, _| k != key && !k.starts_with(&prefix));
}

fn forget_device(p: &Path) {
    let names = parts(p);
    let mut c = cache().lock().unwrap();
    if let Some(first) = names.first() {
        let key = format!("{PREFIX}{first}").to_lowercase();
        forget_prefix_in(&mut c, &key);
    } else {
        c.clear();
    }
}

/// Longest cached ancestor of `names` (returns `(count_of_names_matched, ids)`).
fn longest_cached_prefix(map: &HashMap<String, Ids>, names: &[String]) -> Option<(usize, Ids)> {
    for len in (1..=names.len()).rev() {
        let key = format!("{PREFIX}{}", names[..len].join(r"\")).to_lowercase();
        if let Some(ids) = map.get(&key) {
            return Some((len, ids.clone()));
        }
    }
    None
}

fn ids_of(it: &IShellItem) -> Option<Ids> {
    unsafe {
        let pidl = SHGetIDListFromObject(it).ok()?;
        let n = ILGetSize(Some(pidl)) as usize;
        let v = std::slice::from_raw_parts(pidl as *const u8, n).to_vec();
        ILFree(Some(pidl));
        Some(v)
    }
}

fn item_of(ids: &Ids) -> Option<IShellItem> {
    unsafe { SHCreateItemFromIDList(ids.as_ptr() as *const ITEMIDLIST) }.ok()
}

fn children_of(folder: &IShellItem) -> Res<Vec<IShellItem>> {
    children_of_stop(folder, None)
}

fn children_of_stop(folder: &IShellItem, stop: Option<&AtomicBool>) -> Res<Vec<IShellItem>> {
    unsafe {
        let en: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems).map_err(|e| win_err("cannot open this folder", &e))?;
        let mut out = vec![];
        loop {
            if stop.is_some_and(|s| s.load(Relaxed)) {
                break;
            }
            let mut slot: [Option<IShellItem>; 128] = [const { None }; 128];
            let mut got = 0u32;
            let r = en.Next(&mut slot, Some(&mut got));
            out.extend(slot.into_iter().flatten());
            if r.is_err() || got == 0 {
                break;
            }
        }
        Ok(out)
    }
}

/// The full file name (with its extension, whatever Explorer's "hide extensions" says).
fn name_of(it: &IShellItem) -> String {
    let i2 = it.cast::<IShellItem2>().ok();
    name_of_with(it, i2.as_ref())
}

fn name_of_with(it: &IShellItem, i2: Option<&IShellItem2>) -> String {
    unsafe {
        if let Some(i2) = i2
            && let Ok(s) = i2.GetString(&K_NAME)
        {
            let s = take_pwstr(s);
            if !s.is_empty() {
                return s;
            }
        }
        it.GetDisplayName(SIGDN_NORMALDISPLAY).map(take_pwstr).unwrap_or_default()
    }
}

fn parsing_of(it: &IShellItem) -> String {
    unsafe { it.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }.map(take_pwstr).unwrap_or_default()
}

fn is_dir(it: &IShellItem) -> bool {
    let a = unsafe { it.GetAttributes(SFGAO_FLAGS(SFGAO_FOLDER.0 | SFGAO_STREAM.0)) }.unwrap_or_default();
    // a zip on the phone says "folder" and "stream": a file
    a.0 & SFGAO_FOLDER.0 != 0 && a.0 & SFGAO_STREAM.0 == 0
}

fn num(it: &IShellItem2, k: &PROPERTYKEY) -> u64 {
    unsafe { it.GetUInt64(k) }.unwrap_or(0)
}

fn device_items() -> Vec<IShellItem> {
    namespace::portable_devices().unwrap_or_default().iter().filter_map(|e| namespace::item(&e.parsing).ok()).collect()
}

/// The shell item of a virtual path: from the kept ID list (or its longest cached ancestor), else by walking down
/// from the device. Siblings read while walking are cached together under one lock.
fn find(p: &Path) -> Res<IShellItem> {
    let key = cache_key(p);
    let names = parts(p);
    let gone = || "The phone is not connected, or it is locked".to_string();
    let first = names.first().ok_or_else(gone)?;
    let (mut cur, mut at, start) = {
        let c = cache().lock().unwrap();
        if let Some(ids) = c.get(&key)
            && let Some(it) = item_of(ids)
        {
            return Ok(it);
        }
        match longest_cached_prefix(&c, &names).and_then(|(len, ids)| item_of(&ids).map(|it| (len, it))) {
            Some((len, it)) => (it, format!("{PREFIX}{}", names[..len].join(r"\")), len),
            None => {
                drop(c);
                let dev = device_items().into_iter().find(|i| name_of(i).eq_ignore_ascii_case(first)).ok_or_else(gone)?;
                let root = format!("{PREFIX}{first}");
                keep(&root, &dev);
                (dev, root, 1)
            }
        }
    };
    for n in &names[start..] {
        let kids = children_of(&cur)?;
        let named: Vec<String> = kids.iter().map(name_of).collect();
        let mut batch = Vec::with_capacity(kids.len());
        for (k, kn) in kids.iter().zip(&named) {
            if let Some(ids) = ids_of(k) {
                batch.push((format!(r"{at}\{kn}").to_lowercase(), ids));
            }
        }
        keep_many(batch);
        // Android keeps names that differ only in case apart: the exact one first
        let i = named.iter().position(|kn| kn == n).or_else(|| named.iter().position(|kn| kn.eq_ignore_ascii_case(n)));
        cur = kids.into_iter().nth(i.ok_or_else(|| format!("Not found on the phone: {n}"))?).unwrap();
        at = format!(r"{at}\{n}");
    }
    Ok(cur)
}

fn keep(path: &str, it: &IShellItem) {
    if let Some(ids) = ids_of(it) {
        let mut c = cache().lock().unwrap();
        if c.len() > 50_000 {
            c.clear();
        }
        c.insert(path.trim_end_matches('\\').to_lowercase(), ids);
    }
}

fn keep_many(entries: Vec<(String, Ids)>) {
    if entries.is_empty() {
        return;
    }
    let mut c = cache().lock().unwrap();
    if c.len() + entries.len() > 50_000 {
        c.clear();
    }
    for (k, v) in entries {
        c.insert(k, v);
    }
}

// ------------------------------------------------------------------ reading

/// The phones and cameras plugged in now, with their space.
pub fn devices() -> Vec<Device> {
    let _c = com();
    device_items()
        .iter()
        .map(|it| {
            let name = name_of(it);
            let (mut free, mut total) = (0, 0);
            for s in children_of(it).unwrap_or_default() {
                if let Ok(i2) = s.cast::<IShellItem2>() {
                    free += num(&i2, &K_FREE);
                    total += num(&i2, &K_TOTAL);
                }
            }
            Device { path: PathBuf::from(format!("{PREFIX}{name}")), name, free, total }
        })
        .collect()
}

/// The items of a folder on the phone (or of the phone itself: its storages).
pub fn list(p: &Path) -> Res<Vec<Entry>> {
    let _c = com();
    let kids = match children_of(&find(p)?) {
        Ok(k) => k,
        Err(_) => {
            // the kept ID list may be of an earlier connection: drop only this device's cache and retry
            forget_device(p);
            children_of(&find(p)?).map_err(|_| "The phone does not answer. Unlock it and try again".to_string())?
        }
    };
    if kids.is_empty() && parts(p).len() == 1 {
        return Err("The phone shows no files. Unlock it, and choose File transfer in its USB notification".into());
    }
    let base = p.to_string_lossy().trim_end_matches('\\').to_string();
    let mut batch = Vec::with_capacity(kids.len());
    let entries = kids
        .iter()
        .map(|k| {
            let i2 = k.cast::<IShellItem2>().ok();
            let name = name_of_with(k, i2.as_ref());
            if let Some(ids) = ids_of(k) {
                batch.push((format!(r"{base}\{name}").to_lowercase(), ids));
            }
            let dir = is_dir(k);
            let modified = i2.as_ref().and_then(|i| unsafe { i.GetFileTime(&K_TIME) }.ok()).map(ft_u64).unwrap_or(0);
            Entry { name, is_dir: dir, size: if dir { None } else { i2.map(|i| num(&i, &K_SIZE)) }, modified }
        })
        .collect();
    keep_many(batch);
    Ok(entries)
}

/// Lowercase names of direct children of `folder` only (no PIDL capture, attributes, size or time lookups).
fn list_names(folder: &IShellItem) -> Res<std::collections::HashSet<String>> {
    Ok(children_of(folder)?.iter().map(|k| name_of(k).to_lowercase()).collect())
}

/// The shell item behind a virtual path (its picture, its drag data).
pub fn shell_item(p: &Path) -> Res<IShellItem> {
    find(p)
}

/// The shell's data object of phone items, for dragging them into other apps.
pub fn data_object(paths: &[PathBuf]) -> Res<windows::Win32::System::Com::IDataObject> {
    let ids: Vec<Ids> = paths.iter().map(|p| find(p).and_then(|i| ids_of(&i).ok_or_else(|| "not found on the phone".to_string()))).collect::<Res<_>>()?;
    let ptrs: Vec<*const ITEMIDLIST> = ids.iter().map(|v| v.as_ptr() as *const _).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&ptrs).and_then(|a| a.BindToHandler(None, &BHID_DataObject)) }.map_err(|e| win_err("cannot build the drag data", &e))
}

static DRAGGED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The phone items this process is dragging now (their data object holds no file paths).
pub fn set_dragged(v: Vec<PathBuf>) {
    *DRAGGED.lock().unwrap() = v;
}

pub fn dragged() -> Vec<PathBuf> {
    DRAGGED.lock().unwrap().clone()
}

/// Why a phone search walk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchStop {
    Complete,
    Capped,
    TimedOut,
    Cancelled,
}

fn should_skip_dir(storage: bool, name: &str) -> bool {
    name.starts_with('.') || (storage && name.eq_ignore_ascii_case("Android"))
}

fn matches_words(name: &str, words_lc: &[String]) -> bool {
    if words_lc.is_empty() {
        return false;
    }
    let n = name.to_lowercase();
    words_lc.iter().all(|w| n.contains(w.as_str()))
}

/// Items below `dir` whose name holds every word: (folder, entry), at most `top`, for at most `limit`.
pub fn search(dir: &Path, words: &[String], top: usize, limit: std::time::Duration, stop: &AtomicBool) -> Vec<(PathBuf, Entry)> {
    let mut out = vec![];
    search_stream(dir, words, top, limit, stop, |batch| out.extend_from_slice(batch));
    out.truncate(top);
    out
}

/// Walk `dir` breadth-first and deliver matching `(folder, entry)` batches to `on_batch` as they are found.
/// Only matching entries query size, modified time and PIDL cache; dot folders and a storage's `Android\` folder
/// are skipped. Checks `stop` between every enumeration batch and child item.
pub fn search_stream(
    dir: &Path,
    words: &[String],
    top: usize,
    limit: std::time::Duration,
    stop: &AtomicBool,
    mut on_batch: impl FnMut(&[(PathBuf, Entry)]),
) -> SearchStop {
    let words_lc: Vec<String> = words.iter().map(|w| w.to_lowercase()).filter(|w| !w.is_empty()).collect();
    if words_lc.is_empty() || top == 0 {
        return SearchStop::Complete;
    }
    let _c = com();
    let root = match find(dir) {
        Ok(it) => it,
        Err(_) => {
            forget_device(dir);
            match find(dir) {
                Ok(it) => it,
                Err(_) => return SearchStop::Complete,
            }
        }
    };
    let t0 = std::time::Instant::now();
    let mut last_flush = t0;
    let mut first_batch = true;
    let mut total = 0usize;
    let mut pending: Vec<(PathBuf, Entry)> = vec![];
    let mut todo = std::collections::VecDeque::from([(dir.to_path_buf(), root)]);
    while let Some((d, cur)) = todo.pop_front() {
        if stop.load(Relaxed) {
            return SearchStop::Cancelled;
        }
        if total >= top {
            if !pending.is_empty() {
                on_batch(&pending);
            }
            return SearchStop::Capped;
        }
        if t0.elapsed() > limit {
            if !pending.is_empty() {
                on_batch(&pending);
            }
            return SearchStop::TimedOut;
        }
        let Ok(kids) = children_of_stop(&cur, Some(stop)) else {
            continue;
        };
        if stop.load(Relaxed) {
            return SearchStop::Cancelled;
        }
        // Android's own data folder (thousands of app folders, closed to other programs) and dot folders are left out
        let storage = parts(&d).len() == 2;
        let base = d.to_string_lossy().trim_end_matches('\\').to_string();
        for k in kids {
            if stop.load(Relaxed) {
                return SearchStop::Cancelled;
            }
            if t0.elapsed() > limit {
                if !pending.is_empty() {
                    on_batch(&pending);
                }
                return SearchStop::TimedOut;
            }
            let i2 = k.cast::<IShellItem2>().ok();
            let name = name_of_with(&k, i2.as_ref());
            let dir_flag = is_dir(&k);
            if dir_flag && !should_skip_dir(storage, &name) {
                todo.push_back((d.join(&name), k.clone()));
            }
            if matches_words(&name, &words_lc) {
                keep(&format!(r"{base}\{name}"), &k);
                let modified = i2.as_ref().and_then(|i| unsafe { i.GetFileTime(&K_TIME) }.ok()).map(ft_u64).unwrap_or(0);
                let size = if dir_flag { None } else { i2.map(|i| num(&i, &K_SIZE)) };
                pending.push((d.clone(), Entry { name, is_dir: dir_flag, size, modified }));
                total += 1;
                if total >= top {
                    on_batch(&pending);
                    return SearchStop::Capped;
                }
                if first_batch || pending.len() >= 16 || last_flush.elapsed() >= std::time::Duration::from_millis(120) {
                    on_batch(&pending);
                    pending.clear();
                    last_flush = std::time::Instant::now();
                    first_batch = false;
                }
            }
        }
    }
    if !pending.is_empty() {
        on_batch(&pending);
    }
    SearchStop::Complete
}

/// Files and bytes below a phone shell item (stops when `cancel` is set). Reads only directory flag and size.
fn measure_item(it: &IShellItem, dir: bool, cancel: &AtomicBool, files: &mut u64, bytes: &mut u64) {
    if cancel.load(Relaxed) {
        return;
    }
    if !dir {
        *files += 1;
        *bytes += it.cast::<IShellItem2>().ok().map(|i| num(&i, &K_SIZE)).unwrap_or(0);
        return;
    }
    let Ok(kids) = children_of_stop(it, Some(cancel)) else { return };
    for k in kids {
        if cancel.load(Relaxed) {
            return;
        }
        if is_dir(&k) {
            measure_item(&k, true, cancel, files, bytes);
        } else {
            *files += 1;
            *bytes += k.cast::<IShellItem2>().ok().map(|i| num(&i, &K_SIZE)).unwrap_or(0);
        }
    }
}

// ------------------------------------------------------------------ copying

/// Windows' file operation reports here: how far it is, and it stops when `cancel` is set.
#[implement(IFileOperationProgressSink)]
struct Sink {
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    /// work done and in all, in the operation's own units
    so_far: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    errors: Arc<Mutex<Vec<String>>>,
    made_count: Arc<AtomicU64>,
    to_phone: bool,
    dest_ids: Option<Ids>,
    dest_base: String,
    made_top: Arc<Mutex<std::collections::HashSet<String>>>,
}

impl Sink {
    fn go_on(&self) -> windows::core::Result<()> {
        while self.pause.load(Relaxed) && !self.cancel.load(Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if self.cancel.load(Relaxed) { Err(E_ABORT.into()) } else { Ok(()) }
    }
}

type Item<'a> = windows::core::Ref<'a, IShellItem>;

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: windows::core::HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Item, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, _: Item, _: &PCWSTR, _: windows::core::HRESULT, _: Item) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Item, _: Item, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(&self, _: u32, _: Item, _: Item, _: &PCWSTR, _: windows::core::HRESULT, _: Item) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Item, _: Item, _: &PCWSTR) -> windows::core::Result<()> {
        self.go_on()
    }
    fn PostCopyItem(&self, _: u32, it: Item, dst: Item, new_name: &PCWSTR, hr: windows::core::HRESULT, created: Item) -> windows::core::Result<()> {
        if hr.is_err() {
            if hr != E_ABORT && !self.cancel.load(Relaxed) {
                let name = it.as_ref().map(name_of).unwrap_or_default();
                self.errors.lock().unwrap().push(format!("{name}: {}", win_err("not copied", &hr.into())));
            }
        } else {
            self.made_count.fetch_add(1, Relaxed);
            if self.to_phone
                && let (Some(want), Some(got_dst)) = (self.dest_ids.as_ref(), dst.as_ref().and_then(ids_of))
                && unsafe { ILIsEqual(want.as_ptr() as *const ITEMIDLIST, got_dst.as_ptr() as *const ITEMIDLIST) }.as_bool()
            {
                let name = created
                    .as_ref()
                    .map(name_of)
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!new_name.is_null()).then(|| unsafe { new_name.to_string().ok() }.unwrap_or_default()).filter(|s| !s.is_empty()))
                    .or_else(|| it.as_ref().map(name_of))
                    .unwrap_or_default();
                if !name.is_empty() {
                    if let Some(c) = created.as_ref() {
                        keep(&format!(r"{}\{name}", self.dest_base), c);
                    }
                    self.made_top.lock().unwrap().insert(name.to_lowercase());
                }
            }
        }
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Item) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(&self, _: u32, _: Item, _: windows::core::HRESULT, _: Item) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Item, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(&self, _: u32, _: Item, _: &PCWSTR, _: &PCWSTR, _: u32, _: windows::core::HRESULT, _: Item) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, total: u32, so_far: u32) -> windows::core::Result<()> {
        self.total.store(total as u64, Relaxed);
        self.so_far.store(so_far as u64, Relaxed);
        self.go_on()
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// What a running copy shows (read by another thread).
#[derive(Clone, Default)]
pub struct Live {
    pub files: Arc<AtomicU64>,
    pub bytes: Arc<AtomicU64>,
    /// the operation's own units
    pub so_far: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
    /// true once pre-copy listing/measuring finished and transfer started
    pub started: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
    pub pause: Arc<AtomicBool>,
}

impl Live {
    /// How much is done, 0..1.
    pub fn part(&self) -> f64 {
        let t = self.total.load(Relaxed);
        if t == 0 { 0.0 } else { (self.so_far.load(Relaxed) as f64 / t as f64).min(1.0) }
    }
}

#[derive(Debug, Default)]
pub struct Report {
    /// names that could not be copied, with the reason
    pub errors: Vec<String>,
    /// where the copies are (real paths, or virtual ones on the phone)
    pub results: Vec<PathBuf>,
    pub cancelled: bool,
}

/// "a.jpg" -> "a (2).jpg" until `taken` says no.
pub fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|n| !taken(n)).unwrap()
}

/// Copy between this PC and a phone (or within the phone). `srcs` and `dest` are real or virtual paths. Nothing is
/// ever overwritten: a taken name gets " (2)". No window of Windows is shown.
pub fn copy(srcs: &[PathBuf], dest: &Path, live: &Live) -> Res<Report> {
    let _c = com();
    let to_phone = is(dest);
    let d = if to_phone { find(dest)? } else { namespace::item(&abs(dest).to_string_lossy())? };
    let there: std::collections::HashSet<String> = if to_phone { list_names(&d)? } else { Default::default() };
    let mut given: std::collections::HashSet<String> = Default::default();
    let mut resolved: Vec<(&PathBuf, IShellItem)> = Vec::with_capacity(srcs.len());
    for s in srcs {
        if live.cancel.load(Relaxed) {
            return Ok(Report { cancelled: true, ..Default::default() });
        }
        let it = if is(s) { find(s)? } else { namespace::item(&abs(s).to_string_lossy())? };
        let (mut f, mut b) = (0, 0);
        if is(s) {
            measure_item(&it, is_dir(&it), &live.cancel, &mut f, &mut b);
        } else {
            let (size, files) = crate::ops::tree_size(s);
            (f, b) = (files, size);
        }
        live.files.fetch_add(f, Relaxed);
        live.bytes.fetch_add(b, Relaxed);
        resolved.push((s, it));
    }
    if live.cancel.load(Relaxed) {
        return Ok(Report { cancelled: true, ..Default::default() });
    }
    let errors = Arc::new(Mutex::new(vec![]));
    let made_count = Arc::new(AtomicU64::new(0));
    let made_top = Arc::new(Mutex::new(std::collections::HashSet::new()));
    let dest_ids = to_phone.then(|| ids_of(&d)).flatten();
    let dest_base = dest.to_string_lossy().trim_end_matches('\\').to_string();
    let mut results = vec![];
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| win_err("cannot start the copy", &e))?;
        op.SetOperationFlags(FOF_NO_UI).map_err(|e| win_err("cannot start the copy", &e))?;
        let sink: IFileOperationProgressSink = Sink {
            cancel: live.cancel.clone(),
            pause: live.pause.clone(),
            so_far: live.so_far.clone(),
            total: live.total.clone(),
            errors: errors.clone(),
            made_count: made_count.clone(),
            to_phone,
            dest_ids,
            dest_base,
            made_top: made_top.clone(),
        }
        .into();
        let cookie = op.Advise(&sink).map_err(|e| win_err("cannot start the copy", &e))?;
        for (s, it) in &resolved {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let new = free_name(&name, |n| given.contains(&n.to_lowercase()) || if to_phone { there.contains(&n.to_lowercase()) } else { dest.join(n).symlink_metadata().is_ok() });
            given.insert(new.to_lowercase());
            let w = wide(&new);
            let arg = if new == name { PCWSTR::null() } else { PCWSTR(w.as_ptr()) };
            op.CopyItem(it, &d, arg, None::<&IFileOperationProgressSink>).map_err(|e| win_err(&format!("cannot copy {name}"), &e))?;
            results.push(dest.join(new));
        }
        live.started.store(true, Relaxed);
        let r = op.PerformOperations();
        let _ = op.Unadvise(cookie);
        let cancelled = live.cancel.load(Relaxed);
        let mut errors = std::mem::take(&mut *errors.lock().unwrap());
        if let Err(e) = r
            && !cancelled
            && errors.is_empty()
        {
            errors.push(win_err("the copy stopped", &e));
        }
        let made = made_count.load(Relaxed);
        if !cancelled && errors.is_empty() && made == 0 {
            errors.push("nothing was copied (is the phone locked?)".into());
        }
        if to_phone {
            let mut top = std::mem::take(&mut *made_top.lock().unwrap());
            // if the WPD driver did not match the destination PIDL in PostCopyItem, fall back to a name-only list
            if top.is_empty() && made > 0 {
                top = list_names(&d).unwrap_or_default();
            }
            results.retain(|p| p.file_name().is_some_and(|n| top.contains(&n.to_string_lossy().to_lowercase())));
        } else {
            results.retain(|p| p.exists());
        }
        Ok(Report { errors, results, cancelled })
    }
}

/// Copy one phone file to the temp folder to open it there: `%TEMP%\RustFileExplorer\phone\<hash>\<name>`. A copy of
/// the same size made earlier is used again.
pub fn fetch(p: &Path) -> Res<PathBuf> {
    use std::hash::{Hash, Hasher};
    let _c = com();
    let it = find(p)?.cast::<IShellItem2>().map_err(|e| win_err("cannot read this file", &e))?;
    let (size, time) = (num(&it, &K_SIZE), unsafe { it.GetFileTime(&K_TIME) }.map(ft_u64).unwrap_or(0));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (p, size, time).hash(&mut h);
    let dir = std::env::temp_dir().join("RustFileExplorer").join("phone").join(format!("{:016x}", h.finish()));
    let out = dir.join(p.file_name().ok_or("no name")?);
    if std::fs::metadata(&out).is_ok_and(|m| m.len() == size) {
        return Ok(out);
    }
    let _ = std::fs::remove_file(&out);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    let rep = copy(&[p.to_path_buf()], &dir, &Live::default())?;
    if let Some(e) = rep.errors.into_iter().next() {
        return Err(e);
    }
    if out.exists() { Ok(out) } else { Err("the phone did not send this file".into()) }
}

// ------------------------------------------------------------------ names Windows hands over

/// Is this the text name of something on a phone (`::{20D04FE0-...}\\\?\usb#...`, as Windows passes it to us)?
pub fn is_shell_name(s: &str) -> bool {
    let s = s.trim().trim_matches('"').to_ascii_lowercase();
    s.starts_with("::{20d04fe0-3aea-1069-a2d8-08002b30309d}\\") && s.contains(r"\\?\")
}

/// Does the item called `have` hold, or equal, the one called `want` (text names, any case)?
fn leads_to(have: &str, want: &str) -> bool {
    let (h, w) = (have.to_lowercase(), want.to_lowercase());
    !h.is_empty() && (w == h || w.strip_prefix(&h).is_some_and(|r| r.starts_with('\\')))
}

/// The virtual path and the ID list of a text name from Windows, by walking down and comparing text names (they
/// cannot be parsed back).
pub fn resolve(name: &str) -> Option<(PathBuf, Vec<u8>)> {
    let _c = com();
    let want = name.trim().trim_matches('"').trim_end_matches('\\').to_string();
    let mut cur = device_items().into_iter().find(|i| leads_to(&parsing_of(i), &want))?;
    let mut at = format!("{PREFIX}{}", name_of(&cur));
    while !parsing_of(&cur).eq_ignore_ascii_case(&want) && parsing_of(&cur).to_lowercase() != want.to_lowercase() {
        cur = children_of(&cur).ok()?.into_iter().find(|i| leads_to(&parsing_of(i), &want))?;
        at = format!(r"{at}\{}", name_of(&cur));
        keep(&at, &cur);
    }
    Some((PathBuf::from(at), ids_of(&cur)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_paths() {
        let p = Path::new(r"\\?\phone\M2007J20CG\Internal shared storage\DCIM\a.jpg");
        assert!(is(p) && !is(Path::new(r"C:\phone")) && !is(Path::new(r"\\server\phone\x")));
        assert_eq!(parts(p), ["M2007J20CG", "Internal shared storage", "DCIM", "a.jpg"]);
        assert_eq!(display(p), r"M2007J20CG\Internal shared storage\DCIM\a.jpg");
        assert_eq!(parent(p).unwrap(), Path::new(r"\\?\phone\M2007J20CG\Internal shared storage\DCIM"));
        assert_eq!(parent(Path::new(r"\\?\phone\M2007J20CG")), None);
        assert_eq!(p.file_name().unwrap(), "a.jpg");
    }

    #[test]
    fn shell_names_of_a_phone() {
        let root = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_18d1&pid_4ee1#x#{6ac27878-a6fa-4155-ba85-f98f491d4f33}";
        let sid = format!(r"{}\sid-{{10001,,48582504448}}", root.to_lowercase());
        assert!(is_shell_name(root) && is_shell_name(&format!("\"{sid}\"")));
        assert!(!is_shell_name("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}") && !is_shell_name(r"C:\x") && !is_shell_name(r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\C:\"));
        assert!(leads_to(root, &sid) && leads_to(root, root) && !leads_to(&sid, root));
        assert!(!leads_to(r"a\b", r"a\bc") && !leads_to("", "x"));
    }

    /// cargo test --lib phone_round_trip -- --ignored --nocapture (a phone in File transfer mode): copies a test file
    /// to its Download folder twice and back, then deletes every "rfe ... phone*" test file there.
    #[test]
    #[ignore]
    fn phone_round_trip() {
        let dev = devices().into_iter().next().expect("no phone");
        let st = dev.path.join(&list(&dev.path).unwrap()[0].name);
        let dl = st.join("Download");
        let tmp = std::env::temp_dir().join(format!("rfe-phone-{}", std::process::id()));
        let back = tmp.join("back");
        std::fs::create_dir_all(&back).unwrap();
        let f = tmp.join("rfe تست phone.txt");
        std::fs::write(&f, vec![b'x'; 30_000]).unwrap();
        let ours = || list(&dl).unwrap().into_iter().filter(|e| e.name.starts_with("rfe ") && e.name.contains(" phone") && e.name.ends_with(".txt")).collect::<Vec<_>>();
        let before = ours().len();
        for _ in 0..2 {
            let r = copy(&[f.clone()], &dl, &Live::default()).unwrap();
            assert!(r.errors.is_empty() && r.results.len() == 1, "{r:?}");
        }
        assert_eq!(ours().len(), before + 2);
        let r = copy(&[dl.join(&ours()[0].name)], &back, &Live::default()).unwrap();
        assert!(r.errors.is_empty() && r.results[0].metadata().unwrap().len() > 0);
        let _c = com();
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
            op.SetOperationFlags(FOF_NO_UI).unwrap();
            for e in ours() {
                op.DeleteItem(&find(&dl.join(&e.name)).unwrap(), None::<&IFileOperationProgressSink>).unwrap();
            }
            op.PerformOperations().unwrap();
        }
        assert!(ours().is_empty());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn taken_names_get_a_number() {
        let t = |n: &str| matches!(n, "a.jpg" | "a (2).jpg" | "b" | ".x");
        assert_eq!(free_name("c.jpg", t), "c.jpg");
        assert_eq!(free_name("a.jpg", t), "a (3).jpg");
        assert_eq!(free_name("b", t), "b (2)");
        assert_eq!(free_name(".x", t), ".x (2)");
    }

    #[test]
    fn cache_longest_prefix_and_forget_prefix() {
        let mut map = HashMap::new();
        map.insert(r"\\?\phone\dev".to_string(), vec![1]);
        map.insert(r"\\?\phone\dev\storage\dcim".to_string(), vec![2]);
        map.insert(r"\\?\phone\dev\storage\dcim\camera".to_string(), vec![3]);
        map.insert(r"\\?\phone\dev2\storage".to_string(), vec![4]);
        let names = ["Dev", "Storage", "DCIM", "Camera", "a.jpg"].map(str::to_string);
        assert_eq!(longest_cached_prefix(&map, &names), Some((4, vec![3])));
        let names2 = ["Dev", "Storage", "Download", "x.zip"].map(str::to_string);
        assert_eq!(longest_cached_prefix(&map, &names2), Some((1, vec![1])));
        let names3 = ["Other", "Storage"].map(str::to_string);
        assert_eq!(longest_cached_prefix(&map, &names3), None);
        // forgetting dev does not remove dev2
        forget_prefix_in(&mut map, r"\\?\phone\dev");
        assert_eq!(map.len(), 1);
        assert!(map.contains_key(r"\\?\phone\dev2\storage"));
    }

    #[test]
    fn skip_dir_and_word_matching() {
        assert!(should_skip_dir(true, "Android"));
        assert!(should_skip_dir(true, "android"));
        assert!(!should_skip_dir(false, "Android"));
        assert!(should_skip_dir(false, ".thumbnails"));
        assert!(should_skip_dir(true, ".cache"));
        assert!(!should_skip_dir(true, "DCIM"));
        let ws = ["img", "2026"].map(str::to_string);
        assert!(matches_words("IMG_20260101.jpg", &ws));
        assert!(!matches_words("IMG_20250101.jpg", &ws));
        assert!(!matches_words("anything.txt", &[]));
    }

    #[test]
    fn local_copy_sets_started_and_never_overwrites() {
        let tmp = std::env::temp_dir().join(format!("rfe-phone-local-{}", std::process::id()));
        let dst = tmp.join("dst");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&dst).unwrap();
        let src = tmp.join("sample.bin");
        let data = vec![0x5Au8; 64 * 1024];
        std::fs::write(&src, &data).unwrap();
        let live = Live::default();
        assert!(!live.started.load(Relaxed));
        let r1 = copy(&[src.clone()], &dst, &live).unwrap();
        assert!(live.started.load(Relaxed));
        assert!(r1.errors.is_empty(), "{r1:?}");
        assert_eq!(r1.results, vec![dst.join("sample.bin")]);
        let r2 = copy(&[src.clone()], &dst, &Live::default()).unwrap();
        assert!(r2.errors.is_empty(), "{r2:?}");
        assert_eq!(r2.results, vec![dst.join("sample (2).bin")]);
        assert_eq!(std::fs::read(&r2.results[0]).unwrap().len(), data.len());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// cargo test --lib phone_speed_test -- --ignored --nocapture (phone in File transfer mode):
    /// creates one 200 MB file in %TEMP%, copies it into `rfe-speed-test` on the phone and back,
    /// prints MB/s both ways, then deletes `rfe-speed-test` and the temp files.
    #[test]
    #[ignore]
    fn phone_speed_test() {
        use std::io::Write;
        const SIZE: usize = 200 * 1024 * 1024;
        let dev = devices().into_iter().next().expect("no phone attached");
        let st = dev.path.join(&list(&dev.path).unwrap()[0].name);
        let dir_name = "rfe-speed-test";
        let phone_dir = st.join(dir_name);
        let tmp = std::env::temp_dir().join(format!("rfe-speed-{}", std::process::id()));
        let back = tmp.join("back");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&back).unwrap();
        let src = tmp.join("bench-200mb.bin");
        {
            let mut f = std::fs::File::create(&src).unwrap();
            let chunk = vec![0xA5u8; 4 * 1024 * 1024];
            for _ in 0..(SIZE / chunk.len()) {
                f.write_all(&chunk).unwrap();
            }
            f.sync_all().unwrap();
        }
        let _c = com();
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
            op.SetOperationFlags(FOF_NO_UI).unwrap();
            let w = wide(dir_name);
            op.NewItem(&find(&st).unwrap(), 0x10, PCWSTR(w.as_ptr()), PCWSTR::null(), None::<&IFileOperationProgressSink>).unwrap();
            let _ = op.PerformOperations();
        }
        let t0 = std::time::Instant::now();
        let r_up = copy(&[src.clone()], &phone_dir, &Live::default()).unwrap();
        let dt_up = t0.elapsed().as_secs_f64();
        assert!(r_up.errors.is_empty() && r_up.results.len() == 1, "{r_up:?}");
        println!("PC -> phone: {:.1} MB in {:.2} s ({:.1} MB/s)", SIZE as f64 / 1048576.0, dt_up, SIZE as f64 / 1048576.0 / dt_up);

        let remote = r_up.results[0].clone();
        let t1 = std::time::Instant::now();
        let r_dn = copy(&[remote], &back, &Live::default()).unwrap();
        let dt_dn = t1.elapsed().as_secs_f64();
        assert!(r_dn.errors.is_empty() && r_dn.results.len() == 1, "{r_dn:?}");
        assert_eq!(std::fs::metadata(&r_dn.results[0]).unwrap().len(), SIZE as u64);
        println!("phone -> PC: {:.1} MB in {:.2} s ({:.1} MB/s)", SIZE as f64 / 1048576.0, dt_dn, SIZE as f64 / 1048576.0 / dt_dn);

        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
            op.SetOperationFlags(FOF_NO_UI).unwrap();
            op.DeleteItem(&find(&phone_dir).unwrap(), None::<&IFileOperationProgressSink>).unwrap();
            op.PerformOperations().unwrap();
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
