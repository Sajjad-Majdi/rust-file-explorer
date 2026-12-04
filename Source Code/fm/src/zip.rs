//! Zip and unzip with what Windows already has, run hidden:
//! - Windows' own tar.exe (bsdtar) for the normal case (fast, native).
//! - .NET's ZipArchive (through a hidden PowerShell) when a name has characters outside ASCII: Windows' tar.exe
//!   3.8.x crashes (access violation) on names such as Persian ones, and .NET writes and reads UTF-8 names right.
use crate::util::*;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

fn tar_exe() -> PathBuf {
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    sys.join(r"System32\tar.exe")
}

fn run_tar(args: &[std::ffi::OsString]) -> Res<()> {
    let tar = tar_exe();
    if !tar.is_file() {
        return Err("tar.exe not found (it ships with Windows 10 1803 and later)".into());
    }
    let out = hidden_command(&tar).args(args).output().map_err(|e| format!("cannot run tar.exe: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("tar.exe failed: {}", if msg.is_empty() { format!("exit code 0x{:X}", out.status.code().unwrap_or(-1) as u32) } else { msg }));
    }
    Ok(())
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        o.push(T[(n >> 18) as usize & 63] as char);
        o.push(T[(n >> 12) as usize & 63] as char);
        o.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        o.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    o
}

/// PowerShell single-quoted literal.
fn psq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn run_ps(script: &str) -> Res<()> {
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let ps = sys.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let enc: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let out = hidden_command(&ps)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &b64(&enc)])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run PowerShell: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        let line = msg.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("unknown error").to_string();
        return Err(format!("zip failed: {line}"));
    }
    Ok(())
}

fn ascii(s: &std::ffi::OsStr) -> bool {
    s.to_string_lossy().is_ascii() && s.to_str().is_some()
}

/// Is every name below `p` (and `p` itself) plain ASCII?
fn tree_ascii(p: &Path) -> bool {
    if !ascii(p.as_os_str()) {
        return false;
    }
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        if !d.is_dir() {
            continue;
        }
        let Ok(list) = crate::list::list_dir(&d, true) else { continue };
        for e in list {
            if !e.name.is_ascii() {
                return false;
            }
            if e.is_dir() && e.attrs & ATTR_REPARSE == 0 {
                stack.push(d.join(&e.name));
            }
        }
    }
    true
}

/// Are all entry names in this .zip plain ASCII? (reads only the central directory; None when it cannot tell)
pub fn zip_names_ascii(zip: &Path) -> Option<bool> {
    let mut f = std::fs::File::open(zip).ok()?;
    let len = f.metadata().ok()?.len();
    let tail = len.min(66 * 1024);
    f.seek(SeekFrom::Start(len - tail)).ok()?;
    let mut buf = vec![0u8; tail as usize];
    f.read_exact(&mut buf).ok()?;
    let eocd = (0..buf.len().saturating_sub(21)).rev().find(|&i| buf[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])?;
    let count = u16::from_le_bytes([buf[eocd + 10], buf[eocd + 11]]) as usize;
    let size = u32::from_le_bytes(buf[eocd + 12..eocd + 16].try_into().ok()?) as u64;
    let off = u32::from_le_bytes(buf[eocd + 16..eocd + 20].try_into().ok()?) as u64;
    if off == 0xFFFF_FFFF || size == 0xFFFF_FFFF || off + size > len {
        return None; // zip64: let .NET handle it
    }
    let mut cd = vec![0u8; size as usize];
    f.seek(SeekFrom::Start(off)).ok()?;
    f.read_exact(&mut cd).ok()?;
    let mut i = 0usize;
    for _ in 0..count {
        if i + 46 > cd.len() || cd[i..i + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return None;
        }
        let n = u16::from_le_bytes([cd[i + 28], cd[i + 29]]) as usize;
        let x = u16::from_le_bytes([cd[i + 30], cd[i + 31]]) as usize;
        let c = u16::from_le_bytes([cd[i + 32], cd[i + 33]]) as usize;
        let name = cd.get(i + 46..i + 46 + n)?;
        if !name.is_ascii() {
            return Some(false);
        }
        i += 46 + n + x + c;
    }
    Some(true)
}

