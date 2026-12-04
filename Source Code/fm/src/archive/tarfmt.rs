//! tar (plain or in gz/bz2/xz/zst/lz4) read; tar.gz / tar.zst write.
use super::*;

pub fn list(path: &Path, opts: &Opts) -> AResult<Listing> {
    let _ = (path, opts);
    Err(Error::Other("not built yet".into()))
}

pub fn extract(path: &Path, dest: &Path, pick: &Pick, opts: &Opts) -> AResult<Report> {
    let _ = (path, dest, pick, opts);
    Err(Error::Other("not built yet".into()))
}

pub fn create(sources: &[PathBuf], out: &Path, co: &CreateOpts, opts: &Opts) -> AResult<()> {
    let _ = (sources, out, co, opts);
    Err(Error::Other("not built yet".into()))
}
