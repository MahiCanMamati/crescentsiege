//! FAM-051 (Q-2246): the familiar bar's start layout and dock, the sides each layout docks to, and turning with the
//! hotkey bar.

use super::*;

const BAR: &str = "familiar_bar";
const HOTKEYS: &str = "hotkeys";
const STATE: &str = "state.windows";
const COMPANIONS: &str = "profile/ui/companions.toml";

/// A world with a summoned familiar, `bar` added to the `[fam.bar]` profile table and `initial` as the saved
/// `state.windows` value.
fn session(dir: &std::path::Path, bar: &str, initial: Option<&str>) -> (FrontRuntime, FrameLoop) {
    session_with(dir, bar, initial, |_| {})
}

fn session_with(
    dir: &std::path::Path,
    bar: &str,
    initial: Option<&str>,
    edit: impl FnOnce(&mut cs_profile::MemorySource),
) -> (FrontRuntime, FrameLoop) {
    let mut source = cs_testdata::hud::fidelity_source().unwrap();
    let manifest = String::from_utf8(source.read(cs_profile::MANIFEST_ID, 16384).unwrap()).unwrap();
    source.insert(
        cs_profile::MANIFEST_ID,
        manifest.replace("'skills'", "'skills','companions_ui'"),
    );
    fixture::layouts(&mut source, true);
    let companions = String::from_utf8(source.read(COMPANIONS, 16384).unwrap()).unwrap();
    source.insert(COMPANIONS, format!("{companions}\n[fam.bar]\n{bar}\n"));
    edit(&mut source);
    let trigger = ClientMessage::Emote { action: 90 };
    let script = WorldScript::new(OWN).on_send(trigger.clone(), [(0, info(PET, "Tern", None))]);
    let (mut front, mut clock, _) = prepare_movement_session(stub(script, ""), &source, "0.05", |_| {});
    let mut store =
        cs_client::settings::store::SettingsStore::open(dir, &front.content.profile, true).unwrap();
    store.login_ok(1).unwrap();
    store.select_character(1, 42).unwrap();
    store.wait_for_worker().unwrap();
    if let Some(initial) = initial {
        store
            .commit(STATE, toml::Value::Table(initial.parse().unwrap()))
            .unwrap();
    }
    front.install_settings_store(store);
    enter_stub_world(&mut front, &mut clock);
    front.send_world(trigger).unwrap();
    clock.run(&mut front);
    clock.run(&mut front);
    assert!(window(&front, BAR).visible());
    (front, clock)
}

fn shown(front: &FrontRuntime) -> usize {
    let mut shown = (0..2).filter(|index| !node(front, BAR, &format!("group_layout_{index}")).hidden);
    let first = shown.next().unwrap();
    assert_eq!(shown.next(), None, "exactly one familiar bar layout is shown");
    first
}

/// Whether the bar touches the hotkey bar at `side`, left edges level above and below, top edges level left and
/// right.
fn touches(front: &FrontRuntime, side: &str) -> bool {
    let [l, t, r, b] = window(front, HOTKEYS).rect();
    let [bl, bt, br, bb] = window(front, BAR).rect();
    match side {
        "above" => [bl, bb] == [l, t],
        "below" => [bl, bt] == [l, b],
        "left" => [br, bt] == [l, t],
        "right" => [bl, bt] == [r, t],
        _ => unreachable!("{side}"),
    }
}

fn saved(front: &FrontRuntime) -> Option<toml::Table> {
    front
        .current_setting(STATE)
        .and_then(|value| value.get(BAR))
        .and_then(toml::Value::as_table)
        .cloned()
}

fn saved_dock(front: &FrontRuntime) -> Option<String> {
    saved(front)?
        .get("dock")?
        .get("side")?
        .as_str()
        .map(str::to_owned)
}

/// Moves the hotkey bar so a docked familiar bar must follow it.
fn move_hotkeys(front: &mut FrontRuntime, clock: &mut FrameLoop) {
    let [l, t, _, _] = window(front, HOTKEYS).rect();
    drag_window(front, clock, HOTKEYS, [l + 40, t - 60]);
    assert_eq!(window(front, HOTKEYS).rect()[..2], [l + 40, t - 60]);
}

/// Presses the hotkey bar's layout button (SKC-036).
fn switch_hotkeys(front: &mut FrontRuntime, clock: &mut FrameLoop) {
    let group = if node(front, HOTKEYS, "landscape").hidden {
        "portrait"
    } else {
        "landscape"
    };
    let button = format!("{group}/btn_change");
    // The pointer reaches the button before pressing it, as a real one does.
    hover(front, clock, centre(node(front, HOTKEYS, &button).rect));
    pointer(front, clock, HOTKEYS, &button, &button);
    clock.run(front);
    clock.run(front);
    assert!(
        node(front, HOTKEYS, group).hidden,
        "the hotkey bar changed its layout"
    );
}

