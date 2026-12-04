//! Adds the app icon and the version resource (ProductName, CompanyName, FileDescription, version) to RustFileExplorer.exe and
//! wfm.exe with windres (GNU toolchain). The GNU preprocessor breaks on paths with spaces, so the inputs are staged in
//! a space-free temp folder first. On other toolchains the exes build without resources.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/wfiles.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        println!("cargo:warning=no icon/version resource (needs the GNU toolchain with windres)");
        return;
    }
    static_winpthread();
    let stage = PathBuf::from(std::env::var("TEMP").or_else(|_| std::env::var("TMP")).unwrap_or_else(|_| ".".into())).join("wintools-res-fm");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::copy("assets/wfiles.ico", stage.join("app.ico")).unwrap();
    let v = std::env::var("CARGO_PKG_VERSION").unwrap();
    let n: Vec<&str> = v.split('.').collect();
    let rc = format!(
        "1 ICON \"app.ico\"
1 VERSIONINFO
FILEVERSION {0},{1},{2},0
PRODUCTVERSION {0},{1},{2},0
BEGIN
 BLOCK \"StringFileInfo\"
 BEGIN
  BLOCK \"040904B0\"
  BEGIN
   VALUE \"CompanyName\", \"Sajjad Majdi\"
   VALUE \"FileDescription\", \"Rust File Explorer\"
   VALUE \"FileVersion\", \"{3}\"
   VALUE \"ProductName\", \"Rust File Explorer\"
   VALUE \"ProductVersion\", \"{3}\"
   VALUE \"LegalCopyright\", \"Copyright (c) 2026 Sajjad Majdi. MIT License.\"
  END
 END
 BLOCK \"VarFileInfo\"
 BEGIN
  VALUE \"Translation\", 0x409, 1200
 END
END
",
        n[0], n[1], n[2], v
    );
    std::fs::write(stage.join("app.rc"), rc).unwrap();
    let ok = Command::new("windres").current_dir(&stage).args(["-O", "coff", "-i", "app.rc", "-o", "app_res.o"]).status().map(|s| s.success()).unwrap_or(false);
    if !ok {
        println!("cargo:warning=windres failed: exes built without icon/version resource");
        return;
    }
    println!("cargo:rustc-link-arg-bins={}", stage.join("app_res.o").display());
}

/// unrar_sys (the built-in UnRAR) asks the linker for `-lpthread`, which ld takes from the winpthread DLL import
/// library; Rust's std links the static winpthread too, and the two clash (multiple definition of pthread_*).
/// A copy of the static library in our own search folder is found first, so `-lpthread` is static as well and the
/// exes need no libwinpthread-1.dll.
fn static_winpthread() {
    let Ok(out) = std::env::var("OUT_DIR") else { return };
    for gcc in ["x86_64-w64-mingw32-gcc", "gcc"] {
        let Ok(o) = Command::new(gcc).arg("-print-file-name=libpthread.a").output() else { continue };
        let lib = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
        if lib.is_absolute() && lib.is_file() && std::fs::copy(&lib, PathBuf::from(&out).join("libpthread.a")).is_ok() {
            println!("cargo:rustc-link-search=native={out}");
            return;
        }
    }
    println!("cargo:warning=static winpthread not found: linking UnRAR may clash with std's winpthread");
}
