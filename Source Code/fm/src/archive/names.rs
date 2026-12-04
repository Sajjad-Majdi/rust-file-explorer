//! Item names: Windows-safe names on disk, and decoding of old archive names stored without a UTF-8 flag.

/// A name Windows can create: `<>:"|?*` and control characters become `_`, a trailing dot or space gets `_`, and the
/// reserved device names (CON, PRN, AUX, NUL, COM1-9, LPT1-9, with any extension) get `_` after the stem.
/// `/` and `\` (never part of one name) also become `_`; an empty name becomes `_`; a name longer than Windows allows
/// (255 UTF-16 units) is cut, keeping its extension.
pub fn windows_safe(name: &str) -> String {
    let mut s: String = name.chars().map(|c| if (c as u32) < 0x20 || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') { '_' } else { c }).collect();
    if s.is_empty() {
        return "_".into();
    }
    // reserved device names: the part before the first dot, without trailing spaces, is what Windows checks
    let stem_end = s.find('.').unwrap_or(s.len());
    let stem = s[..stem_end].trim_end_matches(' ');
    if is_reserved(stem) {
        let at = stem.len();
        s.insert(at, '_');
    }
    if s.ends_with('.') || s.ends_with(' ') {
        s.push('_');
    }
    shorten(s)
}

fn is_reserved(stem: &str) -> bool {
    let u = stem.to_ascii_uppercase();
    match u.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => {
            let mut ch = u.chars();
            let head: String = ch.by_ref().take(3).collect();
            let rest: Vec<char> = ch.collect();
            (head == "COM" || head == "LPT") && rest.len() == 1 && matches!(rest[0], '1'..='9' | '¹' | '²' | '³')
        }
    }
}

/// Cut a name to 255 UTF-16 units, keeping the extension when it is short.
fn shorten(s: String) -> String {
    const MAX: usize = 255;
    if s.encode_utf16().count() <= MAX {
        return s;
    }
    let (stem, ext) = match s.rfind('.') {
        Some(i) if i > 0 && s[i..].encode_utf16().count() <= 16 => (&s[..i], &s[i..]),
        _ => (s.as_str(), ""),
    };
    let room = MAX - ext.encode_utf16().count();
    let mut out = String::new();
    let mut used = 0;
    for c in stem.chars() {
        let w = c.len_utf16();
        if used + w > room {
            break;
        }
        used += w;
        out.push(c);
    }
    // the cut must not leave a trailing dot or space either
    while out.ends_with('.') || out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() {
        out.push('_');
    }
    out.push_str(ext);
    out
}

/// Decode a name stored as raw bytes with no UTF-8 flag: valid UTF-8 first, then the code page that reads it best
/// (CP1256 for Persian/Arabic, CP437 for DOS zips, the system ANSI code page).
/// CP720 (Arabic DOS, used by the Windows zip folder on Arabic/Persian systems) and the system OEM code page are
/// tried too. Each reading gets a score: Persian/Arabic letters in whole words and common Persian words count up,
/// box-drawing and symbol junk and script mixing inside one word count down; the best score wins.
pub fn decode_legacy(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    let mut cands: Vec<String> = vec![
        encoding_rs::WINDOWS_1256.decode_without_bom_handling(raw).0.into_owned(),
        table_decode(raw, &CP720),
        table_decode(raw, &CP437),
    ];
    for cp in system_code_pages() {
        if matches!(cp, 1256 | 720 | 437 | 65001) {
            continue;
        }
        if let Some(s) = win_decode(cp, raw) {
            cands.push(s);
        }
    }
    let mut best = 0;
    let mut best_score = i64::MIN;
    for (i, c) in cands.iter().enumerate() {
        let sc = score(c);
        if sc > best_score {
            best_score = sc;
            best = i;
        }
    }
    persian_letters(cands.swap_remove(best))
}

