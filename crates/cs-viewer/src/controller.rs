//! Viewer input from the world and preview panels.

use cs_engine::{
    assets::Result,
    scene::{
        DebugViews, WorldControlEdits, WorldScene,
        character::{Character, CharacterAction, LoopMode},
    },
};
use cs_formats::character::ClipTable;
use cs_pack_core::AssetId;
use cs_world::zone::Zones;

use crate::stage::{Stage, StageZone};

pub fn draw_preview_controls(
    ui: &mut egui::Ui,
    debug: &mut DebugViews,
    stage: Option<(&mut Stage, &Zones)>,
    character: Option<&mut Character>,
    part_ids: &[AssetId],
) -> Option<CharacterAction> {
    use CharacterAction as Action;

    let mut action = None;
    egui::Panel::right("preview_controls")
        .resizable(true)
        .default_size(240.0)
        .show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("View");
                ui.checkbox(&mut debug.grid, "Grid");
                ui.checkbox(&mut debug.wireframe, "Wireframe");
                ui.checkbox(&mut debug.bounds, "Bounds");
                ui.checkbox(&mut debug.collision, "Collision meshes");
                ui.checkbox(&mut debug.normals, "Normals");
                if let Some((stage, zones)) = stage {
                    stage_controls(ui, stage, zones);
                }
                let Some(character) = character else { return };
                ui.checkbox(&mut character.cloaks, "Cloaks");
                ui.checkbox(&mut character.trails, "Weapon trails");
                ui.separator();

                if let Some(animation) = animation_controls(ui, &PlaybackPanel::of(character)) {
                    action = Some(animation);
                }
                ui.separator();
                ui.heading("Appearance");
                let current_lod = character.lod_override();
                egui::ComboBox::from_label("LOD")
                    .selected_text(lod_label(current_lod))
                    .show_ui(ui, |ui| {
                        for lod in std::iter::once(None).chain((0..4).map(Some)) {
                            if ui.selectable_label(current_lod == lod, lod_label(lod)).clicked() {
                                action = Some(Action::Lod(lod));
                            }
                        }
                    });
                for (slot, selected) in character.part_slots() {
                    ui.label(slot);
                    egui::ComboBox::from_id_salt(("part", slot))
                        .selected_text(selected.map_or("None", AssetId::as_str))
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(selected.is_none(), "None").clicked() {
                                action = Some(Action::Part {
                                    slot: slot.to_owned(),
                                    id: None,
                                });
                            }
                            for id in part_ids {
                                if ui.selectable_label(selected == Some(id), id.as_str()).clicked() {
                                    action = Some(Action::Part {
                                        slot: slot.to_owned(),
                                        id: Some(id.clone()),
                                    });
                                }
                            }
                        });
                }
                for (slot, plug) in character.plug_slots() {
                    if let Some((id, mut enabled)) = plug {
                        if ui.checkbox(&mut enabled, slot).on_hover_text(id).changed() {
                            action = Some(Action::Plug {
                                slot: slot.to_owned(),
                                enabled,
                            });
                        }
                    } else {
                        ui.add_enabled(false, egui::Checkbox::new(&mut false, slot));
                    }
                }
            });
        });
    action
}

