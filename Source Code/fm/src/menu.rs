//! The shell right-click menu (IContextMenu) for one or more items: Windows' own entries plus app extensions
//! (7-Zip, "Open in Terminal", Git, ...). List the entries, or run one by its verb or its text.
use crate::util::*;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, FillRect, GdiFlush, GetDIBits, GetObjectW, HBITMAP, HDC,
    HGDIOBJ, SelectObject,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODA_DRAWENTIRE, ODS_DEFAULT, ODT_MENU};
use windows::Win32::UI::Shell::IContextMenu3;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, MIIM_BITMAP, MIIM_CHECKMARKS, MIIM_DATA, SM_CXSMICON, WM_DRAWITEM, WM_MEASUREITEM};
use windows::core::Interface;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{CMF_EXTENDEDVERBS, CMF_NORMAL, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, GCS_VERBW, IContextMenu, ILCreateFromPathW, ILFree, IShellFolder, SHBindToParent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemInfoW, HMENU, MENUITEMINFOW, MFS_DISABLED, MFT_SEPARATOR, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
    MIIM_STRING, MIIM_SUBMENU, SW_SHOWNORMAL,
};
use windows::core::{PCSTR, PCWSTR, PSTR};

/// One entry of the right-click menu.
#[derive(Clone, Debug)]
pub struct MenuItem {
    /// Command id (valid only inside one `list`/`invoke` call).
    pub id: u32,
    /// Language-independent verb when the handler gives one ("open", "delete", "properties", ...), else "".
    pub verb: String,
    /// The text people see (without the & accelerator).
    pub text: String,
    /// Submenu path, e.g. "7-Zip" or "Send to" ("" for the top level).
    pub parent: String,
    pub enabled: bool,
    /// The entry's own small icon (from the menu bitmap, the handler's own drawing, or the verb's program), if any.
    pub icon: Option<Icon>,
}

/// A small icon: BGRA, premultiplied alpha, rows top to bottom.
#[derive(Clone)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for Icon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Icon({}x{})", self.width, self.height)
    }
}

const FIRST: u32 = 1;
const LAST: u32 = 0x7FFF;

struct Menu {
    cm: IContextMenu,
    hmenu: HMENU,
    pidls: Vec<*mut ITEMIDLIST>,
    /// registry classes of the items (for the verb's program icon)
    classes: Vec<String>,
    icons: bool,
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.hmenu);
            for p in &self.pidls {
                ILFree(Some(*p));
            }
        }
    }
}

fn build(paths: &[PathBuf], extended: bool) -> Res<Menu> {
    if paths.is_empty() {
        return Err("no items".into());
    }
    struct PidlGuard(Vec<*mut ITEMIDLIST>);
    impl Drop for PidlGuard {
        fn drop(&mut self) {
            for p in &self.0 {
                unsafe { ILFree(Some(*p)) };
            }
        }
    }
    let mut guard = PidlGuard(vec![]);
    let mut parent: Option<IShellFolder> = None;
    let mut kids: Vec<*const ITEMIDLIST> = vec![];
    let first_parent = abs(&paths[0]).parent().map(|p| p.to_path_buf());
    for p in paths {
        let p = abs(p);
        if !std::fs::symlink_metadata(&p).is_ok() {
            return Err(format!("not found: {}", p.display()));
        }
        let same_parent = match (p.parent(), first_parent.as_deref()) {
            (Some(a), Some(b)) => path_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same_parent {
            return Err("all items of one menu must be in the same folder".into());
        }
        let w = wide(p.as_os_str());
        let pidl = unsafe { ILCreateFromPathW(PCWSTR(w.as_ptr())) };
        if pidl.is_null() {
            return Err(format!("cannot open {}", p.display()));
        }
        guard.0.push(pidl);
        let mut last: *mut ITEMIDLIST = std::ptr::null_mut();
        let f: IShellFolder = unsafe { SHBindToParent(pidl, Some(&mut last)) }.map_err(|e| win_err("cannot open the folder", &e))?;
        if parent.is_none() {
            parent = Some(f);
        }
        kids.push(last);
    }
    let cm: IContextMenu = unsafe { parent.unwrap().GetUIObjectOf(HWND::default(), &kids, None) }
        .map_err(|e| win_err("no menu for these items", &e))?;
    let pidls = std::mem::take(&mut guard.0);
    let cleanup = |pidls: &Vec<*mut ITEMIDLIST>| {
        for p in pidls {
            unsafe { ILFree(Some(*p)) };
        }
    };
    let hmenu = match unsafe { CreatePopupMenu() } {
        Ok(h) => h,
        Err(e) => {
            cleanup(&pidls);
            return Err(win_err("CreatePopupMenu", &e));
        }
    };
    let m = Menu { cm, hmenu, pidls, classes: classes_of(&paths[0]), icons: false };
    let flags = CMF_NORMAL | if extended { CMF_EXTENDEDVERBS } else { 0 };
    let hr = unsafe { m.cm.QueryContextMenu(m.hmenu, 0, FIRST, LAST, flags) };
    if hr.is_err() {
        return Err(win_err("the menu could not be built", &windows::core::Error::from(hr)));
    }
    Ok(m)
}

fn walk(m: &Menu, h: HMENU, parent: &str, out: &mut Vec<MenuItem>) {
    let n = unsafe { GetMenuItemCount(Some(h)) };
    for i in 0..n.max(0) as u32 {
        let mut buf = vec![0u16; 512];
        let mut mi = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_STRING | MIIM_ID | MIIM_SUBMENU | MIIM_FTYPE | MIIM_STATE | MIIM_BITMAP | MIIM_CHECKMARKS | MIIM_DATA,
            dwTypeData: windows::core::PWSTR(buf.as_mut_ptr()),
            cch: buf.len() as u32 - 1,
            ..Default::default()
        };
        if unsafe { GetMenuItemInfoW(h, i, true, &mut mi) }.is_err() || mi.fType.0 & MFT_SEPARATOR.0 != 0 {
            continue;
        }
        let text = from_wide(&buf).replace('&', "");
        if !mi.hSubMenu.is_invalid() {
            let p = if parent.is_empty() { text.clone() } else { format!("{parent} > {text}") };
            walk(m, mi.hSubMenu, &p, out);
            continue;
        }
        if mi.wID < FIRST || mi.wID > LAST || text.is_empty() {
            continue;
        }
        let mut vb = vec![0u16; 256];
        let verb = unsafe {
            if m.cm.GetCommandString((mi.wID - FIRST) as usize, GCS_VERBW, None, PSTR(vb.as_mut_ptr() as *mut u8), vb.len() as u32).is_ok() { from_wide(&vb) } else { String::new() }
        };
        let icon = if m.icons { item_icon(m, &mi, &verb) } else { None };
        out.push(MenuItem { id: mi.wID, verb, text, parent: parent.to_string(), enabled: mi.fState.0 & MFS_DISABLED.0 == 0, icon });
    }
}

