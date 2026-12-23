//! TST-042's world entry per nation: each nation with a creatable race starts a character created in step 1 on
//! character select and enters the world, by the select bar's start and by a click in the select scene's start
//! region (GST-101, GST-102, GST-104A).

use std::time::Instant;

use cs_engine::assets::Result;
use serde::Serialize;
use serde_json::{Value as Json, json};

use super::{Live, RATE, Reading, SELECT, click, click_role, input, motion, tap};
use crate::front::{Screen, ScreenAction};

/// The step's index in `STEPS`.
pub(super) const STEP: usize = 13;

const EXIT_MENU: &str = "exit_menu";

/// How a character is started on character select.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) enum Start {
    /// A click on the select bar's `start` control (GST-101).
    #[serde(rename = "start")]
    Control,
    /// Enter (GST-101), the start of a select window without a `start` control (GST-104A).
    #[serde(rename = "enter")]
    Enter,
    /// A left press at the centre of the select scene's `start_region` (GST-102).
    #[serde(rename = "start_region")]
    Region,
}

/// The starts of the nation at `position` among the nations with a creatable race (ascending nation id): the select
/// bar's usual start (`usual`: its `start` control where that resolves, else Enter) and a click in the start region.
/// Even positions take the usual start first, odd ones the click, so a release without a way back to character
/// select, which runs only the first start of each nation, still starts by both across two nations.
pub(super) fn starts(position: usize, usual: Start) -> [Start; 2] {
    if position.is_multiple_of(2) {
        [usual, Start::Region]
    } else {
        [Start::Region, usual]
    }
}

/// The nation whose character a session starts: the nation, its race and its position among the nations with a
/// creatable race.
pub(super) struct Nation {
    pub id: u32,
    pub race: u32,
    pub position: usize,
}

/// Starts the character of `nation`'s race, which step 1 created and left in the slot in view, by each of the
/// nation's starts in turn, returning to character select between them through the exit menu (GST-165). With
/// `stay_at_select` the session ends at character select, for the steps that follow; where the release gives no
/// way back, the character stays in the world and the report says so.
pub(super) fn enter_nation(live: &mut Live<'_>, nation: &Nation, stay_at_select: bool) -> Reading {
    let mut record = NationRecord::new(nation);
    if let Err(error) = run_nation(live, nation, stay_at_select, &mut record) {
        record.error = Some(error.to_string());
    }
    record.reading()
}

#[derive(Default)]
struct NationRecord {
    nation: u32,
    race: u32,
    starts: Vec<Json>,
    skipped: Vec<Json>,
    left_in_world: Option<String>,
    error: Option<String>,
}

impl NationRecord {
    fn new(nation: &Nation) -> Self {
        Self {
            nation: nation.id,
            race: nation.race,
            ..Self::default()
        }
    }

    fn skip(&mut self, start: Start, reason: impl Into<String>) {
        self.skipped
            .push(json!({"start": start, "reason": reason.into()}));
    }

    fn reading(self) -> Reading {
        let passed = self.error.is_none()
            && !self.starts.is_empty()
            && self.starts.iter().all(|start| start["passed"] == true);
        let mut measured = json!({
            "nation": self.nation,
            "race": self.race,
            "passed": passed,
            "starts": self.starts,
            "skipped": self.skipped,
        });
        if let Some(fields) = measured.as_object_mut() {
            if let Some(reason) = self.left_in_world {
                fields.insert("left_in_world".into(), json!(reason));
            }
            if let Some(error) = self.error {
                fields.insert("error".into(), json!(error));
            }
        }
        Reading::new(passed, measured)
    }
}

