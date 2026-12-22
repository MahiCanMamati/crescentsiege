//! TST-042A's front end: the first window a first start opens, and the login screen through to the character
//! screens with typed input.

use std::{fs, path::Path, time::Duration};

use cs_engine::assets::Result;
use cs_platform::{
    input::{CursorPosition, InputEvent, MouseButton, TextEvent},
    window::{DisplayCapabilities, MonitorInfo, PixelRect, PixelSize, VideoModeInfo, WindowMode},
};
use cs_profile::{
    Profile, ProfileSource, SourceError,
    engine::{engine_tables, profile_schema, settings::FILE as SETTINGS_FILE},
};
use cs_ui::controls::ControlState;
use serde::Serialize;
use serde_json::{Value as Json, json};
use toml::Value;

use super::{Live, Reading, click, click_role, tap};
use crate::{
    front::{Screen, ScreenAction, messages::WorldSummary},
    settings::{
        display::{Display, DisplayPlatform, DisplaySnapshot, Target},
        store::SettingsStore,
    },
};

const LOGIN: &str = "login";

/// The display values a first start asks for, and what the window opened at.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Opened {
    pub mode: &'static str,
    /// The window's size; a borderless window takes the monitor's.
    pub size: [u32; 2],
}

/// A desktop for the first start: one large monitor at scale 1 with the usual 32-bit modes, where every mode the
/// client asks for is carried out, so the window opens at what the client chose.
struct FirstStart {
    monitors: Vec<MonitorInfo>,
    size: PixelSize,
    opened: Vec<Opened>,
}

impl FirstStart {
    fn new() -> Self {
        let size = PixelSize::new(3840, 2160);
        let video_modes = [
            [640, 480],
            [800, 600],
            [1024, 768],
            [1280, 720],
            [1280, 1024],
            [1366, 768],
            [1600, 900],
            [1920, 1080],
            [2560, 1440],
            [3840, 2160],
        ]
        .map(|[width, height]| VideoModeInfo {
            size: PixelSize::new(width, height),
            bit_depth: 32,
            refresh_millihertz: 60_000,
        })
        .to_vec();
        Self {
            monitors: vec![MonitorInfo {
                name: Some("first-start".into()),
                position: (0, 0),
                size,
                work_area: Some(PixelRect {
                    x: 0,
                    y: 0,
                    width: size.width,
                    height: size.height - 72,
                }),
                scale_factor: 1.0,
                refresh_millihertz: Some(60_000),
                video_modes,
                primary: true,
                current: true,
            }],
            size: PixelSize::new(1280, 720),
            opened: Vec::new(),
        }
    }
}

impl DisplayPlatform for FirstStart {
    fn snapshot(&self) -> DisplaySnapshot {
        DisplaySnapshot {
            monitors: self.monitors.clone(),
            capabilities: DisplayCapabilities {
                exclusive_fullscreen: true,
            },
            window_size: self.size,
        }
    }

    fn apply(&mut self, target: &Target, _: Option<[i32; 2]>) -> bool {
        let (mode, size) = match &target.mode {
            WindowMode::Windowed { size } => ("windowed", size.unwrap_or(target.expected_size)),
            WindowMode::Borderless { .. } => ("borderless", target.expected_size),
            WindowMode::Exclusive { video_mode, .. } => ("fullscreen", video_mode.size),
        };
        self.size = target.expected_size;
        self.opened.push(Opened {
            mode,
            size: [size.width, size.height],
        });
        true
    }

    fn ready(&mut self, _: &Target, _: PixelSize) -> bool {
        true
    }

    fn position(&self) -> Option<[i32; 2]> {
        None
    }

    fn window_size(&self) -> PixelSize {
        self.size
    }

    fn window_visible(&self) -> bool {
        true
    }
}