/// The right-click menu of these items (all in one folder). `extended` = the Shift+right-click menu.
pub fn list(paths: &[PathBuf], extended: bool) -> Res<Vec<MenuItem>> {
    let _c = com();
    let mut m = build(paths, extended)?;
    m.icons = true;
    let mut out = vec![];
    walk(&m, m.hmenu, "", &mut out);
    Ok(out)
}

/// Run one menu entry, chosen by verb (exact) or by its text (exact, then "contains"). No error dialogs; the call
/// waits until the handler is done. Returns the entry that ran.
pub fn invoke(paths: &[PathBuf], key: &str, extended: bool) -> Res<MenuItem> {
    let _c = com();
    let m = build(paths, extended)?;
    let mut items = vec![];
    walk(&m, m.hmenu, "", &mut items);
    let k = key.to_lowercase();
    let it = items
        .iter()
        .find(|i| i.verb.to_lowercase() == k)
        .or_else(|| items.iter().find(|i| i.text.to_lowercase() == k))
        .or_else(|| items.iter().find(|i| i.text.to_lowercase().contains(&k)))
        .cloned()
        .ok_or_else(|| format!("no menu entry '{key}' (see: wfm menu <path>)"))?;
    if !it.enabled {
        return Err(format!("'{}' is disabled here", it.text));
    }
    let dir = paths[0].parent().map(|p| wide(abs(p).as_os_str())).unwrap_or_else(|| wide(""));
    let verb_a: Vec<u8> = it.verb.bytes().chain(std::iter::once(0)).collect();
    let verb_w = wide(&it.verb);
    let by_verb = !it.verb.is_empty() && it.verb.is_ascii();
    let offset = (it.id - FIRST) as usize;
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        // CMIC_MASK_UNICODE | CMIC_MASK_FLAG_NO_UI | CMIC_MASK_NOASYNC
        fMask: 0x4000 | 0x400 | 0x100,
        lpVerb: if by_verb { PCSTR(verb_a.as_ptr()) } else { PCSTR(offset as *const u8) },
        lpVerbW: if by_verb { PCWSTR(verb_w.as_ptr()) } else { PCWSTR(offset as *const u16) },
        lpDirectoryW: PCWSTR(dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { m.cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO) }.map_err(|e| win_err(&format!("'{}' failed", it.text), &e))?;
    Ok(it)
}

// ---------------------------------------------------------------------- icons of the entries

/// The entry's icon: 1) the bitmap the handler put on the menu item, 2) the handler's own drawing (owner-drawn
/// items, IContextMenu3), 3) the "Icon" value or the program of the verb in the registry.
fn item_icon(m: &Menu, mi: &MENUITEMINFOW, verb: &str) -> Option<Icon> {
    bitmap_icon(mi.hbmpItem)
        .or_else(|| bitmap_icon(mi.hbmpUnchecked))
        .or_else(|| if mi.hbmpItem.0 as isize == -1 { owner_drawn_icon(m, mi) } else { None })
        .or_else(|| verb_icon(&m.classes, verb))
}