/// The View panel's Stage section: off, or a zone with its ground point, hour and weather. The stage applies the
/// edits from the next frame.
fn stage_controls(ui: &mut egui::Ui, stage: &mut Stage, zones: &Zones) {
    ui.separator();
    ui.heading("Stage");
    egui::ComboBox::from_id_salt("stage_mode")
        .selected_text(if stage.enabled { "Zone" } else { "Off" })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut stage.enabled, false, "Off");
            ui.selectable_value(&mut stage.enabled, true, "Zone");
        });
    if !stage.enabled {
        return;
    }
    let placed = stage.placed();
    let spec = &mut stage.spec;
    let zone_text = |id: u32| {
        zones
            .get(id)
            .map_or_else(|| id.to_string(), |row| format!("{id} {}", row.label))
    };
    let selected = match (spec.zone, placed) {
        (StageZone::Start, Some((id, _))) => format!("Start ({})", zone_text(id)),
        (StageZone::Start, None) => "Start".to_owned(),
        (StageZone::Id(id), _) => zone_text(id),
    };
    egui::ComboBox::from_id_salt("stage_zone")
        .selected_text(selected)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(spec.zone == StageZone::Start, "Start")
                .clicked()
            {
                spec.zone = StageZone::Start;
                spec.position = None;
            }
            for row in zones.iter() {
                let zone = StageZone::Id(row.id);
                if ui
                    .selectable_label(spec.zone == zone, zone_text(row.id))
                    .clicked()
                    && spec.zone != zone
                {
                    spec.zone = zone;
                    spec.position = None;
                }
            }
        });
    let [mut x, mut z] = spec
        .position
        .or_else(|| placed.map(|(_, point)| [point.x, point.z]))
        .unwrap_or_default();
    let mut moved = false;
    ui.horizontal(|ui| {
        ui.label("Position");
        moved |= ui
            .add(egui::DragValue::new(&mut x).prefix("x ").speed(0.5))
            .changed();
        moved |= ui
            .add(egui::DragValue::new(&mut z).prefix("z ").speed(0.5))
            .changed();
    });
    if moved {
        spec.position = Some([x, z]);
    }
    if ui
        .add_enabled(spec.position.is_some(), egui::Button::new("Start point"))
        .clicked()
    {
        spec.position = None;
    }
    ui.add(
        egui::Slider::new(&mut spec.hour, 0.0..=24.0)
            .text("Hour")
            .suffix(" h")
            .clamping(egui::SliderClamping::Edits),
    );
    ui.checkbox(&mut spec.weather, "Weather");
}

/// What the Animation section shows, read from the character before the panel draws.
#[derive(Debug, Clone, Copy)]
pub struct PlaybackPanel<'a> {
    pub clips: &'a ClipTable,
    pub main: usize,
    pub playing: bool,
    pub speed: f32,
    pub frame: f32,
    pub loop_mode: LoopMode,
    pub upper: Option<usize>,
    pub has_upper: bool,
}

impl<'a> PlaybackPanel<'a> {
    pub fn of(character: &'a Character) -> Self {
        Self {
            clips: character.clips(),
            main: character.main(),
            playing: character.playing(),
            speed: character.speed(),
            frame: character.frame(),
            loop_mode: character.loop_mode(),
            upper: character.upper(),
            has_upper: character.has_upper(),
        }
    }
}