fn run_nation(
    live: &mut Live<'_>,
    nation: &Nation,
    stay_at_select: bool,
    record: &mut NationRecord,
) -> Result<()> {
    await_select(live)?;
    let window = live
        .front
        .ui
        .windows
        .named_window(SELECT)
        .ok_or("no character_select window")?;
    let usual = if live.front.control(window, "start").is_some() {
        record.skip(
            Start::Enter,
            "the select window has a start control, the usual start (GST-101); Enter is not run",
        );
        Start::Control
    } else {
        Start::Enter
    };
    let region = start_region(live, nation.id);
    let mut planned = Vec::new();
    for start in starts(nation.position, usual) {
        match (&region, start) {
            (Err(reason), Start::Region) => record.skip(start, reason.as_str()),
            _ => planned.push(start),
        }
    }
    let mut in_world = false;
    for (index, &start) in planned.iter().enumerate() {
        if in_world {
            if let Err(reason) = return_to_select(live)? {
                for &skipped in planned.iter().skip(index) {
                    record.skip(skipped, reason.as_str());
                }
                if stay_at_select {
                    record.left_in_world = Some(reason);
                }
                return Ok(());
            }
            await_select(live)?;
        }
        let began = Instant::now();
        let click = region.as_ref().ok().copied();
        let entered = start_and_enter(live, nation.race, start, click);
        let mut line = json!({
            "start": start,
            "passed": entered.is_ok(),
            "seconds": began.elapsed().as_secs_f64(),
        });
        if let (Some(fields), Start::Region, Some((rect, at))) = (line.as_object_mut(), start, click) {
            fields.insert("region".into(), json!(rect));
            fields.insert("click".into(), json!([at.x, at.y]));
        }
        if let Err(error) = &entered
            && let Some(fields) = line.as_object_mut()
        {
            fields.insert("error".into(), json!(error.to_string()));
        }
        record.starts.push(line);
        // A start that did not enter leaves the session where it stopped; the nation's other starts cannot follow.
        if entered.is_err() {
            return Ok(());
        }
        in_world = true;
    }
    if in_world && stay_at_select {
        if let Err(reason) = return_to_select(live)? {
            record.left_in_world = Some(reason);
            return Ok(());
        }
        await_select(live)?;
    }
    Ok(())
}

/// GST-102 on the nation's select scene: the start region's pixel rectangle and the point at its centre that the
/// click takes; else why the click cannot run (a nation without a select scene or a scene without a region, GST-080,
/// Q-2111).
fn start_region(
    live: &Live<'_>,
    nation: u32,
) -> std::result::Result<([i32; 4], cs_platform::input::CursorPosition), String> {
    if live.front.select_camera().is_none() {
        return Err(format!(
            "nation {nation} has no select scene (GST-080, Q-2111): only Enter and the bar's start start a character"
        ));
    }
    let Some(rect) = live.front.start_region_pixels() else {
        return Err(format!(
            "nation {nation}'s select scene has no start_region (GST-102): only Enter and the bar's start start a character"
        ));
    };
    let at = input::centre("start_region", rect).map_err(|_| {
        format!(
            "nation {nation}'s start_region covers no pixel of the viewport: {rect:?} at {:?}",
            live.front.ui.windows.viewport()
        )
    })?;
    Ok((rect, at))
}

/// Waits on character select until its input is enabled (GST-162: after the fresh character list) and jumps a
/// playing camera path to its end, as a start needs (GST-085, GST-102).
fn await_select(live: &mut Live<'_>) -> Result<()> {
    live.until("character select", |front| {
        front.screen() == Screen::CharacterSelect && front.state().ui_input_enabled
    })?;
    if live.front.select_camera().is_some_and(|camera| camera.playing()) {
        tap(live, "Escape")?;
    }
    Ok(())
}

/// Starts the character in the slot in view by `start` and waits until it has entered the world, as the world
/// steps' entry does (the world loaded, past the entry overlays and story windows, the own model loaded).
fn start_and_enter(
    live: &mut Live<'_>,
    race: u32,
    start: Start,
    region: Option<([i32; 4], cs_platform::input::CursorPosition)>,
) -> Result<()> {
    let slot = live.front.active_slot();
    let held = live
        .front
        .state()
        .slots
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .map(|row| u32::from(row.race));
    if held != Some(race) {
        return Err(format!(
            "slot {slot} in view holds {held:?}, not the race {race} character step 1 created"
        )
        .into());
    }
    match start {
        Start::Control => click_role(live, SELECT, "start")?,
        Start::Enter => tap(live, "Enter")?,
        Start::Region => {
            let (_, at) = region.ok_or("the nation has no start region")?;
            click(live, at, cs_platform::input::MouseButton::Left)?;
        }
    }
    // GST-140: a start sends `SelectCharacter` and disables the select screen's input at once.
    let mut frames = 0;
    while live.front.screen() == Screen::CharacterSelect && live.front.state().ui_input_enabled {
        if frames >= RATE as usize {
            return Err(format!(
                "the {} did not start the character in slot {slot} within 1 s (GST-101, GST-102)",
                start_name(start)
            )
            .into());
        }
        live.step()?;
        frames += 1;
    }
    motion::await_entered(live)
}