fn special_bitmap(h: HBITMAP) -> bool {
    (-1..=11).contains(&(h.0 as isize))
}

/// 32-bit pixels of a bitmap (top-down); None for empty or special menu bitmaps.
fn bitmap_icon(h: HBITMAP) -> Option<Icon> {
    if special_bitmap(h) {
        return None;
    }
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(h.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, ht) = (bm.bmWidth.max(0) as u32, bm.bmHeight.unsigned_abs());
        if w == 0 || ht == 0 || w > 256 || ht > 256 {
            return None;
        }
        let mut px = vec![0u8; (w * ht * 4) as usize];
        let mut bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(ht as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
        let dc = CreateCompatibleDC(None);
        let got = GetDIBits(dc, h, 0, ht, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        if got == 0 {
            return None;
        }
        let has_alpha = bm.bmBitsPixel == 32 && px.chunks_exact(4).any(|p| p[3] != 0);
        if !has_alpha {
            for p in px.chunks_exact_mut(4) {
                p[3] = 255;
            }
        } else if px.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) {
            for p in px.chunks_exact_mut(4) {
                let a = p[3] as u32;
                for c in &mut p[..3] {
                    *c = ((*c as u32 * a + 127) / 255) as u8;
                }
            }
        }
        Some(Icon { width: w, height: ht, bgra: px })
    }
}

/// Draw something twice, on black and on white, and recover colour + alpha from the two results.
fn render_alpha(w: u32, h: u32, draw: impl Fn(HDC)) -> Option<Icon> {
    unsafe {
        let mut shots = vec![];
        for bg in [0u32, 0x00FF_FFFF] {
            let dc = CreateCompatibleDC(None);
            let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(h as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            let br = CreateSolidBrush(COLORREF(bg));
            FillRect(dc, &RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }, br);
            let _ = DeleteObject(HGDIOBJ(br.0));
            draw(dc);
            let _ = GdiFlush();
            shots.push(std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec());
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(dc);
        }
        let (b, wt) = (&shots[0], &shots[1]);
        let mut px = vec![0u8; (w * h * 4) as usize];
        let mut any = false;
        for i in 0..(w * h) as usize {
            let k = i * 4;
            let d = ((wt[k] as i32 - b[k] as i32) + (wt[k + 1] as i32 - b[k + 1] as i32) + (wt[k + 2] as i32 - b[k + 2] as i32)) / 3;
            let a = (255 - d).clamp(0, 255) as u8;
            px[k] = b[k].min(a);
            px[k + 1] = b[k + 1].min(a);
            px[k + 2] = b[k + 2].min(a);
            px[k + 3] = a;
            any |= a > 8;
        }
        any.then_some(Icon { width: w, height: h, bgra: px })
    }
}

/// Owner-drawn menu bitmaps (HBMMENU_CALLBACK): ask the handler to measure and draw the item's bitmap.
fn owner_drawn_icon(m: &Menu, mi: &MENUITEMINFOW) -> Option<Icon> {
    let cm3: IContextMenu3 = m.cm.cast().ok()?;
    unsafe {
        let mut mis = MEASUREITEMSTRUCT { CtlType: ODT_MENU, CtlID: 0, itemID: mi.wID, itemWidth: 0, itemHeight: 0, itemData: mi.dwItemData };
        let _ = cm3.HandleMenuMsg2(WM_MEASUREITEM, WPARAM(0), LPARAM(&mut mis as *mut _ as isize), None);
        let size = GetSystemMetrics(SM_CXSMICON).max(16) as u32;
        let (w, h) = (mis.itemWidth.clamp(size, 64), mis.itemHeight.clamp(size, 64));
        let hmenu = m.hmenu;
        render_alpha(w, h, |dc| {
            let mut dis = DRAWITEMSTRUCT { CtlType: ODT_MENU, CtlID: 0, itemID: mi.wID, itemAction: ODA_DRAWENTIRE, itemState: ODS_DEFAULT, hwndItem: HWND(hmenu.0), hDC: dc, rcItem: RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }, itemData: mi.dwItemData };
            let _ = cm3.HandleMenuMsg2(WM_DRAWITEM, WPARAM(0), LPARAM(&mut dis as *mut _ as isize), None);
        })
        .map(|i| crop(i, size))
    }
}