/// The profile's own display defaults: the effective `video.window_mode` and `video.resolution` of its settings
/// schema (KOP-141's defaults over the engine's).
fn profile_display(profile: &Profile) -> Option<(String, [u32; 2])> {
    let schema = &profile.settings()?.schema;
    let default = |key: &str| schema.get(key).and_then(|setting| setting.default.clone());
    let mode = default("video.window_mode")?.as_str()?.to_owned();
    let size = match default("video.resolution")? {
        Value::Array(size) => match size.as_slice() {
            [width, height] => [
                u32::try_from(width.as_integer()?).ok()?,
                u32::try_from(height.as_integer()?).ok()?,
            ],
            _ => return None,
        },
        _ => return None,
    };
    Some((mode, size))
}

/// Whether the window opened as the profile asks: its mode, and its size unless borderless (which takes the
/// monitor's size).
fn opened_as_asked(expected: (&str, [u32; 2]), opened: &Opened) -> bool {
    expected.0 == opened.mode && (opened.mode == "borderless" || expected.1 == opened.size)
}

/// TST-042A's first window: with no settings file, the client's first start (SET-039: the window opens with the
/// schema's values, then moves once to the profile's display defaults) opens at the profile's `video.resolution` in
/// its `video.window_mode`. A package without `profile/ui/settings.toml` fails, naming it. Returns the reading and
/// the window size it opened at.
pub(super) fn first_window(
    source: &impl ProfileSource,
    profile: &Profile,
    dir: &Path,
) -> Result<(Reading, Option<[u32; 2]>)> {
    match source.read(SETTINGS_FILE, cs_profile::MAX_FILE_BYTES) {
        Ok(_) => {}
        Err(SourceError::NotFound(_)) => {
            return Ok((
                Reading::new(
                    false,
                    json!({"file": SETTINGS_FILE, "error": format!("the package has no {SETTINGS_FILE}")}),
                ),
                None,
            ));
        }
        Err(error) => return Err(format!("{SETTINGS_FILE}: {error}").into()),
    }
    let expected = profile_display(profile)
        .ok_or_else(|| format!("{SETTINGS_FILE} gives no video.window_mode and video.resolution"))?;
    let document = &profile
        .settings()
        .ok_or_else(|| format!("{SETTINGS_FILE} did not load"))?
        .document;
    // An empty settings folder: a first start with no settings file.
    let root = dir.join("first-window-settings");
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    fs::create_dir_all(&root)?;
    let fallback = Profile::defaults(&profile_schema()?, &engine_tables()?);
    let mut store = SettingsStore::open(&root, &fallback, true)?;
    let mut platform = FirstStart::new();
    // As the client's start-up: the window before the profile (ENG-130), then the profile's move (SET-039).
    let (mut display, notice) = Display::start(&mut store, None, &mut platform, Duration::ZERO)?;
    store.install_profile(profile);
    let moved = display.profile_loaded(&mut store, Some(document), &mut platform, Duration::from_secs(1));
    let settings_file = root.join("settings.toml").exists();
    store.quit();
    let opened = platform.opened.last().cloned();
    let passed = !settings_file
        && notice.is_none()
        && moved.is_none()
        && opened
            .as_ref()
            .is_some_and(|opened| opened_as_asked((&expected.0, expected.1), opened));
    let reading = Reading::new(
        passed,
        json!({
            "file": SETTINGS_FILE,
            "expected": {"window_mode": expected.0, "resolution": expected.1},
            "opened": opened,
            "modes_applied": platform.opened,
            "settings_file_written": settings_file,
            "notice": format!("{:?}", notice.or(moved)),
        }),
    );
    Ok((reading, opened.map(|opened| opened.size)))
}

/// One world-list row or world entry as shown: its name control's text, whether that control is shown, and (flat
/// list) how many gauge images it lights.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(super) struct Row {
    pub text: String,
    pub shown: bool,
    pub lit: usize,
}

/// The groups a world list shows, in slot order, each with its worlds' names, from the list the server sent: a
/// world's group is its name up to the profile's separator (the whole name without one), groups in order of first
/// appearance, at most `slots` (GST-055, GST-059).
pub(super) fn expected_groups(
    worlds: &[WorldSummary],
    separator: &str,
    slots: usize,
) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for world in worlds.iter().take(64) {
        let (group, name) = if separator.is_empty() {
            (world.name.as_str(), world.name.as_str())
        } else {
            world
                .name
                .split_once(separator)
                .unwrap_or((&world.name, &world.name))
        };
        if let Some((_, names)) = groups.iter_mut().find(|(name, _)| name == group) {
            names.push(name.to_owned());
        } else if groups.len() < slots {
            groups.push((group.to_owned(), vec![name.to_owned()]));
        }
    }
    groups
}