/// The Animation section: main clip, Play/Pause, speed, frame, loop mode and upper-body clip. Returns the action of
/// the one control the user changed this frame, if any.
///
/// The Speed and Frame sliders clamp edits only. With egui's default clamping a slider re-stores the value it shows,
/// rounded to its decimals, and reports a change whenever that differs from the value it was given: a playing clip's
/// frame (or a scrubbed `f32` frame read back as `f64`) almost never sits on the two-decimal grid, so the Frame slider
/// reported a scrub on every idle frame. That scrub paused playback, pinned the pose to the current frame and, being
/// the last control drawn, replaced a Play click or a clip choice made in the same frame.
pub fn animation_controls(ui: &mut egui::Ui, panel: &PlaybackPanel<'_>) -> Option<CharacterAction> {
    use CharacterAction as Action;

    let mut action = None;
    let PlaybackPanel {
        clips,
        main,
        playing,
        speed,
        frame,
        loop_mode: mode,
        upper,
        has_upper,
    } = *panel;
    ui.heading("Animation");
    egui::ComboBox::from_id_salt("main_clip")
        .selected_text(clips.get(main).map_or("Select clip", |clip| clip.name.as_str()))
        .show_ui(ui, |ui| {
            for (i, clip) in clips.clips().iter().enumerate() {
                if ui.selectable_label(i == main, &clip.name).clicked() {
                    action = Some(Action::Clip(i));
                }
            }
        });
    if ui.button(if playing { "Pause" } else { "Play" }).clicked() {
        action = Some(Action::PlayPause);
    }
    let mut speed = speed;
    if ui
        .add(
            egui::Slider::new(&mut speed, 0.01..=10.0)
                .logarithmic(true)
                .clamping(egui::SliderClamping::Edits)
                .text("Speed"),
        )
        .changed()
    {
        action = Some(Action::Speed(speed));
    }
    if let Some(clip) = clips.get(main) {
        let mut frame = frame;
        if ui
            .add(
                egui::Slider::new(&mut frame, clip.start..=clip.end.max(clip.start))
                    .clamping(egui::SliderClamping::Edits)
                    .text("Frame")
                    .fixed_decimals(2),
            )
            .changed()
        {
            action = Some(Action::Scrub(frame));
        }
        egui::ComboBox::from_id_salt("loop_mode")
            .selected_text(match mode {
                LoopMode::Authored => clip.loop_mode.name(),
                LoopMode::Once => "Once and hold",
            })
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        mode == LoopMode::Authored,
                        format!("Authored ({})", clip.loop_mode.name()),
                    )
                    .clicked()
                {
                    action = Some(Action::Loop(LoopMode::Authored));
                }
                if ui
                    .selectable_label(mode == LoopMode::Once, "Once and hold")
                    .clicked()
                {
                    action = Some(Action::Loop(LoopMode::Once));
                }
            });
    }
    if has_upper {
        ui.label("Upper body");
        egui::ComboBox::from_id_salt("upper_clip")
            .selected_text(
                upper
                    .and_then(|i| clips.get(i))
                    .map_or("None", |clip| clip.name.as_str()),
            )
            .show_ui(ui, |ui| {
                if ui.selectable_label(upper.is_none(), "None").clicked() && upper.is_some() {
                    action = Some(Action::StopUpper);
                }
                for (i, clip) in clips.clips().iter().enumerate() {
                    if ui.selectable_label(upper == Some(i), &clip.name).clicked() {
                        action = Some(Action::Upper(i));
                    }
                }
            });
    }
    action
}

fn lod_label(lod: Option<usize>) -> String {
    lod.map_or_else(|| "Auto".into(), |index| format!("LOD {index}"))
}

pub fn draw_world_controls(ui: &mut egui::Ui, world: &mut WorldScene) -> Result<()> {
    world.edit_controls(|controls, state| {
        let locked = state.clock_locked;
        let mut hour = state.hour;
        let range = controls.range;
        let mut weather = state.weather;
        let mut weather_changed = false;
        let mut time_changed = false;
        let mut scale_changed = false;
        egui::Panel::right("world_controls")
            .resizable(true)
            .default_size(260.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("World");
                    time_changed = ui
                        .add_enabled(
                            !locked,
                            egui::Slider::new(&mut hour, 0.0..=23.9999)
                                .text("Time of day")
                                .suffix(" h")
                                .clamping(egui::SliderClamping::Edits),
                        )
                        .changed();
                    scale_changed = ui
                        .add_enabled(
                            !locked,
                            egui::Slider::new(&mut controls.clock_scale, 0.01..=3600.0)
                                .logarithmic(true)
                                .text("Clock scale")
                                .suffix("x")
                                .clamping(egui::SliderClamping::Edits),
                        )
                        .changed();
                    let selected = state.presets.iter().find(|preset| preset.id == weather.preset);
                    ui.add_enabled_ui(!state.weather_locked, |ui| {
                        egui::ComboBox::from_label("Weather")
                            .selected_text(selected.map_or_else(|| weather.preset.to_string(), preset_name))
                            .show_ui(ui, |ui| {
                                for preset in state.presets {
                                    if ui
                                        .selectable_value(&mut weather.preset, preset.id, preset_name(preset))
                                        .changed()
                                    {
                                        weather_changed = true;
                                    }
                                }
                            });
                    });
                    let [min, max] = state
                        .presets
                        .iter()
                        .find(|preset| preset.id == weather.preset)
                        .map_or([0.0, 100.0], |preset| preset.intensity);
                    weather_changed |= ui
                        .add(
                            egui::Slider::new(&mut weather.intensity, min..=max)
                                .text("Intensity")
                                .suffix("%"),
                        )
                        .changed();
                    ui.add(
                        egui::Slider::new(&mut controls.distance, range.min.min(range.max)..=range.max)
                            .text("View distance")
                            .suffix(" m"),
                    );
                    ui.checkbox(&mut controls.weapon_effects, "Weapon effects");
                    ui.checkbox(&mut controls.shadows, "Character shadows");
                    ui.checkbox(&mut controls.collision, "Camera collision");
                    ui.checkbox(&mut controls.debug.collision, "Collision faces");
                    ui.checkbox(&mut controls.debug.cells, "Cell grid");
                    ui.checkbox(&mut controls.debug.areas, "Event area outlines");
                    ui.checkbox(&mut controls.wireframe, "Wireframe");
                });
            });
        WorldControlEdits {
            hour: time_changed.then_some(hour),
            clock_scale_changed: scale_changed,
            weather: weather_changed.then_some(weather),
        }
    })
}