/// Keep the opaque part of an owner-drawn bitmap when it is bigger than an icon.
fn crop(i: Icon, size: u32) -> Icon {
    if i.width <= size && i.height <= size {
        return i;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (i.width, i.height, 0, 0);
    for y in 0..i.height {
        for x in 0..i.width {
            if i.bgra[((y * i.width + x) * 4 + 3) as usize] > 8 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return i;
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let s = (((y0 + y) * i.width + x0) * 4) as usize;
        px[(y * w * 4) as usize..((y + 1) * w * 4) as usize].copy_from_slice(&i.bgra[s..s + (w * 4) as usize]);
    }
    Icon { width: w, height: h, bgra: px }
}

/// Registry classes whose "shell" keys can hold the verbs of this item.
fn classes_of(p: &Path) -> Vec<String> {
    let p = abs(p);
    let s = p.to_string_lossy().to_string();
    if s.len() <= 3 {
        return vec!["Drive".into(), "Directory".into(), "Folder".into(), "AllFilesystemObjects".into()];
    }
    if p.is_dir() {
        return vec!["Directory".into(), "Folder".into(), "AllFilesystemObjects".into(), r"Directory\Background".into()];
    }
    let ext = format!(".{}", ext_of(&s));
    let mut v = vec![];
    if let Some(prog) = reg_string(&ext, "") {
        v.push(prog);
    }
    v.push(format!(r"SystemFileAssociations\{ext}"));
    v.push(ext);
    v.push("*".into());
    v.push("AllFilesystemObjects".into());
    v
}

fn reg_string(key: &str, value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let k = wide(key);
    let v = wide(value);
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let name = if value.is_empty() { PCWSTR::null() } else { PCWSTR(v.as_ptr()) };
    let r = unsafe { RegGetValueW(HKEY_CLASSES_ROOT, PCWSTR(k.as_ptr()), name, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) };
    if r.0 != 0 {
        return None;
    }
    let s = from_wide(&buf);
    (!s.trim().is_empty()).then_some(s)
}

/// The supported ways Explorer initializes a new document from its ShellNew registration.
pub enum ShellNew {
    Empty,
    Template(PathBuf),
    Data(Vec<u8>),
}

impl ShellNew {
    pub fn create(&self, path: &Path) -> Res<PathBuf> {
        use crate::ops::{new_file, new_file_with_data, unique_file_name};
        let numbered;
        let path = if path.exists() {
            numbered = unique_file_name(path);
            &numbered
        } else {
            path
        };
        match self {
            Self::Empty => new_file(path),
            Self::Data(bytes) => new_file_with_data(path, bytes),
            Self::Template(template) => {
                let bytes = std::fs::read(template).map_err(|e| format!("cannot read {}: {e}", template.display()))?;
                new_file_with_data(path, &bytes)
            }
        }
    }
}

pub fn shell_new(extension: &str) -> Option<ShellNew> {
    if extension == ".zip" {
        // End of central directory with zero entries and no comment.
        let mut bytes = vec![0; 22];
        bytes[..4].copy_from_slice(b"PK\x05\x06");
        return Some(ShellNew::Data(bytes));
    }
    let direct = format!(r"{extension}\ShellNew");
    if let Some(entry) = shell_new_entry(&direct) {
        return Some(entry);
    }
    let registered = reg_string(extension, "").and_then(|prog| {
        shell_new_entry(&format!(r"{extension}\{prog}\ShellNew")).or_else(|| shell_new_entry(&format!(r"{prog}\ShellNew")))
    });
    // a text file needs no template: an empty file, even where Windows registers none
    registered.or_else(|| (extension == ".txt").then_some(ShellNew::Empty))
}

fn shell_new_entry(key: &str) -> Option<ShellNew> {
    use windows::Win32::System::Registry::{RRF_RT_ANY, RRF_RT_REG_BINARY};
    if registry_bytes(key, "NullFile", RRF_RT_ANY).is_some() {
        return Some(ShellNew::Empty);
    }
    if let Some(file) = reg_string(key, "FileName") {
        let path = PathBuf::from(expand(file.trim().trim_matches('"')));
        let path = if path.is_absolute() {
            path
        } else {
            [("APPDATA", r"Microsoft\Windows\Templates"), ("ProgramData", r"Microsoft\Windows\Templates"), ("WINDIR", "ShellNew")]
                .into_iter().filter_map(|(var, sub)| std::env::var_os(var).map(|dir| PathBuf::from(dir).join(sub).join(&path)))
                .find(|p| p.is_file()).unwrap_or(path)
        };
        return path.is_file().then_some(ShellNew::Template(path));
    }
    registry_bytes(key, "Data", RRF_RT_REG_BINARY).map(ShellNew::Data)
}

fn registry_bytes(key: &str, value: &str, flags: windows::Win32::System::Registry::REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let read = |data, size| unsafe {
        RegGetValueW(HKEY_CLASSES_ROOT, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()), flags, None, data, Some(size))
    };
    let mut size = 0;
    if read(None, &mut size).0 != 0 {
        return None;
    }
    let mut bytes = vec![0u8; size as usize];
    if size != 0 && read(Some(bytes.as_mut_ptr().cast()), &mut size).0 != 0 {
        return None;
    }
    bytes.truncate(size as usize);
    Some(bytes)
}

/// %VAR% -> its value.
fn expand(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out += &rest[..i];
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) => {
                let name = &after[..j];
                out += &std::env::var(name).unwrap_or_else(|_| format!("%{name}%"));
                rest = &after[j + 1..];
            }
            None => {
                out += &rest[i..];
                rest = "";
            }
        }
    }
    out + rest
}