/// Pack files and folders into a .zip. Each item goes in under its own name. Fails when `out` exists.
pub fn zip(srcs: &[PathBuf], out: &Path) -> Res<PathBuf> {
    let out = abs(out);
    if out.exists() {
        return Err(format!("already exists: {}", out.display()));
    }
    if srcs.is_empty() {
        return Err("nothing to zip".into());
    }
    let srcs: Vec<PathBuf> = srcs.iter().map(abs).collect();
    for s in &srcs {
        if !s.exists() {
            return Err(format!("not found: {}", s.display()));
        }
        if s.parent().is_none() || s.file_name().is_none() {
            return Err(format!("cannot zip a drive root: {}", s.display()));
        }
    }
    let plain = ascii(out.as_os_str()) && srcs.iter().all(|s| tree_ascii(s));
    let r = if plain {
        // -a picks the format from the .zip suffix.
        let mut args: Vec<std::ffi::OsString> = vec!["-a".into(), "-c".into(), "-f".into(), out.clone().into_os_string()];
        for s in &srcs {
            args.push("-C".into());
            args.push(s.parent().unwrap().as_os_str().to_owned());
            args.push(s.file_name().unwrap().to_owned());
        }
        run_tar(&args)
    } else {
        let items = srcs.iter().map(|s| psq(&s.to_string_lossy())).collect::<Vec<_>>().join(",");
        let script = format!(
            "$ErrorActionPreference='Stop'\nAdd-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem\n\
             $z = [System.IO.Compression.ZipFile]::Open({}, 'Create')\n\
             try {{ foreach ($item in @({items})) {{\n\
               $i = Get-Item -LiteralPath $item -Force\n\
               if ($i.PSIsContainer) {{\n\
                 [void]$z.CreateEntry($i.Name + '/')\n\
                 Get-ChildItem -LiteralPath $i.FullName -Recurse -Force | ForEach-Object {{\n\
                   $rel = $i.Name + '/' + $_.FullName.Substring($i.FullName.Length + 1).Replace('\\','/')\n\
                   if ($_.PSIsContainer) {{ [void]$z.CreateEntry($rel + '/') }}\n\
                   else {{ [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($z, $_.FullName, $rel, 'Optimal') }} }}\n\
               }} else {{ [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($z, $i.FullName, $i.Name, 'Optimal') }}\n\
             }} }} finally {{ $z.Dispose() }}\n",
            psq(&out.to_string_lossy())
        );
        run_ps(&script)
    };
    if let Err(e) = r {
        let _ = std::fs::remove_file(&out);
        return Err(e);
    }
    let mut op = crate::journal::Op::new("zip");
    op.created.push(out.clone());
    crate::journal::record_quiet(op);
    Ok(out)
}