/// GST-055, GST-059: each used row's text control shows its group's name, which is not empty; an unused row shows
/// no name and lights no gauge image. Returns the problems found.
pub(super) fn check_rows(groups: &[(String, Vec<String>)], rows: &[Row]) -> Vec<String> {
    let mut problems = Vec::new();
    if groups.is_empty() {
        problems.push("the world list has no group".to_owned());
    }
    for (index, row) in rows.iter().enumerate() {
        let n = index + 1;
        match groups.get(index) {
            Some((name, _)) if name.trim().is_empty() => {
                problems.push(format!("row {n}: the group name is empty"));
            }
            Some((name, _)) if !row.shown => problems.push(format!("row {n}: {name:?} is hidden")),
            Some((name, _)) if row.text != *name => {
                problems.push(format!("row {n}: shows {:?}, expected {name:?}", row.text));
            }
            Some(_) => {}
            None if row.shown && !row.text.is_empty() => {
                problems.push(format!("row {n}: unused but shows {:?}", row.text));
            }
            None if row.lit > 0 => {
                problems.push(format!("row {n}: unused but lights {} gauge images", row.lit));
            }
            None => {}
        }
    }
    problems
}

/// GST-055 and GST-059: opening a group shows world entries only in a grouped list whose package has a `world_entry`
/// window; a flat list, or a grouped one without that window, has its worlds on the rows alone.
pub(super) fn shows_entries(flat: bool, entry_window: bool) -> bool {
    !flat && entry_window
}

/// GST-055: each world entry of the open group shows its world's name, which is not empty, in order.
pub(super) fn check_entries(worlds: &[String], entries: &[Row]) -> Vec<String> {
    let mut problems = Vec::new();
    if entries.len() != worlds.len() {
        problems.push(format!(
            "{} world entries shown for {} worlds",
            entries.len(),
            worlds.len()
        ));
    }
    for (index, (world, entry)) in worlds.iter().zip(entries).enumerate() {
        let n = index + 1;
        if world.trim().is_empty() {
            problems.push(format!("entry {n}: the world name is empty"));
        } else if !entry.shown || entry.text != *world {
            problems.push(format!(
                "entry {n}: shows {:?}{}, expected {world:?}",
                entry.text,
                if entry.shown { "" } else { " hidden" }
            ));
        }
    }
    problems
}

/// GST-052A: the rows a list-form world list shows, one per world in the list's order: each world's name after the
/// profile's separator (the whole name without one).
pub(super) fn expected_world_names(worlds: &[WorldSummary], separator: &str) -> Vec<String> {
    worlds
        .iter()
        .take(64)
        .map(|world| {
            if separator.is_empty() {
                world.name.clone()
            } else {
                world
                    .name
                    .split_once(separator)
                    .map_or(world.name.as_str(), |(_, name)| name)
                    .to_owned()
            }
        })
        .collect()
}

/// TST-042A, GST-052A: a list-form world list's rows hold the worlds' names in order, and none is empty. Returns the
/// problems found.
pub(super) fn check_list_rows(names: &[String], rows: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    if names.is_empty() {
        problems.push("the world list has no world".to_owned());
    }
    if rows.len() != names.len() {
        problems.push(format!(
            "the list shows {} rows for {} worlds",
            rows.len(),
            names.len()
        ));
    }
    for (index, (name, row)) in names.iter().zip(rows).enumerate() {
        let n = index + 1;
        if row.trim().is_empty() {
            problems.push(format!("row {n}: the world name is empty"));
        } else if row != name {
            problems.push(format!("row {n}: shows {row:?}, expected {name:?}"));
        }
    }
    problems
}