/// "path,index" (an Icon value) or the program of a command line -> (file, index).
fn icon_source(s: &str, command: bool) -> Option<(String, i32)> {
    let s = expand(s.trim());
    if command {
        let exe = if let Some(r) = s.strip_prefix('"') {
            r.split('"').next()?.to_string()
        } else {
            match s.to_ascii_lowercase().find(".exe") {
                Some(i) => s[..i + 4].to_string(),
                None => s.split_whitespace().next()?.to_string(),
            }
        };
        return Some((exe, 0));
    }
    let (file, idx) = match s.rsplit_once(',') {
        Some((f, i)) if i.trim().parse::<i32>().is_ok() => (f.to_string(), i.trim().parse().unwrap_or(0)),
        _ => (s.clone(), 0),
    };
    Some((file.trim().trim_matches('"').to_string(), idx))
}

/// The verb's own icon from the registry: shell\<verb> "Icon", else the icon of its program.
fn verb_icon(classes: &[String], verb: &str) -> Option<Icon> {
    if verb.is_empty() || !verb.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
        return None;
    }
    for c in classes {
        let key = format!(r"{c}\shell\{verb}");
        let src = reg_string(&key, "Icon").and_then(|s| icon_source(&s, false)).or_else(|| reg_string(&format!(r"{key}\command"), "").and_then(|s| icon_source(&s, true)));
        if let Some((file, idx)) = src
            && let Some(i) = file_icon(&file, idx)
        {
            return Some(i);
        }
    }
    None
}

/// The icon of an "Open with" handler: its icon location ("file,index", or an indirect string of a packaged app,
/// whose logo is a PNG), else the program itself. Cached for the life of the process.
pub fn handler_icon(h: &crate::shell::Handler) -> Option<Icon> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Icon>>>> = OnceLock::new();
    let key = format!("{}|{}", h.icon, h.name);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(i) = cache.lock().unwrap().get(&key) {
        return i.clone();
    }
    let _c = com();
    let icon = icon_at(&h.icon).or_else(|| program_icon(&h.name));
    cache.lock().unwrap().insert(key, icon.clone());
    icon
}

/// An icon from an icon location: "file,index" (exe, dll, ico) or "@{...}" (packaged app resource, a PNG logo).
pub fn icon_at(loc: &str) -> Option<Icon> {
    let loc = loc.trim();
    if loc.is_empty() {
        return None;
    }
    if loc.starts_with('@') {
        let mut buf = vec![0u16; 2048];
        let w = wide(loc);
        unsafe { windows::Win32::UI::Shell::SHLoadIndirectString(PCWSTR(w.as_ptr()), &mut buf, None) }.ok()?;
        let file = from_wide(&buf);
        let low = file.to_lowercase();
        if low.ends_with(".png") || low.ends_with(".jpg") || low.ends_with(".jpeg") {
            return image_icon(&file);
        }
        return icon_source(&file, false).and_then(|(f, i)| file_icon(&f, i));
    }
    icon_source(loc, false).and_then(|(f, i)| file_icon(&f, i))
}

/// A picture file (an app logo) scaled to an icon (32 px, premultiplied) with WIC.
fn image_icon(file: &str) -> Option<Icon> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    let w = wide(file);
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let dec = f.CreateDecoderFromFilename(PCWSTR(w.as_ptr()), None, windows::Win32::Foundation::GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut sw, mut sh) = (0u32, 0u32);
        frame.GetSize(&mut sw, &mut sh).ok()?;
        if sw == 0 || sh == 0 {
            return None;
        }
        let size = 32u32;
        let (tw, th) = if sw >= sh { (size, (size * sh / sw).max(1)) } else { ((size * sw / sh).max(1), size) };
        let sc = f.CreateBitmapScaler().ok()?;
        sc.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
        let cv = f.CreateFormatConverter().ok()?;
        cv.Initialize(&sc, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut px = vec![0u8; (tw * th * 4) as usize];
        cv.CopyPixels(std::ptr::null(), tw * 4, &mut px).ok()?;
        // centre a non-square logo in a square
        if tw == th {
            return Some(Icon { width: tw, height: th, bgra: px });
        }
        let mut sq = vec![0u8; (size * size * 4) as usize];
        let (ox, oy) = ((size - tw) / 2, (size - th) / 2);
        for y in 0..th {
            let d = (((oy + y) * size + ox) * 4) as usize;
            sq[d..d + (tw * 4) as usize].copy_from_slice(&px[(y * tw * 4) as usize..((y + 1) * tw * 4) as usize]);
        }
        Some(Icon { width: size, height: size, bgra: sq })
    }
}

