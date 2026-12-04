//! Item names: Windows-safe names on disk, and decoding of old archive names stored without a UTF-8 flag.

/// A name Windows can create: `<>:"|?*` and control characters become `_`, a trailing dot or space gets `_`, and the
/// reserved device names (CON, PRN, AUX, NUL, COM1-9, LPT1-9, with any extension) get `_` after the stem.
pub fn windows_safe(name: &str) -> String {
    let _ = name;
    todo!("names::windows_safe")
}

/// Decode a name stored as raw bytes with no UTF-8 flag: valid UTF-8 first, then the code page that reads it best
/// (CP1256 for Persian/Arabic, CP437 for DOS zips, the system ANSI code page).
pub fn decode_legacy(raw: &[u8]) -> String {
    let _ = raw;
    todo!("names::decode_legacy")
}