/// Unpack an archive into `dir` (created when missing). .zip always works; .tar, .tgz, .7z and others go through
/// tar.exe. Existing files with the same names are replaced.
fn unzip_raw(archive: &Path, dir: &Path, pw: Option<&str>) -> Res<PathBuf> {
    let archive = abs(archive);
    let dir = abs(dir);
    if !archive.is_file() {
        return Err(format!("not found: {}", archive.display()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    // RAR, a password, or an encrypted zip: an installed 7-Zip / WinRAR does it (tar.exe reads only some RAR and no
    // encrypted archive, and Windows' zip folder would open its own password window)
    let rar = is_rar(&archive);
    let encrypted_zip = zip_encrypted(&archive);
    let tools = tools(rar);
    if pw.is_some() || rar || encrypted_zip {
        if !tools.is_empty() {
            return run_tools(&tools, &archive, &dir, pw).map(|_| dir);
        }
        if pw.is_some() || encrypted_zip {
            return Err(NO_TOOL_PASSWORD.into());
        }
    }
    let is_zip = std::fs::File::open(&archive).ok().and_then(|mut f| {
        let mut m = [0u8; 4];
        f.read_exact(&mut m).ok().map(|_| m == [0x50, 0x4b, 0x03, 0x04] || m == [0x50, 0x4b, 0x05, 0x06])
    }) == Some(true);
    let plain = ascii(archive.as_os_str()) && ascii(dir.as_os_str()) && (!is_zip || zip_names_ascii(&archive) == Some(true));
    // Each way in turn, until one works: tar.exe (fast; crashes on non-ASCII names, cannot read Deflate64 or some
    // zips made by other tools), .NET's ZipArchive (zips only), then Windows' own zip folder (what File Explorer's
    // "Extract all" uses; reads Deflate64 too). A later way overwrites what an earlier one left half done.
    let mut ways: Vec<fn(&Path, &Path) -> Res<()>> = vec![];
    if plain || !is_zip {
        ways.push(unzip_tar);
    }
    if is_zip {
        ways.push(unzip_dotnet);
    }
    ways.push(unzip_shell);
    let mut first_err: Option<String> = None;
    for way in ways {
        match way(&archive, &dir) {
            Ok(()) => return Ok(dir),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let err = first_err.unwrap_or_else(|| "cannot extract".into());
    // Windows could not: an installed extractor may (an encrypted 7z, a newer format ...)
    if !tools.is_empty() {
        return run_tools(&tools, &archive, &dir, None).map(|_| dir);
    }
    if says_password(&err) {
        return Err(NO_TOOL_PASSWORD.into());
    }
    Err(if rar { NO_TOOL_RAR.into() } else { err })
}

fn unzip_tar(archive: &Path, dir: &Path) -> Res<()> {
    let args: Vec<std::ffi::OsString> = vec!["-x".into(), "-f".into(), archive.as_os_str().to_owned(), "-C".into(), dir.as_os_str().to_owned()];
    run_tar(&args)
}

fn unzip_dotnet(archive: &Path, dir: &Path) -> Res<()> {
    let script = format!(
        "$ErrorActionPreference='Stop'\nAdd-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem\n\
         $dir = [System.IO.Path]::GetFullPath({}) + '\\'\n\
         $z = [System.IO.Compression.ZipFile]::OpenRead({})\n\
         try {{ foreach ($e in $z.Entries) {{\n\
           $dest = [System.IO.Path]::GetFullPath([System.IO.Path]::Combine($dir, $e.FullName))\n\
           if (-not $dest.StartsWith($dir, [System.StringComparison]::OrdinalIgnoreCase)) {{ throw ('unsafe path in the zip: ' + $e.FullName) }}\n\
           if ($e.FullName.EndsWith('/')) {{ [void][System.IO.Directory]::CreateDirectory($dest); continue }}\n\
           [void][System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($dest))\n\
           [System.IO.Compression.ZipFileExtensions]::ExtractToFile($e, $dest, $true)\n\
         }} }} finally {{ $z.Dispose() }}\n",
        psq(&dir.to_string_lossy()),
        psq(&archive.to_string_lossy())
    );
    run_ps(&script).map_err(|e| e.replacen("zip failed", "extract failed", 1))
}

/// Windows' own zip folder: copy everything inside the archive into `dir` with no UI (overwrites).
fn unzip_shell(archive: &Path, dir: &Path) -> Res<()> {
    let items: Vec<String> = crate::namespace::children(&archive.to_string_lossy())?.into_iter().map(|e| e.parsing).collect();
    if items.is_empty() {
        return Err(format!("Windows cannot open {} as a folder", archive.display()));
    }
    crate::namespace::copy(&items, &dir.to_string_lossy())
}

/* ── archives Windows cannot open: an installed 7-Zip or WinRAR does them ─────────────────────────────────── */

/// The extract error that means "ask for the password and try again" (the window shows a password box).
pub const NEED_PASSWORD: &str = "This archive is protected with a password";
/// Same, after a password that did not open it.
pub const WRONG_PASSWORD: &str = "That password does not open this archive";
const NO_TOOL_PASSWORD: &str = "This archive is protected with a password. Install 7-Zip or WinRAR to extract it.";
const NO_TOOL_RAR: &str = "Windows cannot open this RAR archive. Install 7-Zip or WinRAR to extract it.";

#[derive(Clone, Debug, PartialEq)]
enum Tool {
    /// 7z.exe (console): every format, passwords included
    Seven(PathBuf),
    /// WinRAR's UnRAR.exe (console): RAR only
    UnRar(PathBuf),
    /// WinRAR.exe (a window program, started hidden with -ibck): RAR, ZIP, 7z ...
    WinRar(PathBuf),
}

fn program_dirs() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vec![];
    for v in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(d) = std::env::var_os(v).map(PathBuf::from)
            && !out.contains(&d)
        {
            out.push(d);
        }
    }
    out
}

fn find_in_program_files(rel: &str) -> Option<PathBuf> {
    program_dirs().into_iter().map(|d| d.join(rel)).find(|p| p.is_file())
}

/// The installed extractors that can open this archive, best first (RAR: UnRAR, 7-Zip, WinRAR; others: 7-Zip,
/// WinRAR). `WFM_NO_EXTRACTORS=1` (tests) hides them all.
fn tools(rar: bool) -> Vec<Tool> {
    if std::env::var_os("WFM_NO_EXTRACTORS").is_some() {
        return vec![];
    }
    let seven = find_in_program_files(r"7-Zip\7z.exe").map(Tool::Seven);
    let unrar = find_in_program_files(r"WinRAR\UnRAR.exe").map(Tool::UnRar);
    let winrar = find_in_program_files(r"WinRAR\WinRAR.exe").map(Tool::WinRar);
    let order = if rar { [unrar, seven, winrar] } else { [seven, None, winrar] };
    order.into_iter().flatten().collect()
}

fn magic(archive: &Path, n: usize) -> Vec<u8> {
    let mut m = vec![0u8; n];
    let got = std::fs::File::open(archive).and_then(|mut f| f.read(&mut m)).unwrap_or(0);
    m.truncate(got);
    m
}

fn is_rar(archive: &Path) -> bool {
    magic(archive, 7).starts_with(b"Rar!\x1a\x07")
}

/// A zip whose first entry is encrypted (general purpose flag bit 0 of the first local header).
fn zip_encrypted(archive: &Path) -> bool {
    let m = magic(archive, 8);
    m.len() == 8 && m[..4] == [0x50, 0x4b, 0x03, 0x04] && m[6] & 1 == 1
}

/// Words an extractor prints when the password is missing or wrong.
fn says_password(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("password") || t.contains("encrypt")
}

/// Quote one argument for a Windows command line (CommandLineToArgvW rules).
fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// Start a window program with its window hidden (SW_HIDE) and wait for it: its exit code.
fn run_hidden_gui(exe: &Path, args: &[String]) -> Res<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CreateProcessW, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW, WaitForSingleObject};
    let cmd = std::iter::once(quote_arg(&exe.to_string_lossy())).chain(args.iter().map(|a| quote_arg(a))).collect::<Vec<_>>().join(" ");
    let mut cw: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
    let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, dwFlags: STARTF_USESHOWWINDOW, wShowWindow: 0, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(None, Some(windows::core::PWSTR(cw.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, windows::core::PCWSTR::null(), &si, &mut pi)
            .map_err(|e| format!("cannot start {}: {}", exe.display(), e.message()))?;
        let _ = CloseHandle(pi.hThread);
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(pi.hProcess, &mut code);
        let _ = CloseHandle(pi.hProcess);
        Ok(code)
    }
}

/// Extract with one installed tool. `Err(NEED_PASSWORD | WRONG_PASSWORD)` when the password is missing or wrong.
fn run_tool(tool: &Tool, archive: &Path, dir: &Path, pw: Option<&str>) -> Res<()> {
    let pw_err = || if pw.is_some() { WRONG_PASSWORD.to_string() } else { NEED_PASSWORD.to_string() };
    // the extractor puts files under this folder; a trailing backslash tells WinRAR / UnRAR it is a folder
    let mut d = dir.to_string_lossy().into_owned();
    if !d.ends_with('\\') {
        d.push('\\');
    }
    match tool {
        Tool::Seven(exe) => {
            // -p with an empty password: an encrypted archive fails at once ("Wrong password") instead of waiting
            // for a password on the console
            let out = hidden_command(exe)
                .args(["x", "-y", "-bso0", "-bsp0", "-bse1"])
                .arg(format!("-p{}", pw.unwrap_or("")))
                .arg(format!("-o{}", dir.display()))
                .arg("--")
                .arg(archive)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("cannot run 7-Zip: {e}"))?;
            if out.status.success() {
                return Ok(());
            }
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            if says_password(&text) {
                return Err(pw_err());
            }
            let line = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string();
            Err(format!("7-Zip could not extract it{}", if line.is_empty() { String::new() } else { format!(": {line}") }))
        }
        Tool::UnRar(exe) => {
            let out = hidden_command(exe)
                .args(["x", "-y", "-o+", "-idcdp"])
                .arg(match pw {
                    Some(p) => format!("-p{p}"),
                    None => "-p-".into(),
                })
                .arg("--")
                .arg(archive)
                .arg(&d)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("cannot run UnRAR: {e}"))?;
            let code = out.status.code().unwrap_or(-1);
            if code == 0 || code == 1 {
                return Ok(());
            }
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            // 11 = wrong password; an encrypted RAR opened with -p- also says "password"
            if code == 11 || says_password(&text) {
                return Err(pw_err());
            }
            let line = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string();
            Err(format!("UnRAR could not extract it{}", if line.is_empty() { format!(" (code {code})") } else { format!(": {line}") }))
        }
        Tool::WinRar(exe) => {
            // -ibck: in the background, -inul: no message boxes (an error never opens a window on the screen)
            let mut args: Vec<String> = ["x", "-ibck", "-inul", "-y", "-o+"].iter().map(|s| s.to_string()).collect();
            args.push(match pw {
                Some(p) => format!("-p{p}"),
                None => "-p-".into(),
            });
            args.push("--".into());
            args.push(archive.to_string_lossy().into_owned());
            args.push(d);
            match run_hidden_gui(exe, &args)? {
                0 | 1 => Ok(()),
                11 => Err(pw_err()),
                // WinRAR gives no text with -inul: an encrypted archive without a password fails with 3 (CRC) or 10
                3 | 10 if pw.is_none() => Err(NEED_PASSWORD.into()),
                3 => Err(pw_err()),
                c => Err(format!("WinRAR could not extract it (code {c})")),
            }
        }
    }
}