/// Old code pages store the Persian ی and ک as the Arabic ي and ك: show the Persian letters when the name is
/// clearly Persian (it holds پ چ ژ گ ک or the zero-width non-joiner of Persian words).
fn persian_letters(s: String) -> String {
    let persian = s.chars().any(|c| matches!(c as u32, 0x067E | 0x0686 | 0x0698 | 0x06AF | 0x06A9 | 0x200C));
    if !persian {
        return s;
    }
    s.chars().map(|c| match c { '\u{064A}' => '\u{06CC}', '\u{0643}' => '\u{06A9}', _ => c }).collect()
}

/// The system ANSI and OEM code pages (ANSI first).
fn system_code_pages() -> [u32; 2] {
    use windows::Win32::Globalization::{GetACP, GetOEMCP};
    unsafe { [GetACP(), GetOEMCP()] }
}

/// Decode with a Windows code page; None when the bytes are not valid in it.
fn win_decode(cp: u32, raw: &[u8]) -> Option<String> {
    use windows::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};
    if raw.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let n = MultiByteToWideChar(cp, MB_ERR_INVALID_CHARS, raw, None);
        if n <= 0 {
            return None;
        }
        let mut w = vec![0u16; n as usize];
        let n = MultiByteToWideChar(cp, MB_ERR_INVALID_CHARS, raw, Some(&mut w));
        if n <= 0 {
            return None;
        }
        w.truncate(n as usize);
        Some(String::from_utf16_lossy(&w))
    }
}

fn table_decode(raw: &[u8], hi: &[u16; 128]) -> String {
    raw.iter().map(|&b| if b < 0x80 { b as char } else { char::from_u32(hi[(b - 0x80) as usize] as u32).unwrap_or('\u{FFFD}') }).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Arabic,
    Latin,
    Other,
    Sep,
    Junk,
}

fn kind(c: char) -> Kind {
    let u = c as u32;
    match u {
        // the Arabic block (letters, Persian letters and digits) and the zero-width non-joiner of Persian words
        0x0600..=0x06FF | 0x200C => Kind::Arabic,
        0x41..=0x5A | 0x61..=0x7A | 0x30..=0x39 => Kind::Latin,
        0xC0..=0xFF if u != 0xD7 && u != 0xF7 => Kind::Latin,
        0x20 | 0x2D | 0x2E | 0x5F | 0x28 | 0x29 | 0x5B | 0x5D | 0x2F | 0x5C | 0x26 | 0x2C | 0x2B | 0x3D | 0x21 | 0x23 | 0x27 | 0x40 | 0x7E => Kind::Sep,
        // box drawing, blocks, shapes, math, Greek, typographic and Latin-1 symbols, controls, replacement
        0x00..=0x1F | 0x7F..=0x9F | 0xA0..=0xBF | 0xD7 | 0xF7 | 0x0370..=0x03FF | 0x2000..=0x2BFF | 0xFFFD | 0x0192 => Kind::Junk,
        _ => Kind::Other,
    }
}

/// Common Persian words and pieces of names (file names often hold them).
const WORDS: &[&str] = &[
    "های", "ها", "فایل", "پوشه", "جدید", "عکس", "سند", "گزارش", "نامه", "کتاب", "فیلم", "آهنگ", "متن", "برنامه", "پروژه", "تصویر", "صورت", "حساب",
    "مالی", "اداری", "درس", "جلسه", "تمرین", "نهایی", "اول", "دوم", "سوم", "من", "از", "به", "با", "در", "که", "این", "است", "ی ", "ای", "ستان",
    "ملف", "جديد", "صورة",
];