/// GST-052A: the list control the login's `world_list` role names, with its rect, rows and selected row; none when
/// the world list is not a list control.
fn world_list_control(
    live: &mut Live<'_>,
    window: cs_ui::windows::WindowId,
) -> Option<([i32; 4], Vec<String>, Option<usize>)> {
    let node = live.front.control(window, "world_list")?;
    let node = live.front.ui.windows.window(window)?.tree.node(node)?;
    let ControlState::List(list) = &node.control else {
        return None;
    };
    let rows = list.rows().iter().map(|row| row.text.clone()).collect();
    Some((node.rect, rows, list.selected()))
}

fn row(
    live: &mut Live<'_>,
    window: cs_ui::windows::WindowId,
    role: &str,
    gauges: Option<usize>,
) -> Option<Row> {
    let node = live.front.control(window, role)?;
    let lit = gauges.map_or(0, |n| {
        let gauges: Vec<_> = (1..=cs_formats::layout::MAX_NODES)
            .map_while(|m| live.front.control(window, &format!("group_gauge.{n}.{m}")))
            .collect();
        let tree = live.front.ui.windows.window(window).map(|window| &window.tree);
        gauges
            .into_iter()
            .filter(|&gauge| tree.is_some_and(|tree| tree.is_visible(gauge)))
            .count()
    });
    let tree = &live.front.ui.windows.window(window)?.tree;
    Some(Row {
        text: tree.node(node)?.text.clone().unwrap_or_default(),
        shown: tree.is_visible(node),
        lit,
    })
}

/// The rows `group_name.{n}` of the login window, scanned from 1 while they resolve.
fn rows(live: &mut Live<'_>, window: cs_ui::windows::WindowId, flat: bool) -> Vec<Row> {
    let max = live
        .front
        .content
        .profile
        .int("front.world_list.max_groups")
        .unwrap_or(20)
        .max(0) as usize;
    (1..=max)
        .map_while(|n| row(live, window, &format!("group_name.{n}"), flat.then_some(n)))
        .collect()
}

/// The open group's world entry windows, top to bottom.
fn entries(live: &mut Live<'_>) -> Vec<Row> {
    let mut ids: Vec<_> = live
        .front
        .ui
        .windows
        .visible()
        .filter(|(_, window)| window.name() == "world_entry")
        .map(|(id, window)| (window.rect()[1], id))
        .collect();
    ids.sort_by_key(|&(top, _)| top);
    ids.into_iter()
        .filter_map(|(_, id)| row(live, id, "name", None))
        .collect()
}

/// GST-059: the list is flat when the profile maps a `group_gauge.{n}.1` role.
fn flat(live: &Live<'_>, slots: usize) -> bool {
    (1..=slots).any(|n| {
        cs_profile::engine::front::screen_path(
            &live.front.content.profile,
            LOGIN,
            &format!("group_gauge.{n}.1"),
        )
        .is_some_and(|path| !path.is_empty())
    })
}

fn type_text(live: &mut Live<'_>, text: &str) -> Result<()> {
    live.front
        .queue_input(InputEvent::Text(TextEvent::Chars(text.to_owned())));
    live.step()
}

