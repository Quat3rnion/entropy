//! Guards the tray-close explanation and the drag-area packing of both
//! native shells. The checks are source-level so they run on any host,
//! like `native_notification_boundary.rs`: the Windows shell is covered
//! where it cannot be executed, and the Linux shell is covered where the
//! GTK suite may not run.

/// The one note both shells must carry verbatim. A divergence fails the
/// parity assertions below.
const NOTE: &str =
    "Entropy keeps running in the tray. Open it from the tray icon, or choose Quit from its menu.";
const NOTE_DECL: &str = "const TRAY_CLOSE_NOTE: &str";

#[test]
fn both_shells_carry_the_same_close_note() {
    let (linux, windows) = (
        include_str!("../src/main.rs"),
        include_str!("../src/win.rs"),
    );
    for (name, source) in [("main.rs", linux), ("win.rs", windows)] {
        let (_, declaration) = source.split_once(NOTE_DECL).expect("tray note declaration");
        let (_, value) = declaration
            .trim_start()
            .split_once('=')
            .expect("tray note value");
        assert!(
            value.trim_start().starts_with(&format!("{NOTE:?};")),
            "{name} must declare the shared close note verbatim"
        );
    }
}

#[test]
fn only_the_tray_mode_hides_and_notifies_once_per_run() {
    let (linux, windows) = (
        include_str!("../src/main.rs"),
        include_str!("../src/win.rs"),
    );
    // The decision is an explicit matrix, not an inline condition.
    assert!(
        linux.contains("fn close_mode(local: bool, portals: bool) -> CloseMode"),
        "the Linux shell must decide the close mode in one place"
    );
    assert!(
        windows.contains("fn close_mode(local: bool) -> CloseMode"),
        "the Windows shell must decide the close mode in one place"
    );
    // The trayless (portal) and local modes exit: they never claim a tray.
    assert!(
        linux.contains("if local || portals {"),
        "the trayless fallback and the local mode must exit"
    );
    // Only the hide branch sends the note, once per run.
    for (name, source) in [("main.rs", linux), ("win.rs", windows)] {
        assert!(
            source.contains("explained.swap(true"),
            "{name} must explain the hide once per run"
        );
        assert!(
            source.contains("body(TRAY_CLOSE_NOTE)"),
            "{name} must send the note when it hides to the tray"
        );
    }
}

#[test]
fn linux_chrome_keeps_the_top_strip_for_the_panel() {
    let linux = include_str!("../src/main.rs");
    // The panel keeps the top of the window: its own title bar is the drag
    // area. The native chrome packs at the bottom and never covers it.
    assert!(
        linux.contains("content.pack_start(&view, true, true, 0);"),
        "the panel must pack first and keep the top strip"
    );
    for row in ["change", "banner", "controls"] {
        assert!(
            linux.contains(&format!("content.pack_end(&{row}")),
            "the {row} row must pack at the bottom"
        );
        assert!(
            !linux.contains(&format!("content.pack_start(&{row}")),
            "the {row} row must not cover the drag area"
        );
    }
}