/// Exact integer area-box resampling for premultiplied BGRA bitmaps: avoids GDI DrawIconEx's nearest-neighbor
/// pixel-dropping when shrinking a 32x32 shell icon to 20x20 or 24x24 in Details view, with bit-exact symmetry.
pub(crate) fn resample_box(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return vec![];
    }
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let (sw64, sh64, dw64, dh64) = (sw as u64, sh as u64, dw as u64, dh as u64);
    let denom = sw64 * sh64;
    let half = denom / 2;
    let mut dst = vec![0u8; (dw * dh * 4) as usize];
    for dy in 0..dh64 {
        let y0 = dy * sh64;
        let y1 = (dy + 1) * sh64;
        let sy_start = y0 / dh64;
        let sy_end = y1.div_ceil(dh64).min(sh64);
        for dx in 0..dw64 {
            let x0 = dx * sw64;
            let x1 = (dx + 1) * sw64;
            let sx_start = x0 / dw64;
            let sx_end = x1.div_ceil(dw64).min(sw64);
            let mut acc = [0u64; 4];
            for sy in sy_start..sy_end {
                let wy = y1.min((sy + 1) * dh64).saturating_sub(y0.max(sy * dh64));
                if wy == 0 {
                    continue;
                }
                let row = (sy * sw64) as usize;
                for sx in sx_start..sx_end {
                    let wx = x1.min((sx + 1) * dw64).saturating_sub(x0.max(sx * dw64));
                    let w = wx * wy;
                    if w == 0 {
                        continue;
                    }
                    let i = (row + sx as usize) * 4;
                    acc[0] += src[i] as u64 * w;
                    acc[1] += src[i + 1] as u64 * w;
                    acc[2] += src[i + 2] as u64 * w;
                    acc[3] += src[i + 3] as u64 * w;
                }
            }
            let o = ((dy * dw64 + dx) * 4) as usize;
            let a = ((acc[3] + half) / denom).min(255) as u8;
            dst[o] = (((acc[0] + half) / denom).min(255) as u8).min(a);
            dst[o + 1] = (((acc[1] + half) / denom).min(255) as u8).min(a);
            dst[o + 2] = (((acc[2] + half) / denom).min(255) as u8).min(a);
            dst[o + 3] = a;
        }
    }
    dst
}

/// Native pixel dimensions of an HICON (from its color or mask bitmap), falling back to `fallback`.
fn hicon_size(hicon: windows::Win32::UI::WindowsAndMessaging::HICON, fallback: u32) -> (u32, u32) {
    use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW, HGDIOBJ};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};
    unsafe {
        let mut ii = ICONINFO::default();
        if GetIconInfo(hicon, &mut ii).is_err() {
            return (fallback, fallback);
        }
        let mut sz = (fallback, fallback);
        let bmp = if !ii.hbmColor.is_invalid() { ii.hbmColor } else { ii.hbmMask };
        if !bmp.is_invalid() {
            let mut bm = BITMAP::default();
            if GetObjectW(HGDIOBJ(bmp.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) > 0 {
                let w = bm.bmWidth.max(0) as u32;
                let h = if ii.hbmColor.is_invalid() { (bm.bmHeight.unsigned_abs() / 2).max(1) } else { bm.bmHeight.unsigned_abs() };
                if w > 0 && h > 0 {
                    sz = (w, h);
                }
            }
        }
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
        sz
    }
}

/// Render an HICON at its native size and area-box resample to `px x px` when needed.
fn render_hicon(hicon: windows::Win32::UI::WindowsAndMessaging::HICON, native_fallback: u32, px: u32) -> Option<Icon> {
    use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx};
    let (nw, nh) = hicon_size(hicon, native_fallback);
    let mut icon = render_alpha(nw, nh, |dc| unsafe {
        let _ = DrawIconEx(dc, 0, 0, hicon, nw as i32, nh as i32, 0, None, DI_NORMAL);
    })?;
    if icon.width != px || icon.height != px {
        icon.bgra = resample_box(&icon.bgra, icon.width, icon.height, px, px);
        icon.width = px;
        icon.height = px;
    }
    Some(icon)
}

/// An icon file + index at `px` pixels (exe, dll, ico; negative index = resource id), premultiplied.
pub fn extract_icon(file: &str, idx: i32, px: u32) -> Option<Icon> {
    use windows::Win32::UI::Shell::SHDefExtractIconW;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
    let file = expand(file.trim().trim_matches('"'));
    if file.is_empty() {
        return None;
    }
    let w = wide(&file);
    let mut big = HICON::default();
    let hr = unsafe { SHDefExtractIconW(PCWSTR(w.as_ptr()), idx, 0, Some(&mut big), None, px & 0xFFFF) };
    if hr.is_err() || big.is_invalid() {
        return None;
    }
    let r = render_hicon(big, px, px);
    unsafe {
        let _ = DestroyIcon(big);
    }
    r
}