/// TST-042A's login to world: types the account and password into the login screen as a player would (click the ID
/// box, type, Tab, type, Enter); checks the world list's rows against the list the server sent; then selects the
/// first row and confirms, which reaches the character screens (nation selection first for an account without a
/// nation).
pub(super) fn login_to_world(live: &mut Live<'_>, account: &str, password: &str) -> Result<Reading> {
    live.until("startup", |front| {
        matches!(front.screen(), Screen::Splash | Screen::Login)
    })?;
    if live.front.screen() == Screen::Splash {
        live.front.queue_action(ScreenAction::SplashSkip);
    }
    live.until("login screen", |front| front.screen() == Screen::Login)?;
    click_role(live, LOGIN, "account")?;
    type_text(live, account)?;
    let typed = live
        .front
        .ui
        .windows
        .named_window(LOGIN)
        .and_then(|window| row(live, window, "account", None))
        .map(|row| row.text);
    tap(live, "Tab")?;
    type_text(live, password)?;
    tap(live, "Enter")?;
    live.until("world list", |front| !front.worlds().is_empty())?;
    // GST-054: Enter closes a notice the server's message shows before the list.
    for _ in 0..3 {
        let window = live
            .front
            .ui
            .windows
            .named_window(LOGIN)
            .ok_or("no login window")?;
        let list = live.front.control(window, "world_list");
        let shown = list.is_some_and(|list| {
            live.front
                .ui
                .windows
                .window(window)
                .is_some_and(|window| window.tree.is_visible(list))
        });
        if shown {
            break;
        }
        tap(live, "Enter")?;
    }
    live.step()?;
    let window = live
        .front
        .ui
        .windows
        .named_window(LOGIN)
        .ok_or("no login window")?;
    let sent = live.link.borrow().server_list.clone().unwrap_or_default();
    let separator = live
        .front
        .content
        .profile
        .str("front.world_list.separator")
        .unwrap_or_default()
        .to_owned();
    let max = live
        .front
        .content
        .profile
        .int("front.world_list.max_groups")
        .unwrap_or(20)
        .max(0) as usize;
    let mut problems = Vec::new();
    let form = if let Some((rect, rows, _)) = world_list_control(live, window) {
        // GST-052A: the list form's rows are the worlds' names; a click on the first row selects it.
        let names = expected_world_names(&sent, &separator);
        problems.extend(check_list_rows(&names, &rows));
        let [left, top, right, _] = rect;
        click(
            live,
            CursorPosition {
                x: f64::from(left) + f64::from(right.saturating_sub(left)) / 2.0,
                y: f64::from(top) + 2.0,
            },
            MouseButton::Left,
        )?;
        let selected = world_list_control(live, window).and_then(|(_, _, selected)| selected);
        if selected != Some(0) {
            problems.push(format!("a click on the first row left row {selected:?} selected"));
        }
        json!({
            "form": "list",
            "worlds_sent": names,
            "list_rows": rows,
            "selected_row": selected,
        })
    } else {
        let slots = (1..=max)
            .take_while(|n| live.front.control(window, &format!("group_name.{n}")).is_some())
            .count();
        let flat = flat(live, slots);
        let groups = expected_groups(&sent, &separator, slots);
        let shown_rows = rows(live, window, flat);
        problems.extend(check_rows(&groups, &shown_rows));
        if slots == 0 {
            problems.push("the login window has no group_name.1 row".into());
        }
        click_role(live, LOGIN, "group_name.1")?;
        let entry_window = live.front.ui.windows.registered("world_entry");
        let shown_entries = if !shows_entries(flat, entry_window) {
            Vec::new()
        } else {
            let worlds = groups.first().map_or(&[][..], |(_, worlds)| worlds);
            let shown = entries(live);
            problems.extend(check_entries(worlds, &shown));
            shown
        };
        json!({
            "form": "groups",
            "flat": flat,
            "groups_sent": groups.iter().map(|(name, worlds)| json!({"group": name, "worlds": worlds})).collect::<Vec<Json>>(),
            "rows": shown_rows,
            "entries": shown_entries,
            "entry_window": entry_window,
        })
    };
    if live.front.control(window, "connect").is_some() {
        click_role(live, LOGIN, "connect")?;
    } else {
        tap(live, "Enter")?;
    }
    let mut reached = None;
    for attempt in 0..2 {
        let result = live.until("the character screens after connecting", |front| {
            matches!(front.screen(), Screen::NationSelect | Screen::CharacterSelect)
        });
        match result {
            Ok(()) => {
                reached = Some(live.front.screen().name());
                break;
            }
            // GST-057: Enter with no world entry selected opens the group with its first world selected; a second
            // Enter connects.
            Err(_) if attempt == 0 && live.front.screen() == Screen::Login => tap(live, "Enter")?,
            Err(error) => problems.push(error.to_string()),
        }
    }
    if reached.is_none() && problems.is_empty() {
        problems.push("the character screens were not reached".into());
    }
    let mut measured = form;
    if let Some(fields) = measured.as_object_mut() {
        fields.insert("typed_account".into(), json!(typed));
        fields.insert("reached".into(), json!(reached));
        fields.insert("problems".into(), json!(problems));
    }
    Ok(Reading::new(problems.is_empty() && reached.is_some(), measured))
}