fn start_name(start: Start) -> &'static str {
    match start {
        Start::Control => "click on the select bar's start",
        Start::Enter => "Enter",
        Start::Region => "click in the start region",
    }
}

/// Returns from the world to character select as a player does: the exit menu's `btn_chr` (GST-165, GST-162). The
/// inner error is why the release gives no way back: no registered exit menu, or one without `btn_chr`.
fn return_to_select(live: &mut Live<'_>) -> Result<std::result::Result<(), String>> {
    if !live
        .front
        .content
        .profile
        .front_data()
        .windows
        .contains_key(EXIT_MENU)
    {
        return Ok(Err(
            "no way back to character select: the profile registers no exit_menu window (GST-165)".into(),
        ));
    }
    // HUD-118: the `exit` command's action, which shows the exit menu.
    live.front.queue_action(ScreenAction::ExitMenuOpen);
    live.until("the exit menu", |front| {
        front.state().visible_windows.iter().any(|name| name == EXIT_MENU)
    })?;
    let mut at = None;
    live.until("the exit menu's btn_chr", |front| {
        at = return_control(front).and_then(|rect| input::centre("exit_menu.btn_chr", rect).ok());
        at.is_some() || return_control_missing(front)
    })?;
    let Some(at) = at else {
        // GST-165: a missing control is inert; Escape on the focused menu hides it (UIS-050).
        tap(live, "Escape")?;
        return Ok(Err(
            "no way back to character select: the exit menu has no btn_chr (GST-165)".into(),
        ));
    };
    // Windows under the click, front to back, for a click another window takes.
    let under: Vec<_> = live
        .front
        .ui
        .windows
        .visible()
        .filter(|(_, window)| cs_ui::placement::contains_exclusive(window.rect(), at))
        .map(|(_, window)| window.name().to_owned())
        .collect();
    click(live, at, cs_platform::input::MouseButton::Left)?;
    live.until("character select after the exit menu's return", |front| {
        front.screen() == Screen::CharacterSelect
    })
    .map_err(|error| format!("{error}; btn_chr clicked at ({}, {}) over {under:?}", at.x, at.y))?;
    Ok(Ok(()))
}

/// The exit menu's `btn_chr` as GST-165 looks it up (the root search path, IDs remapped for the window's nation).
fn exit_menu_button(front: &crate::front::FrontRuntime) -> Option<Option<cs_ui::NodeId>> {
    let id = front.ui.windows.named_window(EXIT_MENU)?;
    let tree = &front.ui.windows.window(id)?.tree;
    let binding = crate::hud::windows::BindingTree(tree);
    let profile = &front.content.profile;
    let controls = match tree.nation() {
        Some(nation) => cs_profile::engine::ui_bindings::hud::exit_menu_for_nation(&binding, profile, nation),
        None => cs_profile::engine::ui_bindings::hud::exit_menu(&binding, profile),
    }
    .controls();
    Some(controls.get("btn_chr").copied())
}

fn return_control(front: &mut crate::front::FrontRuntime) -> Option<[i32; 4]> {
    let node = exit_menu_button(front)??;
    let id = front.ui.windows.named_window(EXIT_MENU)?;
    let tree = &front.ui.windows.window(id)?.tree;
    tree.is_visible(node)
        .then(|| tree.node(node).map(|node| node.rect))
        .flatten()
}

fn return_control_missing(front: &crate::front::FrontRuntime) -> bool {
    matches!(exit_menu_button(front), Some(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TST-042's world entry per nation: the usual start and the start-region click swap between neighbouring
    /// nations by their position, so a release that runs only the first start of each still uses both.
    #[test]
    fn tst_042_world_entry_starts_swap_between_neighbouring_nations() {
        assert_eq!(starts(0, Start::Enter), [Start::Enter, Start::Region]);
        assert_eq!(starts(1, Start::Enter), [Start::Region, Start::Enter]);
        assert_eq!(starts(2, Start::Control), [Start::Control, Start::Region]);
        assert_eq!(starts(3, Start::Control), [Start::Region, Start::Control]);
    }
}