/// The shell's icon of a file (IShellItemImageFactory, icon only), premultiplied.
pub fn shell_icon(path: &Path, px: u32) -> Option<Icon> {
    let mut i = crate::thumb::thumbnail(path, px, crate::thumb::ThumbKind::IconOnly).ok()?;
    for p in i.bgra.chunks_exact_mut(4) {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    Some(Icon { width: i.width, height: i.height, bgra: i.bgra })
}

/// What SHGetFileInfo gives for a file (small icon at 16 px or less, else large), for comparisons.
pub fn shgetfileinfo_icon(path: &Path, px: u32) -> Option<Icon> {
    shfile_icon(path, px, None)
}

/// Shell icon for a type before the file or folder is created.
pub fn shgetfileinfo_type_icon(path: &Path, px: u32, folder: bool) -> Option<Icon> {
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
    shfile_icon(path, px, Some(if folder { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL }))
}

fn shfile_icon(path: &Path, px: u32, attrs: Option<windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES>) -> Option<Icon> {
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_ICONLOCATION, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetSystemMetrics, SM_CXICON, SM_CXSMICON};
    let _c = com();
    let w = wide(path.as_os_str());
    let sm = unsafe { GetSystemMetrics(SM_CXSMICON).max(16) as u32 };
    let lg = unsafe { GetSystemMetrics(SM_CXICON).max(32) as u32 };
    let ext = ext_of(&path.to_string_lossy());
    // When asking for an intermediate size (e.g. 20 px or 24 px at 96 DPI), pull the exact native
    // icon frame via SHGFI_ICONLOCATION + SHDefExtractIconW first (skipping shortcuts, whose arrow
    // overlay comes from SHGFI_ICON).
    if px != sm && px != lg && !matches!(ext.as_str(), "lnk" | "url") {
        let mut loc = SHFILEINFOW::default();
        let mut lflags = SHGFI_ICONLOCATION;
        if attrs.is_some() {
            lflags |= SHGFI_USEFILEATTRIBUTES;
        }
        let lr = unsafe { SHGetFileInfoW(PCWSTR(w.as_ptr()), attrs.unwrap_or_default(), Some(&mut loc), size_of::<SHFILEINFOW>() as u32, lflags) };
        if lr != 0 {
            let file = from_wide(&loc.szDisplayName);
            if !file.is_empty()
                && let Some(icon) = extract_icon(&file, loc.iIcon, px)
            {
                return Some(icon);
            }
        }
    }
    let mut sfi = SHFILEINFOW::default();
    let use_small = px <= sm;
    let mut flags = SHGFI_ICON | if use_small { SHGFI_SMALLICON } else { SHGFI_LARGEICON };
    if attrs.is_some() {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let r = unsafe { SHGetFileInfoW(PCWSTR(w.as_ptr()), attrs.unwrap_or_default(), Some(&mut sfi), size_of::<SHFILEINFOW>() as u32, flags) };
    if r == 0 || sfi.hIcon.is_invalid() {
        return None;
    }
    let out = render_hicon(sfi.hIcon, if use_small { sm } else { lg }, px);
    unsafe {
        let _ = DestroyIcon(sfi.hIcon);
    }
    out
}

/// The icon a file shows in the list, at `px` pixels. For a shortcut: the icon it names (expanded), else its
/// target's icon, else the shell's icon of the .lnk itself (Steam, Epic, packaged apps). The bool is true when the
/// shell already drew the shortcut arrow on it (never, today: the image factory leaves the arrow out).
pub fn file_icon_for(path: &Path, px: u32) -> Option<(Icon, bool)> {
    let _c = com();
    let ext = ext_of(&path.to_string_lossy());
    if ext == "lnk" || ext == "url" {
        let li = if ext == "lnk" { crate::info::read_shortcut(path) } else { crate::info::read_url_file(path) };
        if let Some(li) = li {
            if !li.icon_file.trim().is_empty()
                && let Some(i) = extract_icon(&li.icon_file, li.icon_index, px)
            {
                return Some((i, false));
            }
            let target = Path::new(&li.target);
            if ext == "lnk" && !li.target.is_empty() && target.exists()
                && let Some(i) = shell_icon(target, px)
            {
                return Some((i, false));
            }
        }
        // the shell's icon of the .lnk itself (Steam, Epic, packaged apps); IShellItemImageFactory draws no arrow
        return shell_icon(path, px).map(|i| (i, false));
    }
    shell_icon(path, px).map(|i| (i, false))
}

/// The icon an item shows in the list at `px` pixels, as Explorer draws it: shortcuts with the shortcut arrow on top.
pub fn list_icon(path: &Path, px: u32) -> Option<Icon> {
    let ext = ext_of(&path.to_string_lossy());
    if ext == "lnk" || ext == "url" {
        let (mut i, arrow) = file_icon_for(path, px)?;
        if !arrow && let Some(o) = link_overlay(i.width) {
            over(&mut i.bgra, &o.bgra, i.width, o.width);
        }
        return Some(i);
    }
    shell_icon(path, px)
}

/// Windows' own shortcut arrow (stock icon SIID_LINK) at `px`: the arrow sits bottom-left on a full-size canvas.
pub fn link_overlay(px: u32) -> Option<Icon> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::UI::Shell::{SHGSI_ICONLOCATION, SHGetStockIconInfo, SHSTOCKICONINFO, SIID_LINK};
    static CACHE: OnceLock<Mutex<HashMap<u32, Option<Icon>>>> = OnceLock::new();
    let c = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(i) = c.lock().unwrap().get(&px) {
        return i.clone();
    }
    let mut info = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
    let icon = unsafe { SHGetStockIconInfo(SIID_LINK, SHGSI_ICONLOCATION, &mut info) }.ok().and_then(|_| extract_icon(&from_wide(&info.szPath), info.iIcon, px));
    c.lock().unwrap().insert(px, icon.clone());
    icon
}