#[cfg(test)]
mod tests {
    use cs_profile::{MANIFEST_ID, MemorySource};

    use super::*;
    use crate::front::messages::{Population, WorldStatus};

    fn profile(source: &MemorySource) -> Profile {
        Profile::load(source, &profile_schema().unwrap(), &engine_tables().unwrap()).unwrap()
    }

    fn source(settings: Option<&str>) -> MemorySource {
        let source = MemorySource::new().with(
            MANIFEST_ID,
            "name = 'first-window'\nversion = '1.0.0'\nprofile_api = '3.0'",
        );
        match settings {
            Some(settings) => source.with(SETTINGS_FILE, settings),
            None => source,
        }
    }

    /// TST-042A: a package without `profile/ui/settings.toml` fails the first-window check, naming the file.
    #[test]
    fn tst_042a_first_window_fails_without_the_settings_document() -> Result<()> {
        let source = source(None);
        let dir = tempfile::tempdir()?;
        let (reading, size) = first_window(&source, &profile(&source), dir.path())?;
        assert!(!reading.passed);
        assert_eq!(size, None);
        assert_eq!(reading.measured["file"], SETTINGS_FILE);
        assert!(
            reading.measured["error"]
                .as_str()
                .is_some_and(|error| error.contains(SETTINGS_FILE))
        );
        Ok(())
    }

    /// TST-042A: with no settings file the first start opens at the profile's resolution in its window mode, through
    /// the client's own display start-up; a profile asking for another mode is reported at that mode.
    #[test]
    fn tst_042a_first_window_opens_at_the_profile_display_defaults() -> Result<()> {
        let source = source(Some(
            "[defaults]\n'video.window_mode' = 'windowed'\n'video.resolution' = [1024, 768]\n",
        ));
        let dir = tempfile::tempdir()?;
        let (reading, size) = first_window(&source, &profile(&source), dir.path())?;
        assert!(reading.passed, "{:#}", reading.measured);
        assert_eq!(size, Some([1024, 768]));
        assert_eq!(
            reading.measured["opened"],
            json!({"mode": "windowed", "size": [1024, 768]})
        );

        let source = source_with("fullscreen", [1600, 900]);
        let (reading, size) = first_window(&source, &profile(&source), dir.path())?;
        assert!(reading.passed, "{:#}", reading.measured);
        assert_eq!(size, Some([1600, 900]));
        assert_eq!(reading.measured["opened"]["mode"], "fullscreen");
        Ok(())
    }

    fn source_with(mode: &str, [width, height]: [u32; 2]) -> MemorySource {
        source(Some(&format!(
            "[defaults]\n'video.window_mode' = '{mode}'\n'video.resolution' = [{width}, {height}]\n"
        )))
    }

    #[test]
    fn tst_042a_first_window_judges_mode_and_size() {
        let windowed = Opened {
            mode: "windowed",
            size: [1024, 768],
        };
        assert!(opened_as_asked(("windowed", [1024, 768]), &windowed));
        assert!(!opened_as_asked(("windowed", [1280, 720]), &windowed));
        assert!(!opened_as_asked(("fullscreen", [1024, 768]), &windowed));
        let borderless = Opened {
            mode: "borderless",
            size: [3840, 2160],
        };
        assert!(opened_as_asked(("borderless", [1024, 768]), &borderless));
    }

    fn world(id: u16, name: &str) -> WorldSummary {
        WorldSummary {
            id,
            name: name.into(),
            population: Population::Low,
            status: WorldStatus::Open,
            characters: 0,
        }
    }

    fn shown(text: &str) -> Row {
        Row {
            text: text.into(),
            shown: true,
            lit: 0,
        }
    }

    #[test]
    fn tst_042a_world_list_groups_follow_the_separator() {
        let worlds = [
            world(1, "A|one"),
            world(2, "A|two"),
            world(3, "B|three"),
            world(4, "C|four"),
        ];
        assert_eq!(
            expected_groups(&worlds, "|", 2),
            [
                ("A".to_owned(), vec!["one".to_owned(), "two".to_owned()]),
                ("B".to_owned(), vec!["three".to_owned()]),
            ]
        );
        assert_eq!(
            expected_groups(&worlds[..1], "", 4),
            [("A|one".to_owned(), vec!["A|one".to_owned()])]
        );
    }