fn score(s: &str) -> i64 {
    let mut sc: i64 = 0;
    let mut prev = Kind::Sep;
    for c in s.chars() {
        let k = kind(c);
        sc += match k {
            Kind::Arabic => 3,
            Kind::Latin => 1,
            Kind::Sep => 0,
            Kind::Other => -1,
            Kind::Junk => -5,
        };
        // a word that mixes scripts reads as mojibake (Arabic letter next to a Latin letter or a symbol)
        let mix = matches!((prev, k), (Kind::Arabic, Kind::Latin) | (Kind::Latin, Kind::Arabic) | (Kind::Arabic, Kind::Junk) | (Kind::Junk, Kind::Arabic) | (Kind::Arabic, Kind::Other) | (Kind::Other, Kind::Arabic));
        if mix && !c.is_ascii_digit() {
            sc -= 4;
        }
        prev = k;
    }
    // Persian-only letters (پ چ ژ گ ک ی) are a strong sign of a right Persian reading
    sc += s.chars().filter(|c| matches!(*c as u32, 0x067E | 0x0686 | 0x0698 | 0x06AF | 0x06A9 | 0x06CC)).count() as i64 * 2;
    for w in WORDS {
        sc += s.matches(w).count() as i64 * 4;
    }
    sc
}

/// CP437 (DOS US) bytes 0x80-0xFF.
const CP437: [u16; 128] = [
    0x00C7, 0x00FC, 0x00E9, 0x00E2, 0x00E4, 0x00E0, 0x00E5, 0x00E7, 0x00EA, 0x00EB, 0x00E8, 0x00EF, 0x00EE, 0x00EC, 0x00C4, 0x00C5, 0x00C9, 0x00E6,
    0x00C6, 0x00F4, 0x00F6, 0x00F2, 0x00FB, 0x00F9, 0x00FF, 0x00D6, 0x00DC, 0x00A2, 0x00A3, 0x00A5, 0x20A7, 0x0192, 0x00E1, 0x00ED, 0x00F3, 0x00FA,
    0x00F1, 0x00D1, 0x00AA, 0x00BA, 0x00BF, 0x2310, 0x00AC, 0x00BD, 0x00BC, 0x00A1, 0x00AB, 0x00BB, 0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x2561,
    0x2562, 0x2556, 0x2555, 0x2563, 0x2551, 0x2557, 0x255D, 0x255C, 0x255B, 0x2510, 0x2514, 0x2534, 0x252C, 0x251C, 0x2500, 0x253C, 0x255E, 0x255F,
    0x255A, 0x2554, 0x2569, 0x2566, 0x2560, 0x2550, 0x256C, 0x2567, 0x2568, 0x2564, 0x2565, 0x2559, 0x2558, 0x2552, 0x2553, 0x256B, 0x256A, 0x2518,
    0x250C, 0x2588, 0x2584, 0x258C, 0x2590, 0x2580, 0x03B1, 0x00DF, 0x0393, 0x03C0, 0x03A3, 0x03C3, 0x00B5, 0x03C4, 0x03A6, 0x0398, 0x03A9, 0x03B4,
    0x221E, 0x03C6, 0x03B5, 0x2229, 0x2261, 0x00B1, 0x2265, 0x2264, 0x2320, 0x2321, 0x00F7, 0x2248, 0x00B0, 0x2219, 0x00B7, 0x221A, 0x207F, 0x00B2,
    0x25A0, 0x00A0,
];