#[test]
fn q2246_no_saved_row_starts_in_start_layout_docked_at_start_dock() {
    for side in ["above", "below", "left", "right"] {
        let dir = tempfile::tempdir().unwrap();
        let (mut front, mut clock) = session(
            dir.path(),
            &format!("start_layout = 1\nstart_dock = '{side}'"),
            None,
        );
        assert_eq!(shown(&front), 1, "{side}");
        assert!(touches(&front, side), "{side}");
        assert_eq!(saved(&front), None, "the start writes no row");
        move_hotkeys(&mut front, &mut clock);
        assert!(
            touches(&front, side),
            "{side}: the started dock follows the hotkey bar"
        );
    }
}

#[test]
fn q2246_saved_position_without_dock_stays_undocked() {
    let dir = tempfile::tempdir().unwrap();
    let (mut front, mut clock) = session(
        dir.path(),
        "start_layout = 1\nstart_dock = 'above'",
        Some("familiar_bar = { x = 200, y = 400 }"),
    );
    assert_eq!(window(&front, BAR).rect()[..2], [200, 400]);
    assert_eq!(
        shown(&front),
        1,
        "without a saved layout the start layout applies"
    );
    move_hotkeys(&mut front, &mut clock);
    assert_eq!(window(&front, BAR).rect()[..2], [200, 400]);
    drop(front);

    // Only `y` saved: still no start dock.
    let dir = tempfile::tempdir().unwrap();
    let (front, _) = session(
        dir.path(),
        "start_dock = 'above'",
        Some("familiar_bar = { y = 400 }"),
    );
    assert_eq!(window(&front, BAR).rect()[..2], [260, 400]);
    assert!(!touches(&front, "above"));
    drop(front);

    // A row with a layout but neither a dock nor a position starts docked.
    let dir = tempfile::tempdir().unwrap();
    let (front, _) = session(
        dir.path(),
        "start_dock = 'right'",
        Some("familiar_bar = { layout = 1 }"),
    );
    assert_eq!(shown(&front), 1);
    assert!(touches(&front, "right"));
}

#[test]
fn q2246_saved_layout_wins_over_start_layout() {
    let dir = tempfile::tempdir().unwrap();
    let (front, _) = session(
        dir.path(),
        "start_layout = 1\nstart_dock = 'above'",
        Some("familiar_bar = { layout = 0, dock = { to = 'hotkey_bar', side = 'below' } }"),
    );
    assert_eq!(shown(&front), 0);
    assert!(touches(&front, "below"), "a saved dock wins over the start dock");
}

#[test]
fn q2246_layout_sides_limit_drag_docking_and_the_layout_button() {
    let dir = tempfile::tempdir().unwrap();
    let (mut front, mut clock) = session(
        dir.path(),
        "layout_sides = [['left', 'right'], ['above', 'below']]",
        None,
    );
    assert_eq!(shown(&front), 0);
    let [l, t, r, _] = window(&front, HOTKEYS).rect();
    let [_, y, _, b] = window(&front, BAR).rect();
    // Layout 0 doesn't list `above`: a drag within the snap distance of the top edge stays free.
    let near_top = [l + 6, t - (b - y) - 5];
    drag_window(&mut front, &mut clock, BAR, near_top);
    assert_eq!(window(&front, BAR).rect()[..2], near_top);
    let free = saved(&front).unwrap();
    assert_eq!(free.get("dock"), None);
    assert_eq!(
        free.get("x").and_then(toml::Value::as_integer),
        Some(near_top[0].into())
    );

    drag_window(&mut front, &mut clock, BAR, [r + 4, t + 3]);
    assert!(touches(&front, "right"));
    assert_eq!(saved_dock(&front).as_deref(), Some("right"));

    // Docked right, the layout button does nothing: layout 1 doesn't list `right`.
    let button = "group_layout_0/btn_layout";
    pointer(&mut front, &mut clock, BAR, button, button);
    clock.run(&mut front);
    assert_eq!(shown(&front), 0);
    assert!(touches(&front, "right"));
    assert_eq!(
        saved(&front)
            .unwrap()
            .get("layout")
            .and_then(toml::Value::as_integer),
        Some(0)
    );

    // Undocked, it switches.
    drag_window(&mut front, &mut clock, BAR, [200, 400]);
    assert_eq!(saved_dock(&front), None);
    pointer(&mut front, &mut clock, BAR, button, button);
    clock.run(&mut front);
    assert_eq!(shown(&front), 1);

    // Layout 1 lists `above`.
    let [l, t, _, _] = window(&front, HOTKEYS).rect();
    let [_, y, _, b] = window(&front, BAR).rect();
    drag_window(&mut front, &mut clock, BAR, [l + 6, t - (b - y) - 5]);
    assert!(touches(&front, "above"));
    assert_eq!(saved_dock(&front).as_deref(), Some("above"));
}