/// Premultiplied "source over" of `top` (width tw) onto `dst` (width dw), both square, aligned top-left.
fn over(dst: &mut [u8], top: &[u8], dw: u32, tw: u32) {
    let n = dw.min(tw) as usize;
    for y in 0..n {
        for x in 0..n {
            let s = (y * tw as usize + x) * 4;
            let d = (y * dw as usize + x) * 4;
            let a = top[s + 3] as u32;
            if a == 0 {
                continue;
            }
            for k in 0..4 {
                dst[d + k] = (top[s + k] as u32 + dst[d + k] as u32 * (255 - a) / 255).min(255) as u8;
            }
        }
    }
}

/// The icon of a program (an "Open with" handler given by its exe path); None for app ids and missing files.
pub fn program_icon(name: &str) -> Option<Icon> {
    let p = std::path::Path::new(name.trim_matches('"'));
    if !p.is_absolute() || !p.is_file() {
        return None;
    }
    let _c = com();
    file_icon(&p.to_string_lossy(), 0)
}

fn file_icon(file: &str, idx: i32) -> Option<Icon> {
    use windows::Win32::UI::Shell::ExtractIconExW;
    use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON};
    if file.is_empty() {
        return None;
    }
    let w = wide(file);
    let mut small = HICON::default();
    let n = unsafe { ExtractIconExW(PCWSTR(w.as_ptr()), idx, None, Some(&mut small), 1) };
    if n == 0 || small.is_invalid() {
        return None;
    }
    let size = unsafe { GetSystemMetrics(SM_CXSMICON).max(16) } as u32;
    let r = render_alpha(size, size, |dc| unsafe {
        let _ = DrawIconEx(dc, 0, 0, small, size as i32, size as i32, 0, None, DI_NORMAL);
    });
    unsafe {
        let _ = DestroyIcon(small);
    }
    r
}

/// Convenience for one path.
pub fn list_one(path: &Path) -> Res<Vec<MenuItem>> {
    list(&[path.to_path_buf()], false)
}

#[cfg(test)]
mod resample_tests {
    use super::*;

    #[test]
    fn box_downscale_preserves_symmetry_and_premultiplied_alpha() {
        // Symmetric 32x32 filled square (margin 4..28) -> 20x20 must stay horizontally & vertically symmetric
        let (sw, sh) = (32u32, 32u32);
        let mut src = vec![0u8; (sw * sh * 4) as usize];
        for y in 4..28 {
            for x in 4..28 {
                let i = ((y * sw + x) * 4) as usize;
                src[i] = 200;
                src[i + 1] = 210;
                src[i + 2] = 220;
                src[i + 3] = 255;
            }
        }
        let dst = resample_box(&src, sw, sh, 20, 20);
        assert_eq!(dst.len(), 20 * 20 * 4);
        for y in 0..20 {
            for x in 0..20 {
                let a = ((y * 20 + x) * 4) as usize;
                let b = ((y * 20 + (19 - x)) * 4) as usize;
                let c = (((19 - y) * 20 + x) * 4) as usize;
                assert_eq!(&dst[a..a + 4], &dst[b..b + 4], "horizontal symmetry failed at ({x},{y})");
                assert_eq!(&dst[a..a + 4], &dst[c..c + 4], "vertical symmetry failed at ({x},{y})");
                assert!(dst[a] <= dst[a + 3] && dst[a + 1] <= dst[a + 3] && dst[a + 2] <= dst[a + 3]);
            }
        }
        // Edge pixels must be smoothly anti-aliased (not binary 0/255 like nearest-neighbor)
        let edge_alpha = dst[((2 * 20 + 10) * 4 + 3) as usize];
        assert!(edge_alpha > 0 && edge_alpha < 255, "expected smooth AA alpha, got {edge_alpha}");
    }
}
