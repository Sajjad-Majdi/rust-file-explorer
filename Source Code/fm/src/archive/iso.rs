//! ISO 9660 + Joliet read.
use super::*;

pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let _ = (path, opts);
    Err(Error::Other("not built yet".into()))
}

pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let _ = (path, dest, pick, opts);
    Err(Error::Other("not built yet".into()))
}