/// CP720 (DOS Arabic) bytes 0x80-0xFF.
const CP720: [u16; 128] = [
    0x0080, 0x0081, 0x00E9, 0x00E2, 0x0084, 0x00E0, 0x0086, 0x00E7, 0x00EA, 0x00EB, 0x00E8, 0x00EF, 0x00EE, 0x008D, 0x008E, 0x008F, 0x0090, 0x0651,
    0x0652, 0x00F4, 0x00A4, 0x0640, 0x00FB, 0x00F9, 0x0621, 0x0622, 0x0623, 0x0624, 0x00A3, 0x0625, 0x0626, 0x0627, 0x0628, 0x0629, 0x062A, 0x062B,
    0x062C, 0x062D, 0x062E, 0x062F, 0x0630, 0x0631, 0x0632, 0x0633, 0x0634, 0x0635, 0x00AB, 0x00BB, 0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x2561,
    0x2562, 0x2556, 0x2555, 0x2563, 0x2551, 0x2557, 0x255D, 0x255C, 0x255B, 0x2510, 0x2514, 0x2534, 0x252C, 0x251C, 0x2500, 0x253C, 0x255E, 0x255F,
    0x255A, 0x2554, 0x2569, 0x2566, 0x2560, 0x2550, 0x256C, 0x2567, 0x2568, 0x2564, 0x2565, 0x2559, 0x2558, 0x2552, 0x2553, 0x256B, 0x256A, 0x2518,
    0x250C, 0x2588, 0x2584, 0x258C, 0x2590, 0x2580, 0x0636, 0x0637, 0x0638, 0x0639, 0x063A, 0x0641, 0x00B5, 0x0642, 0x0643, 0x0644, 0x0645, 0x0646,
    0x0647, 0x0648, 0x0649, 0x064A, 0x2261, 0x064B, 0x064C, 0x064D, 0x064E, 0x064F, 0x0650, 0x2248, 0x00B0, 0x2219, 0x00B7, 0x221A, 0x207F, 0x00B2,
    0x25A0, 0x00A0,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        assert_eq!(windows_safe("a<b>c:d\"e|f?g*h"), "a_b_c_d_e_f_g_h");
        assert_eq!(windows_safe("CON"), "CON_");
        assert_eq!(windows_safe("con.txt"), "con_.txt");
        assert_eq!(windows_safe("Com1.tar.gz"), "Com1_.tar.gz");
        assert_eq!(windows_safe("LPT9"), "LPT9_");
        assert_eq!(windows_safe("COM10"), "COM10");
        assert_eq!(windows_safe("CONSOLE.txt"), "CONSOLE.txt");
        assert_eq!(windows_safe("NUL .txt"), "NUL_ .txt");
        assert_eq!(windows_safe("name."), "name._");
        assert_eq!(windows_safe("name "), "name _");
        assert_eq!(windows_safe("tab\there"), "tab_here");
        assert_eq!(windows_safe(""), "_");
        assert_eq!(windows_safe("گزارش.txt"), "گزارش.txt");
        let long = format!("{}.txt", "ب".repeat(300));
        let s = windows_safe(&long);
        assert_eq!(s.encode_utf16().count(), 255);
        assert!(s.ends_with(".txt"));
    }

    /// The bytes an old Persian Windows wrote: CP1256, where ی is stored as the Arabic ي.
    pub fn cp1256(s: &str) -> Vec<u8> {
        let s = s.replace('\u{06CC}', "\u{064A}");
        let (b, _, bad) = encoding_rs::WINDOWS_1256.encode(&s);
        assert!(!bad, "{s} is not CP1256");
        b.into_owned()
    }

    #[test]
    fn legacy_utf8_first() {
        assert_eq!(decode_legacy("سلام دنیا.txt".as_bytes()), "سلام دنیا.txt");
        assert_eq!(decode_legacy(b"plain.txt"), "plain.txt");
    }

    #[test]
    fn legacy_persian_cp1256() {
        // an Arabic name stays Arabic (no Persian letter in it)
        assert_eq!(decode_legacy(&cp1256("كتاب عربي.txt")), "كتاب عربي.txt");
        for n in ["گزارش مالی.txt", "عکس‌های سفر", "پوشه جدید", "نامه اداری پروژه 1402.docx", "چ", "ژاله.jpg", "کتاب"] {
            assert_eq!(decode_legacy(&cp1256(n)), n, "name {n}");
        }
    }

    #[test]
    fn legacy_cp437_and_cp720() {
        // "Café Über.txt" in CP437
        let raw = [b'C', b'a', b'f', 0x82, b' ', 0x9A, b'b', b'e', b'r', b'.', b't', b'x', b't'];
        assert_eq!(decode_legacy(&raw), "Café Über.txt");
        // "ملف جديد.txt" in CP720 (Arabic DOS)
        let enc: Vec<u8> = "ملف جديد.txt".chars().map(|c| if c.is_ascii() { c as u8 } else { CP720.iter().position(|&u| u as u32 == c as u32).unwrap() as u8 + 0x80 }).collect();
        assert_eq!(decode_legacy(&enc), "ملف جديد.txt");
    }
}