/// The installed tools in turn; a password answer ends it at once (every tool would say the same).
fn run_tools(tools: &[Tool], archive: &Path, dir: &Path, pw: Option<&str>) -> Res<()> {
    let mut first_err: Option<String> = None;
    for t in tools {
        match run_tool(t, archive, dir, pw) {
            Ok(()) => return Ok(()),
            Err(e) if e == NEED_PASSWORD || e == WRONG_PASSWORD => return Err(e),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    Err(first_err.unwrap_or_else(|| "cannot extract".into()))
}

/// Extract `archive` into `dir` (made when missing) with no undo record. Existing files may be replaced: callers
/// that must not overwrite give a new, empty folder (see `extract_safe`).
pub fn unzip(archive: &Path, dir: &Path) -> Res<PathBuf> {
    let dir = abs(dir);
    let created = !dir.exists();
    let before: std::collections::HashSet<String> = if created { Default::default() } else { crate::list::list_dir(&dir, true)?.into_iter().map(|e| e.name.to_lowercase()).collect() };
    unzip_raw(archive, &dir, None)?;
    let mut op = crate::journal::Op::new("unzip");
    if created {
        op.created.push(dir.clone());
    } else {
        for e in crate::list::list_dir(&dir, true)? {
            if !before.contains(&e.name.to_lowercase()) {
                op.created.push(dir.join(&e.name));
            }
        }
    }
    crate::journal::record_quiet(op);
    Ok(dir)
}

/// Extract without ever overwriting anything, for the window's "Extract to" / "Extract here".
/// "Extract to": into `parent\stem`, or `parent\stem (2)` when that name is taken.
/// "Extract here": into a fresh hidden folder first; when no top-level name clashes with what is already in
/// `parent` the entries move there, else the whole set stays together in `parent\stem (2)`.
/// One undo step removes exactly what this run made. Returns (where it went, true when it had to use a new
/// folder because of a clash).
pub fn extract_safe(archive: &Path, parent: &Path, stem: &str, here: bool) -> Res<(PathBuf, bool)> {
    extract_safe_pw(archive, parent, stem, here, None)
}

/// `extract_safe` with the archive's password (`Err(NEED_PASSWORD | WRONG_PASSWORD)`: ask for it and call again).
pub fn extract_safe_pw(archive: &Path, parent: &Path, stem: &str, here: bool, pw: Option<&str>) -> Res<(PathBuf, bool)> {
    let parent = abs(parent);
    let want = parent.join(stem);
    if !here {
        let target = if crate::journal::exists(&want) { crate::ops::unique_name(&want) } else { want.clone() };
        // a failed run leaves nothing behind: the folder is new, made by this run
        let out = unzip_raw(archive, &target, pw).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&target);
        })?;
        let mut op = crate::journal::Op::new("unzip");
        op.created.push(out.clone());
        crate::journal::record_quiet(op);
        return Ok((out, target != want));
    }
    let tmp = parent.join(format!(".rfe-extract-{}", std::process::id()));
    let tmp = if crate::journal::exists(&tmp) { crate::ops::unique_name(&tmp) } else { tmp };
    unzip_raw(archive, &tmp, pw).inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&tmp);
    })?;
    let names: Vec<String> = crate::list::list_dir(&tmp, true)?.into_iter().map(|e| e.name).collect();
    let clash = names.iter().any(|n| crate::journal::exists(&parent.join(n)));
    let mut op = crate::journal::Op::new("unzip");
    let (out, moved_to_new) = if clash {
        let target = crate::ops::unique_name(&want);
        std::fs::rename(&tmp, &target).map_err(|e| format!("cannot rename {}: {e}", tmp.display()))?;
        op.created.push(target.clone());
        (target, true)
    } else {
        for n in &names {
            let to = parent.join(n);
            std::fs::rename(tmp.join(n), &to).map_err(|e| format!("cannot move {n}: {e}"))?;
            op.created.push(to);
        }
        let _ = std::fs::remove_dir(&tmp);
        (parent.clone(), false)
    };
    crate::journal::record_quiet(op);
    Ok((out, moved_to_new))
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_args_like_windows() {
        assert_eq!(super::quote_arg("a"), "a");
        assert_eq!(super::quote_arg("a b"), "\"a b\"");
        assert_eq!(super::quote_arg(r"C:\x y\"), r#""C:\x y\\""#);
        assert_eq!(super::quote_arg(r#"-pa"b"#), r#""-pa\"b""#);
        assert_eq!(super::quote_arg(""), "\"\"");
    }

    #[test]
    fn base64() {
        assert_eq!(super::b64(b"Man"), "TWFu");
        assert_eq!(super::b64(b"Ma"), "TWE=");
        assert_eq!(super::b64(b"M"), "TQ==");
    }
}