fn preset_name(preset: &cs_formats::environment::Preset) -> String {
    use cs_formats::environment::Role;
    let role = match preset.role {
        Role::Base => "Base",
        Role::Clear => "Clear",
        Role::Wet => "Wet",
    };
    format!("{} {role}", preset.id)
}

#[cfg(test)]
mod tests {
    use cs_formats::character::Clip;
    use cs_platform::input::{ButtonState, CursorPosition, InputEvent, MouseButton};
    use cs_platform::window::{PixelSize, PlatformEvent};

    use super::*;
    use crate::ui::EguiBridge;

    /// The viewer's own egui bridge, driven with synthetic pointer events.
    struct Panel {
        egui: EguiBridge,
        time: f64,
    }

    impl Panel {
        fn new() -> Self {
            let egui = EguiBridge::new(PixelSize::new(480, 640), 1.0, 2048);
            // Debug builds record each widget's label only with this on, which lets the test find a control.
            egui.context()
                .global_style_mut(|style| style.debug.show_interactive_widgets = true);
            Self { egui, time: 0.0 }
        }

        fn frame(&mut self, panel: &PlaybackPanel<'_>) -> Option<CharacterAction> {
            self.time += 1.0 / 60.0;
            let mut action = None;
            let mut output = self.egui.run(self.time, 1.0 / 60.0, |ui| {
                action = animation_controls(ui, panel);
            });
            // Nothing draws here, so the font atlas uploads are dropped unapplied.
            output.textures_delta.clear();
            action
        }

        /// The centre of the last drawn widget with this role whose label or shown value is `text`.
        fn find(&self, role: egui::Role, text: &str) -> CursorPosition {
            self.egui.context().viewport(|viewport| {
                let centre = [&viewport.prev_pass.widgets, &viewport.this_pass.widgets]
                    .into_iter()
                    .flat_map(|widgets| {
                        widgets.layers().flat_map(move |(_, rects)| {
                            rects.iter().filter_map(move |rect| {
                                let info = widgets.info(rect.id)?;
                                let named = info.label.as_deref() == Some(text)
                                    || info.current_text_value.as_deref() == Some(text);
                                (info.role == role && named).then(|| rect.interact_rect.center())
                            })
                        })
                    })
                    .next()
                    .unwrap_or_else(|| panic!("no {role:?} {text:?} drawn"));
                CursorPosition {
                    x: f64::from(centre.x),
                    y: f64::from(centre.y),
                }
            })
        }

        fn button(&mut self, position: CursorPosition, state: ButtonState) {
            self.egui
                .on_event(&PlatformEvent::Input(InputEvent::CursorMoved(position)));
            self.egui.on_event(&PlatformEvent::Input(InputEvent::MouseButton {
                button: MouseButton::Left,
                state,
                position,
                synthetic: false,
            }));
        }

        /// Clicks the control over two frames, as a press and a release, and returns each frame's action.
        fn click(&mut self, panel: &PlaybackPanel<'_>, role: egui::Role, text: &str) -> Vec<CharacterAction> {
            let position = self.find(role, text);
            self.button(position, ButtonState::Pressed);
            let pressed = self.frame(panel);
            self.button(position, ButtonState::Released);
            let released = self.frame(panel);
            pressed.into_iter().chain(released).collect()
        }
    }