    /// TST-042A: each used row shows its group's name and unused rows show none; a blank name fails.
    #[test]
    fn tst_042a_world_list_rows_hold_their_names_and_a_blank_name_fails() {
        let groups = expected_groups(&[world(1, "First"), world(2, "Second")], "", 4);
        let unused = Row::default();
        let rows = [shown("First"), shown("Second"), unused.clone(), unused.clone()];
        assert_eq!(check_rows(&groups, &rows), Vec::<String>::new());

        let blank = expected_groups(&[world(1, "First"), world(2, " ")], "", 4);
        let problems = check_rows(
            &blank,
            &[shown("First"), shown(" "), unused.clone(), unused.clone()],
        );
        assert_eq!(problems, ["row 2: the group name is empty"]);

        let problems = check_rows(
            &groups,
            &[
                shown("First"),
                shown("Other"),
                shown("stale"),
                Row { lit: 3, ..unused },
            ],
        );
        assert_eq!(
            problems,
            [
                "row 2: shows \"Other\", expected \"Second\"",
                "row 3: unused but shows \"stale\"",
                "row 4: unused but lights 3 gauge images",
            ]
        );
        assert_eq!(check_rows(&[], &[]), ["the world list has no group"]);
    }

    #[test]
    fn tst_042a_world_entries_hold_their_world_names_and_a_blank_name_fails() {
        let worlds = ["one".to_owned(), "two".to_owned()];
        assert!(check_entries(&worlds, &[shown("one"), shown("two")]).is_empty());
        assert_eq!(
            check_entries(&["one".to_owned(), String::new()], &[shown("one"), shown("")]),
            ["entry 2: the world name is empty"]
        );
        assert_eq!(
            check_entries(&worlds, &[shown("one")]),
            ["1 world entries shown for 2 worlds"]
        );
    }

    /// TST-042A, GST-052A: a list-form world list's rows are the worlds' names after the separator, in the list's
    /// order; a row that differs, a missing row or an empty name fails.
    #[test]
    fn tst_042a_gst_052a_list_rows_hold_the_world_names_and_a_blank_name_fails() {
        let names = expected_world_names(&[world(1, "A|one"), world(2, "two"), world(3, "B|three")], "|");
        assert_eq!(names, ["one", "two", "three"]);
        assert_eq!(expected_world_names(&[world(1, "A|one")], ""), ["A|one"]);
        let rows = |texts: &[&str]| texts.iter().map(|&text| text.to_owned()).collect::<Vec<_>>();
        assert!(check_list_rows(&names, &rows(&["one", "two", "three"])).is_empty());
        assert_eq!(
            check_list_rows(&names, &rows(&["one", "three", "two"])),
            [
                "row 2: shows \"three\", expected \"two\"",
                "row 3: shows \"two\", expected \"three\"",
            ]
        );
        assert_eq!(
            check_list_rows(&names, &rows(&["one", "two"])),
            ["the list shows 2 rows for 3 worlds"]
        );
        let blank = expected_world_names(&[world(1, "one"), world(2, " ")], "");
        assert_eq!(
            check_list_rows(&blank, &rows(&["one", " "])),
            ["row 2: the world name is empty"]
        );
        assert_eq!(check_list_rows(&[], &[]), ["the world list has no world"]);
    }

    // TST-042A, GST-055/GST-059: only a grouped list whose package has a `world_entry` window shows entries, so only
    // that one is held to them; a grouped package without the window lists its worlds on the rows alone.
    #[test]
    fn tst_042a_world_entries_are_checked_only_where_the_package_has_them() {
        assert!(shows_entries(false, true));
        assert!(
            !shows_entries(false, false),
            "grouped without a world_entry window"
        );
        assert!(!shows_entries(true, true), "flat list");
        assert!(!shows_entries(true, false));
    }
}
