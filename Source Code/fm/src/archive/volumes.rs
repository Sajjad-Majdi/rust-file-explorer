//! Multi-part archives: find the first volume from any part, list all parts, and read them as one stream.
use std::path::{Path, PathBuf};

/// The first volume of a multi-part archive given any part (`x.part3.rar` -> `x.part1.rar`, `x.r02` -> `x.rar`,
/// `x.7z.003` -> `x.7z.001`, `x.z02` -> `x.zip`... ). None when `path` is not a volume name; Some(path) for a first one.
pub fn first_volume(path: &Path) -> Option<PathBuf> {
    let _ = path;
    None
}
