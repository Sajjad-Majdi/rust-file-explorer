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
    unsafe {
        let en: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems).map_err(|e| win_err("cannot open this folder", &e))?;
        let mut out = vec![];
        loop {
            let mut slot: [Option<IShellItem>; 32] = [const { None }; 32];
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
    unsafe {
        if let Ok(i2) = it.cast::<IShellItem2>()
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

/// The shell item of a virtual path: from the kept ID list, else by walking down from the device.
fn find(p: &Path) -> Res<IShellItem> {
    let key = p.to_string_lossy().to_lowercase();
    if let Some(ids) = cache().lock().unwrap().get(&key).cloned()
        && let Some(it) = item_of(&ids)
    {
        return Ok(it);
    }
    let names = parts(p);
    let gone = || "The phone is not connected, or it is locked".to_string();
    let first = names.first().ok_or_else(gone)?;
    let mut cur = device_items().into_iter().find(|i| name_of(i).eq_ignore_ascii_case(first)).ok_or_else(gone)?;
    let mut at = format!("{PREFIX}{first}");
    for n in &names[1..] {
        let kids = children_of(&cur)?;
        // Android keeps names that differ only in case apart: the exact one first
        let i = kids.iter().position(|k| name_of(k) == *n).or_else(|| kids.iter().position(|k| name_of(k).eq_ignore_ascii_case(n)));
        cur = kids.into_iter().nth(i.ok_or_else(|| format!("Not found on the phone: {n}"))?).unwrap();
        at = format!(r"{at}\{n}");
        keep(&at, &cur);
    }
    Ok(cur)
}

fn keep(path: &str, it: &IShellItem) {
    if let Some(ids) = ids_of(it) {
        let mut c = cache().lock().unwrap();
        if c.len() > 50_000 {
            c.clear();
        }
        c.insert(path.to_lowercase(), ids);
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
            // the kept ID list is of an earlier connection: walk down again
            forget();
            children_of(&find(p)?).map_err(|_| "The phone does not answer. Unlock it and try again".to_string())?
        }
    };
    if kids.is_empty() && parts(p).len() == 1 {
        return Err("The phone shows no files. Unlock it, and choose File transfer in its USB notification".into());
    }
    let base = p.to_string_lossy().trim_end_matches('\\').to_string();
    Ok(kids
        .iter()
        .map(|k| {
            let name = name_of(k);
            keep(&format!(r"{base}\{name}"), k);
            let dir = is_dir(k);
            let i2 = k.cast::<IShellItem2>().ok();
            let modified = i2.as_ref().and_then(|i| unsafe { i.GetFileTime(&K_TIME) }.ok()).map(ft_u64).unwrap_or(0);
            Entry { name, is_dir: dir, size: if dir { None } else { i2.map(|i| num(&i, &K_SIZE)) }, modified }
        })
        .collect())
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

/// Items below `dir` whose name holds every word: (folder, entry), at most `top`, for at most `limit`.
pub fn search(dir: &Path, words: &[String], top: usize, limit: std::time::Duration, stop: &AtomicBool) -> Vec<(PathBuf, Entry)> {
    let _c = com();
    let t0 = std::time::Instant::now();
    let words: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let mut todo = std::collections::VecDeque::from([dir.to_path_buf()]);
    let mut out = vec![];
    while let Some(d) = todo.pop_front() {
        if out.len() >= top || t0.elapsed() > limit || stop.load(Relaxed) {
            break;
        }
        // Android's own data folder (thousands of app folders, closed to other programs) and dot folders are left out
        let storage = parts(&d).len() == 2;
        for e in list(&d).unwrap_or_default() {
            if e.is_dir && !e.name.starts_with('.') && !(storage && e.name == "Android") {
                todo.push_back(d.join(&e.name));
            }
            let n = e.name.to_lowercase();
            if words.iter().all(|w| n.contains(w)) {
                out.push((d.clone(), e));
            }
        }
    }
    out.truncate(top);
    out
}

/// Files and bytes below these phone items (stops when `cancel` is set).
fn measure(p: &Path, dir: bool, cancel: &AtomicBool, files: &mut u64, bytes: &mut u64) {
    if cancel.load(Relaxed) {
        return;
    }
    if !dir {
        *files += 1;
        *bytes += find(p).ok().and_then(|i| i.cast::<IShellItem2>().ok()).map(|i| num(&i, &K_SIZE)).unwrap_or(0);
        return;
    }
    for e in list(p).unwrap_or_default() {
        if e.is_dir {
            measure(&p.join(&e.name), true, cancel, files, bytes);
        } else {
            *files += 1;
            *bytes += e.size.unwrap_or(0);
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
    made: Arc<Mutex<Vec<String>>>,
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
    fn PostCopyItem(&self, _: u32, it: Item, _: Item, _: &PCWSTR, hr: windows::core::HRESULT, _: Item) -> windows::core::Result<()> {
        let name = it.as_ref().map(name_of).unwrap_or_default();
        if hr.is_err() {
            if hr != E_ABORT && !self.cancel.load(Relaxed) {
                self.errors.lock().unwrap().push(format!("{name}: {}", win_err("not copied", &hr.into())));
            }
        } else {
            self.made.lock().unwrap().push(name);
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
    let there: std::collections::HashSet<String> = if to_phone { list(dest)?.into_iter().map(|e| e.name.to_lowercase()).collect() } else { Default::default() };
    let mut given: std::collections::HashSet<String> = Default::default();
    for s in srcs {
        let (mut f, mut b) = (0, 0);
        if is(s) {
            measure(s, is_dir(&find(s)?), &live.cancel, &mut f, &mut b);
        } else {
            let (size, files) = crate::ops::tree_size(s);
            (f, b) = (files, size);
        }
        live.files.fetch_add(f, Relaxed);
        live.bytes.fetch_add(b, Relaxed);
    }
    if live.cancel.load(Relaxed) {
        return Ok(Report { cancelled: true, ..Default::default() });
    }
    let (errors, made) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let mut results = vec![];
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| win_err("cannot start the copy", &e))?;
        op.SetOperationFlags(FOF_NO_UI).map_err(|e| win_err("cannot start the copy", &e))?;
        let sink: IFileOperationProgressSink =
            Sink { cancel: live.cancel.clone(), pause: live.pause.clone(), so_far: live.so_far.clone(), total: live.total.clone(), errors: errors.clone(), made: made.clone() }.into();
        let cookie = op.Advise(&sink).map_err(|e| win_err("cannot start the copy", &e))?;
        for s in srcs {
            let it = if is(s) { find(s)? } else { namespace::item(&abs(s).to_string_lossy())? };
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let new = free_name(&name, |n| given.contains(&n.to_lowercase()) || if to_phone { there.contains(&n.to_lowercase()) } else { dest.join(n).symlink_metadata().is_ok() });
            given.insert(new.to_lowercase());
            let w = wide(&new);
            let arg = if new == name { PCWSTR::null() } else { PCWSTR(w.as_ptr()) };
            op.CopyItem(&it, &d, arg, None::<&IFileOperationProgressSink>).map_err(|e| win_err(&format!("cannot copy {name}"), &e))?;
            results.push(dest.join(new));
        }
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
        if !cancelled && errors.is_empty() && made.lock().unwrap().is_empty() {
            errors.push("nothing was copied (is the phone locked?)".into());
        }
        if to_phone {
            // what is on the phone now decides
            let now: std::collections::HashSet<String> = list(dest).unwrap_or_default().into_iter().map(|e| e.name).collect();
            results.retain(|p| p.file_name().is_some_and(|n| now.contains(&*n.to_string_lossy())));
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
}