    /// A stand-in for the character's playback state, changed by the panel's actions as `Character::apply` does.
    struct Playback {
        clips: ClipTable,
        main: usize,
        playing: bool,
        frame: f32,
    }

    impl Playback {
        fn panel(&self) -> PlaybackPanel<'_> {
            PlaybackPanel {
                clips: &self.clips,
                main: self.main,
                playing: self.playing,
                speed: 1.0,
                frame: self.frame,
                loop_mode: LoopMode::Authored,
                upper: None,
                has_upper: false,
            }
        }

        fn apply(&mut self, actions: impl IntoIterator<Item = CharacterAction>) {
            for action in actions {
                match action {
                    CharacterAction::PlayPause => self.playing = !self.playing,
                    CharacterAction::Clip(index) => {
                        self.main = index;
                        self.frame = self.clips.get(index).unwrap().start;
                    }
                    CharacterAction::Scrub(frame) => {
                        self.frame = frame;
                        self.playing = false;
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
        }

        /// The tick: a playing clip advances by a step that leaves the frame off the slider's two-decimal grid.
        fn tick(&mut self) {
            if self.playing {
                self.frame += 0.377;
            }
        }
    }

    fn playback() -> Playback {
        Playback {
            clips: ClipTable::new(vec![Clip::new("idle", 0.0, 30.0), Clip::new("walk", 30.0, 60.0)]).unwrap(),
            main: 0,
            playing: true,
            frame: 0.0,
        }
    }

    // Issue #82: the Animation section reports nothing on a frame the user changes nothing, whatever frame it shows,
    // so a playing clip keeps playing and a Play click or clip choice is not replaced by a scrub to the shown frame.
    #[test]
    fn viewer_animation_panel_sends_no_scrub_on_an_idle_frame() {
        let mut panel = Panel::new();
        let mut state = playback();
        for frame in [0.0, 12.3456, 0.377, 12.35, 29.99] {
            state.frame = frame;
            assert!(
                panel.frame(&state.panel()).is_none(),
                "an idle frame at {frame} sent an action"
            );
        }
    }

    // Issue #82: Play toggles to Pause and back, a playing clip advances, a paused one holds, a clip choice switches
    // the clip, and dragging nothing scrubs nothing; on the viewer's own egui bridge with pointer clicks.
    #[test]
    fn viewer_animation_panel_play_pause_and_clip_choice_reach_the_character() {
        let mut panel = Panel::new();
        let mut state = playback();
        for _ in 0..3 {
            let action = panel.frame(&state.panel());
            state.apply(action);
            state.tick();
        }
        assert!(state.playing, "idle frames paused the clip");
        assert!(state.frame > 1.0, "the clip did not advance: {}", state.frame);

        let actions = panel.click(&state.panel(), egui::Role::Button, "Pause");
        assert!(
            matches!(actions.as_slice(), [CharacterAction::PlayPause]),
            "{actions:?}"
        );
        state.apply(actions);
        assert!(!state.playing);
        let held = state.frame;
        for _ in 0..3 {
            let action = panel.frame(&state.panel());
            state.apply(action);
            state.tick();
        }
        assert_eq!(state.frame, held, "a paused clip moved");

        let actions = panel.click(&state.panel(), egui::Role::Button, "Play");
        assert!(
            matches!(actions.as_slice(), [CharacterAction::PlayPause]),
            "{actions:?}"
        );
        state.apply(actions);
        assert!(state.playing);
        state.tick();

        let actions = panel.click(&state.panel(), egui::Role::ComboBox, "idle");
        assert!(actions.is_empty(), "opening the clip list sent {actions:?}");
        // The list lays itself out over its first frames.
        for _ in 0..2 {
            assert!(panel.frame(&state.panel()).is_none());
        }
        let actions = panel.click(&state.panel(), egui::Role::Button, "walk");
        assert!(
            matches!(actions.as_slice(), [CharacterAction::Clip(1)]),
            "{actions:?}"
        );
        state.apply(actions);
        assert_eq!((state.main, state.playing), (1, true));
    }
}
