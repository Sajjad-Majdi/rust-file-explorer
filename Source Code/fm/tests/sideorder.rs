//! The sidebar order on disk: saved in fm.json beside the other settings, read back after a restart, and the keys of
//! an unpinned folder or a removed library dropped (they come back at the end). A private data dir, never the real one.
use fmcore::sideorder::{self, SideOrder};
use serde_json::json;
use std::sync::Once;

static INIT: Once = Once::new();

fn setup() -> std::path::PathBuf {
    let data = std::env::temp_dir().join(format!("wfm-test-sideorder-{}", std::process::id()));
    INIT.call_once(|| {
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        // SAFETY: set once, before any test reads it (every test calls setup() first).
        unsafe { std::env::set_var("WFM_DATA_DIR", &data) };
    });
    data
}

fn v(s: &[&str]) -> Vec<String> {
    s.iter().map(|x| x.to_string()).collect()
}

/// One test: the steps share fm.json and must not run in parallel.
#[test]
fn order_on_disk() {
    let data = setup();

    // saved next to the other settings, which stay as they are
    let mut cfg = fmcore::pins::config();
    cfg["ui"] = json!({"theme": 2});
    fmcore::pins::save_config(&cfg).unwrap();
    let mut o = SideOrder::load();
    assert_eq!(o, SideOrder::default());
    o.move_group(&["drives", "libraries", "pinned"], 1, 0);
    let drives = v(&["C:", "D:", "E:", "F:"]);
    o.move_item("drives", &drives, 2, 0);
    o.save().unwrap();
    let back = SideOrder::load();
    assert_eq!(back.group_order(), vec!["libraries", "drives", "pinned", "recent", "frequent"]);
    assert_eq!(back.drives, v(&["E:", "C:", "D:", "F:"]));
    assert_eq!(fmcore::pins::config()["ui"]["theme"], 2);

    // after a restart with D: unplugged and G: new: D: is skipped, G: at the end; D: back later in its place
    let now = v(&["C:", "E:", "F:", "G:"]);
    let shown: Vec<String> = sideorder::arrange(&back.drives, &now).into_iter().map(|i| now[i].clone()).collect();
    assert_eq!(shown, v(&["E:", "C:", "F:", "G:"]));
    let mut o = back.clone();
    o.move_item("drives", &shown, 3, 0);
    o.save().unwrap();
    let all = v(&["C:", "D:", "E:", "F:", "G:"]);
    let saved = SideOrder::load();
    let shown: Vec<String> = sideorder::arrange(&saved.drives, &all).into_iter().map(|i| all[i].clone()).collect();
    assert_eq!(shown, v(&["G:", "E:", "C:", "D:", "F:"]));

    // pins: an unpinned folder leaves the order, the built-in places keep theirs
    let a = data.join("PinA");
    let b = data.join("PinB");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    fmcore::pins::pin(&a, None).unwrap();
    fmcore::pins::pin(&b, None).unwrap();
    let (ka, kb) = (sideorder::path_key(&a.to_string_lossy()), sideorder::path_key(&b.to_string_lossy()));
    let mut o = SideOrder::load();
    let pinned = vec!["c:\\users\\x\\desktop".to_string(), "bin".to_string(), ka.clone(), kb.clone()];
    o.move_item("pinned", &pinned, 3, 0);
    o.save().unwrap();
    assert_eq!(SideOrder::load().pinned, vec![kb.clone(), "c:\\users\\x\\desktop".into(), "bin".into(), ka.clone()]);
    fmcore::pins::unpin(&b.to_string_lossy()).unwrap();
    assert_eq!(SideOrder::load().pinned, vec!["c:\\users\\x\\desktop".to_string(), "bin".into(), ka.clone()]);
    // pinned again: at the end, as a new one
    fmcore::pins::pin(&b, None).unwrap();
    let saved = SideOrder::load();
    let now = vec!["c:\\users\\x\\desktop".to_string(), "bin".to_string(), ka.clone(), kb.clone()];
    let shown: Vec<String> = sideorder::arrange(&saved.pinned, &now).into_iter().map(|i| now[i].clone()).collect();
    assert_eq!(shown.last(), Some(&kb));

    // libraries: a removed one leaves the order
    let mut o = SideOrder::load();
    o.move_item("libraries", &v(&["videos", "music", "pictures"]), 2, 0);
    o.save().unwrap();
    assert_eq!(SideOrder::load().libraries, v(&["pictures", "videos", "music"]));
    let libs: Vec<_> = fmcore::libraries::defaults().into_iter().filter(|l| l.id != "videos").collect();
    fmcore::libraries::save_all(&libs).unwrap();
    assert_eq!(SideOrder::load().libraries, v(&["pictures", "music"]));
    // the settings written by the other parts are still there
    assert_eq!(fmcore::pins::config()["ui"]["theme"], 2);
    assert_eq!(fmcore::pins::pins().len(), 2);

    let _ = std::fs::remove_dir_all(&data);
}
