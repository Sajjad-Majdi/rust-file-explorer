//! Engine tests on archives made here (never the user's files). Fixtures live in fm/tests/archives/.
use super::*;

fn fx(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/archives").join(rel)
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("fm-arch-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn detect_by_bytes() {
    let cases = [
        ("zip/store.zip", Some(Format::Zip)),
        // the first disk of a split zip starts with the spanning signature
        ("zip/span3.z01", Some(Format::Zip)),
        // later parts and the closing .zip: the first volume decides
        ("zip/span3.z02", Some(Format::Zip)),
        ("zip/span3.zip", Some(Format::Zip)),
        ("zip/bytes.zip.002", Some(Format::Zip)),
        ("tar/plain.tar", Some(Format::Tar)),
        ("tar/t.tgz", Some(Format::Tar)),
        ("tar/t.tzst", Some(Format::Tar)),
        ("tar/gz_named.bin", Some(Format::Tar)),
        ("single/note.txt.gz", Some(Format::Single)),
        ("single/note.txt.lz4", Some(Format::Single)),
        ("iso/joliet.iso", Some(Format::Iso)),
        ("iso/rockridge.iso", Some(Format::Iso)),
        ("cab/mszip.cab", Some(Format::Cab)),
    ];
    for (f, want) in cases {
        assert_eq!(detect(&fx(f)), want, "{f}");
    }
    // not archives: text, an empty file, a missing file
    let d = tmp("detect");
    std::fs::write(d.join("note.txt"), "just text, not an archive").unwrap();
    std::fs::write(d.join("empty.zip"), "").unwrap();
    std::fs::write(d.join("report.2024"), "numbers in the extension").unwrap();
    assert_eq!(detect(&d.join("note.txt")), None);
    assert_eq!(detect(&d.join("empty.zip")), None);
    assert_eq!(detect(&d.join("missing.zip")), None);
    assert_eq!(detect(&d.join("report.2024")), None);
    assert!(matches!(list(&d.join("note.txt"), &Opts::default()), Err(Error::Unsupported(_))));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn norm_forms() {
    assert_eq!(norm("a/b"), "a/b");
    assert_eq!(norm("/a//b/"), "a/b");
    assert_eq!(norm("./a/./b"), "a/b");
    assert_eq!(norm("a\\b\\c.txt"), "a/b/c.txt");
    assert_eq!(norm(""), "");
    assert_eq!(norm("/"), "");
    // `..` stays for safe_join to drop
    assert_eq!(norm("a/../b"), "a/../b");
}

#[test]
fn pick_rules() {
    let all = Pick::all();
    assert!(all.wants("x/y.txt"));
    assert_eq!(all.rel("x/y.txt").as_deref(), Some("x/y.txt"));
    let sel = vec!["docs".to_string(), "a.txt".to_string()];
    let p = Pick::new(Some(&sel), "");
    assert!(p.wants("docs") && p.wants("docs/in/deep.txt") && p.wants("a.txt"));
    // a real folder boundary, not a shared prefix
    assert!(!p.wants("docs2/x.txt") && !p.wants("a.txt.bak"));
    // strip: write from the browsed folder down
    let sel = vec!["top/sub".to_string()];
    let p = Pick::new(Some(&sel), "top/");
    assert!(p.wants("top/sub/f.txt"));
    assert!(!p.wants("other/sub/f.txt"));
    assert_eq!(p.rel("top/sub/f.txt").as_deref(), Some("sub/f.txt"));
    assert_eq!(p.rel("top"), None);
    // Windows-style separators in the selection
    let sel = vec!["top\\sub".to_string()];
    assert!(Pick::new(Some(&sel), "").wants("top/sub/x"));
}

#[test]
fn safe_join_stays_inside() {
    let dest = Path::new("C:\\out");
    let mut ren = vec![];
    assert_eq!(safe_join(dest, "a/b.txt", &mut ren), Some(PathBuf::from("C:\\out\\a\\b.txt")));
    assert!(ren.is_empty());
    assert_eq!(safe_join(dest, "../../evil.txt", &mut ren), Some(PathBuf::from("C:\\out\\evil.txt")));
    assert_eq!(safe_join(dest, "C:/Windows/x.dll", &mut ren), Some(PathBuf::from("C:\\out\\Windows\\x.dll")));
    assert_eq!(safe_join(dest, "/etc/passwd", &mut ren), Some(PathBuf::from("C:\\out\\etc\\passwd")));
    assert_eq!(safe_join(dest, "a\\..\\..\\b", &mut ren), Some(PathBuf::from("C:\\out\\a\\b")));
    assert_eq!(safe_join(dest, "CON.txt", &mut ren), Some(PathBuf::from("C:\\out\\CON_.txt")));
    assert_eq!(safe_join(dest, "x/aux", &mut ren), Some(PathBuf::from("C:\\out\\x\\aux_")));
    assert_eq!(safe_join(dest, "what?.txt", &mut ren), Some(PathBuf::from("C:\\out\\what_.txt")));
    assert_eq!(safe_join(dest, "..", &mut ren), None);
    assert_eq!(safe_join(dest, "", &mut ren), None);
    // every change is reported
    assert!(ren.iter().any(|(a, b)| a == "CON.txt" && b == "CON_.txt"), "{ren:?}");
    assert!(ren.iter().any(|(a, _)| a == "../../evil.txt"));
}

#[test]
fn windows_safe_names() {
    assert_eq!(names::windows_safe("prn.tar.gz"), "prn_.tar.gz");
    assert_eq!(names::windows_safe("nul"), "nul_");
    assert_eq!(names::windows_safe("COM¹.txt"), "COM¹_.txt");
    assert_eq!(names::windows_safe("conin$"), "conin$_");
    assert_eq!(names::windows_safe("dots..."), "dots..._");
    assert_eq!(names::windows_safe("ok name.txt"), "ok name.txt");
    assert_eq!(names::windows_safe("a\u{1}b"), "a_b");
}

#[test]
fn hostile_zip_names_stay_inside() {
    let d = tmp("hostile");
    let inner = d.join("t");
    let r = extract(&fx("zip/hostile.zip"), &inner, None, "", &Opts::default()).unwrap();
    assert_eq!(r.written, 6, "{r:?}");
    assert!(r.failed.is_empty());
    for n in ["evil.txt", "abs.txt", "root.txt", "CON_.txt", "a_b_.txt", "trail. _"] {
        assert!(inner.join(n).exists(), "{n}: {:?}", std::fs::read_dir(&inner).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>());
    }
    // nothing next to the target folder
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn whole_engine_round_trip() {
    // create through the engine's front door, then list and extract with a selection and a strip
    let src = tmp("rt-src");
    std::fs::create_dir_all(src.join("کار/docs")).unwrap();
    std::fs::write(src.join("کار/docs/one.txt"), "one").unwrap();
    std::fs::write(src.join("کار/two.txt"), "two").unwrap();
    for fmt in [CreateFormat::Zip, CreateFormat::TarGz, CreateFormat::TarZst] {
        let out = std::env::temp_dir().join(format!("fm-arch-rt-{}.{}", std::process::id(), fmt.ext()));
        let _ = std::fs::remove_file(&out);
        let co = CreateOpts { format: fmt, level: 5, password: None, encrypt_names: false };
        create(&[src.join("کار")], &out, &co, &Opts::default()).unwrap();
        // refuses to overwrite
        assert!(create(&[src.join("کار")], &out, &co, &Opts::default()).is_err());
        let l = list(&out, &Opts::default()).unwrap();
        assert!(l.entries.iter().any(|e| e.path == "کار/docs/one.txt"), "{fmt:?}");
        let d = tmp("rt-dst");
        let sel = vec!["کار/docs".to_string()];
        let r = extract(&out, &d, Some(&sel), "کار", &Opts::default()).unwrap();
        assert_eq!(r.written, 1, "{fmt:?}");
        assert_eq!(std::fs::read_to_string(d.join("docs/one.txt")).unwrap(), "one");
        assert!(!d.join("two.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&out);
    }
    let _ = std::fs::remove_dir_all(&src);
}

/* ── 50-part sets (Sajjad, 2026-12-05: game files split into ~50 parts; Extract on any part extracts the set) ── */

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rfe-50-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn payload() -> Vec<(String, Vec<u8>)> {
    let mut v = vec![];
    for i in 0..5u32 {
        let data: Vec<u8> = (0..3000u32).map(|k| ((k * 7 + i * 13) % 251) as u8).collect();
        v.push((format!("level{i}/data{i}.bin"), data));
    }
    v
}

/// A spanned zip (Info-ZIP style: stem.z01 .. stem.zip, offsets per disk), stored items, cut every `size` bytes.
fn spanned_zip(dir: &Path, stem: &str, items: &[(String, Vec<u8>)], size: usize) -> Vec<PathBuf> {
    let crc = |d: &[u8]| {
        let mut h = flate2::Crc::new();
        h.update(d);
        h.sum()
    };
    let mut body: Vec<u8> = b"PK\x07\x08".to_vec();
    let mut recs = vec![];
    for (name, data) in items {
        let off = body.len();
        let c = crc(data);
        body.extend_from_slice(&0x04034B50u32.to_le_bytes());
        for v in [20u16, 0, 0, 0x5000, 0x50B1] {
            body.extend_from_slice(&v.to_le_bytes());
        }
        body.extend_from_slice(&c.to_le_bytes());
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&(name.len() as u16).to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(name.as_bytes());
        body.extend_from_slice(data);
        recs.push((name.clone(), c, data.len() as u32, off));
    }
    let cd_abs = body.len();
    for (name, c, n, off) in &recs {
        let (disk, rel) = (off / size, off % size);
        body.extend_from_slice(&0x02014B50u32.to_le_bytes());
        for v in [20u16, 20, 0, 0, 0x5000, 0x50B1] {
            body.extend_from_slice(&v.to_le_bytes());
        }
        body.extend_from_slice(&c.to_le_bytes());
        body.extend_from_slice(&n.to_le_bytes());
        body.extend_from_slice(&n.to_le_bytes());
        body.extend_from_slice(&(name.len() as u16).to_le_bytes());
        for v in [0u16, 0, disk as u16, 0] {
            body.extend_from_slice(&v.to_le_bytes());
        }
        body.extend_from_slice(&0x20u32.to_le_bytes());
        body.extend_from_slice(&(rel as u32).to_le_bytes());
        body.extend_from_slice(name.as_bytes());
    }
    let cd_size = body.len() - cd_abs;
    let last = body.len() / size;
    body.extend_from_slice(&0x06054B50u32.to_le_bytes());
    for v in [last as u16, (cd_abs / size) as u16, recs.len() as u16, recs.len() as u16] {
        body.extend_from_slice(&v.to_le_bytes());
    }
    body.extend_from_slice(&(cd_size as u32).to_le_bytes());
    body.extend_from_slice(&((cd_abs % size) as u32).to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    let mut parts: Vec<Vec<u8>> = body.chunks(size).map(|c| c.to_vec()).collect();
    while parts.len() > last + 1 {
        let tail = parts.pop().unwrap();
        parts.last_mut().unwrap().extend_from_slice(&tail);
    }
    let n = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let f = if i + 1 == n { dir.join(format!("{stem}.zip")) } else { dir.join(format!("{stem}.z{:02}", i + 1)) };
            std::fs::write(&f, p).unwrap();
            f
        })
        .collect()
}

fn check_all(out: &Path, items: &[(String, Vec<u8>)]) {
    for (name, data) in items {
        assert_eq!(&std::fs::read(out.join(name)).unwrap_or_default(), data, "{name}");
    }
}

#[test]
fn fifty_part_spanned_zip_from_any_part() {
    let d = tmp_dir("span");
    let items = payload();
    let parts = spanned_zip(&d, "game", &items, 310);
    assert!(parts.len() >= 50, "only {} parts", parts.len());
    // Extract started from a middle part extracts the whole set
    let start = &parts[22];
    let l = list(start, &Opts::default()).unwrap();
    assert_eq!(l.volumes.len(), parts.len());
    assert_eq!(l.entries.iter().filter(|e| !e.is_dir).count(), items.len());
    let out = d.join("out");
    let r = extract(start, &out, None, "", &Opts::default()).unwrap();
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    check_all(&out, &items);
    // a missing middle part is named
    std::fs::remove_file(&parts[16]).unwrap();
    let e = extract(&parts[0], &d.join("out2"), None, "", &Opts::default()).unwrap_err();
    assert_eq!(e, Error::MissingVolume("game.z17".into()));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn fifty_part_byte_split_zip_from_any_part() {
    let d = tmp_dir("bytes");
    let items = payload();
    let src = d.join("src");
    for (name, data) in &items {
        let f = src.join(name);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, data).unwrap();
    }
    let srcs: Vec<PathBuf> = std::fs::read_dir(&src).unwrap().map(|e| e.unwrap().path()).collect();
    let zip = d.join("game.zip");
    create(&srcs, &zip, &CreateOpts { format: CreateFormat::Zip, level: 0, password: None, encrypt_names: false }, &Opts::default()).unwrap();
    let size = std::fs::metadata(&zip).unwrap().len() / 50 + 1;
    let parts = crate::zip::split_into_volumes(&zip, size).unwrap();
    assert_eq!(parts.len(), 50);
    let start = &parts[36];
    let out = d.join("out");
    let r = extract(start, &out, None, "", &Opts::default()).unwrap();
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    check_all(&out, &items);
    std::fs::remove_file(&parts[19]).unwrap();
    let e = extract(&parts[0], &d.join("out2"), None, "", &Opts::default()).unwrap_err();
    assert_eq!(e, Error::MissingVolume("game.zip.020".into()));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_cut_part_is_named() {
    let d = tmp_dir("cut");
    let items = payload();
    let parts = spanned_zip(&d, "game", &items, 310);
    // a middle part cut short: the error or the failed items say which part
    let p = &parts[29];
    let bytes = std::fs::read(p).unwrap();
    std::fs::write(p, &bytes[..bytes.len() / 2]).unwrap();
    let msg = match extract(&parts[0], &d.join("out"), None, "", &Opts::default()) {
        Ok(r) => r.failed.iter().map(|(a, b)| format!("{a}: {b}")).collect::<Vec<_>>().join("\n"),
        Err(e) => e.to_string(),
    };
    assert!(msg.contains("game.z30"), "{msg}");
    let _ = std::fs::remove_dir_all(&d);
}