#[test]
fn q2246_turn_with_hotkeys_turns_a_docked_bar() {
    let dir = tempfile::tempdir().unwrap();
    let (mut front, mut clock) = session(
        dir.path(),
        "start_layout = 1\nstart_dock = 'above'\nturn_with_hotkeys = true",
        None,
    );
    assert_eq!(shown(&front), 1);
    assert!(touches(&front, "above"));
    switch_hotkeys(&mut front, &mut clock);
    assert_eq!(shown(&front), 0);
    assert!(touches(&front, "right"));
    let row = saved(&front).unwrap();
    assert_eq!(row.get("layout").and_then(toml::Value::as_integer), Some(0));
    assert_eq!(saved_dock(&front).as_deref(), Some("right"));
    switch_hotkeys(&mut front, &mut clock);
    assert_eq!(shown(&front), 1);
    assert!(touches(&front, "above"));
    assert_eq!(saved_dock(&front).as_deref(), Some("above"));

    // Undocked, nothing turns.
    drag_window(&mut front, &mut clock, BAR, [200, 400]);
    switch_hotkeys(&mut front, &mut clock);
    assert_eq!(shown(&front), 1);
    assert_eq!(window(&front, BAR).rect()[..2], [200, 400]);
    assert_eq!(saved_dock(&front), None);
    drop(front);

    let dir = tempfile::tempdir().unwrap();
    let (mut front, mut clock) = session(
        dir.path(),
        "start_layout = 1\nstart_dock = 'below'\nturn_with_hotkeys = true",
        None,
    );
    assert!(touches(&front, "below"));
    switch_hotkeys(&mut front, &mut clock);
    assert_eq!(shown(&front), 0);
    assert!(touches(&front, "left"));
    assert_eq!(saved_dock(&front).as_deref(), Some("left"));
    switch_hotkeys(&mut front, &mut clock);
    assert_eq!(shown(&front), 1);
    assert!(touches(&front, "below"));
    assert_eq!(saved_dock(&front).as_deref(), Some("below"));
    drop(front);

    // Without the key the bar keeps its layout and side.
    let dir = tempfile::tempdir().unwrap();
    let (mut front, mut clock) = session(dir.path(), "start_layout = 1\nstart_dock = 'above'", None);
    switch_hotkeys(&mut front, &mut clock);
    assert_eq!(shown(&front), 1);
    assert!(touches(&front, "above"));
    assert_eq!(saved(&front), None);
}

#[test]
fn q2246_defaults_keep_an_undocked_start_and_every_side() {
    let dir = tempfile::tempdir().unwrap();
    let (mut front, mut clock) = session(dir.path(), "", None);
    assert_eq!(shown(&front), 0);
    assert_eq!(window(&front, BAR).rect()[..2], [260, 510]);
    move_hotkeys(&mut front, &mut clock);
    assert_eq!(window(&front, BAR).rect()[..2], [260, 510]);
    assert_eq!(saved(&front), None);

    // Every side docks, and a docked bar's layout button switches.
    let [l, t, r, b] = window(&front, HOTKEYS).rect();
    let [x, y, w, h] = window(&front, BAR).rect();
    let [width, height] = [w - x, h - y];
    for (side, point) in [
        ("left", [l - width - 4, t + 3]),
        ("below", [l + 6, b + 5]),
        ("right", [r + 4, t + 3]),
        ("above", [l + 6, t - height - 5]),
    ] {
        drag_window(&mut front, &mut clock, BAR, point);
        assert!(touches(&front, side), "{side}");
        assert_eq!(saved_dock(&front).as_deref(), Some(side));
    }
    let button = "group_layout_0/btn_layout";
    pointer(&mut front, &mut clock, BAR, button, button);
    clock.run(&mut front);
    assert_eq!(shown(&front), 1);
    assert!(touches(&front, "above"));

    // The hotkey bar's layout change doesn't turn the bar.
    switch_hotkeys(&mut front, &mut clock);
    assert_eq!(shown(&front), 1);
    assert!(touches(&front, "above"));
    assert_eq!(saved_dock(&front).as_deref(), Some("above"));
}

#[test]
fn q2246_docking_places_the_shown_layout_group() {
    const ASSET: &str = "ui/test-familiar_bar.cslayout";
    // Layout 1 is narrower than the bar window and starts 100 px into it.
    let narrow = |source: &mut cs_profile::MemorySource| {
        let document = String::from_utf8(source.read(ASSET, 1 << 20).unwrap()).unwrap();
        let from = "id='group_layout_1'\nrect=[0, 0, 245, 45]";
        assert!(document.contains(from));
        source.insert(
            ASSET,
            document.replace(from, "id='group_layout_1'\nrect=[100, 0, 220, 45]"),
        );
    };
    for side in ["above", "left"] {
        let dir = tempfile::tempdir().unwrap();
        let (front, _) = session_with(
            dir.path(),
            &format!("start_layout = 1\nstart_dock = '{side}'"),
            None,
            narrow,
        );
        assert_eq!(shown(&front), 1);
        let [l, t, _, _] = window(&front, HOTKEYS).rect();
        let [gl, gt, gr, gb] = node(&front, BAR, "group_layout_1").rect;
        assert_eq!(gr - gl, 120);
        match side {
            "above" => assert_eq!([gl, gb], [l, t]),
            _ => assert_eq!([gr, gt], [l, t]),
        }
    }
}
