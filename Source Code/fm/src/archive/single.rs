//! one compressed file (.gz .bz2 .xz .zst .lz4) with no tar inside.
use super::*;

pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let _ = (path, opts);
    Err(Error::Other("not built yet".into()))
}

pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let _ = (path, dest, pick, opts);
    Err(Error::Other("not built yet".into()))
}

/// True when the compressed stream holds a tar (its first 512 bytes after unpacking carry "ustar" at 257).
pub fn holds_tar(path: &Path) -> bool {
    let _ = path;
    false
}
