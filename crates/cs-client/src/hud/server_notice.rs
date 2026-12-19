//! HUD-141 server notices and HLP-050 to HLP-053 replacement and scrolling.

use cs_formats::layout::{NodeKind, VerticalAlign};
use cs_profile::engine::hud::{self, HudString, WindowRole};
use cs_ui::{
    UiEvent, UiFrame,
    controls::ControlState,
    input::{ButtonState, KeyboardEvent, LogicalKey, NamedKey},
    text::TextMetrics,
    windows::WindowManager,
};

use super::{
    Hud, Text, hp_bar,
    windows::{Lookup, range_slider, set_text},
};

const ROLE: WindowRole = WindowRole::Notice;

#[derive(Debug, Default)]
pub(super) struct ServerNotice {
    lines: String,
    first: usize,
    pending: Option<Vec<String>>,
    /// Q-1972 (REF-020A): the entry of `hud.notice.tips` a replay names, shown in place of the random pick.
    #[cfg(feature = "dev")]
    replay_tip: Option<usize>,
}

impl ServerNotice {
    /// HUD-141: the index of the tip to show among `count` tips: a random pick (ENG-100's HUD stream), or the tip a
    /// replay names, which still takes the draw so the HUD's later choices stay as they were.
    fn tip_index(&self, count: usize, random: &mut cs_world::effects::random::Pcg32) -> usize {
        let index = random.integer(count as u32) as usize;
        #[cfg(feature = "dev")]
        let index = self.replay_tip.unwrap_or(index);
        index
    }
}

/// Q-1972 (REF-020A): the entry of `tips` for the text id a replay names: the string id whose last dotted segment is
/// that id in decimal, the form a converted package gives its text rows; the first such entry when several are.
#[cfg(feature = "dev")]
fn tip_for_text_id(tips: &[String], id: u32) -> Option<usize> {
    let id = id.to_string();
    tips.iter()
        .position(|tip| tip.rsplit('.').next() == Some(id.as_str()))
}

impl Hud {
    /// Q-1972 (REF-020A): the notice window shows the tip of text id `id` (a start's `notice_tip`) in place of its
    /// random pick. An id that no entry of `hud.notice.tips` carries is refused.
    #[cfg(feature = "dev")]
    pub(crate) fn replay_notice_tip(&mut self, profile: &cs_profile::Profile, id: u32) -> Result<(), String> {
        let tips = hud::notice_tips(profile);
        let index = tip_for_text_id(&tips, id).ok_or_else(|| {
            format!(
                "notice_tip {id} names no tip of hud.notice.tips ({} tips) (Q-1972)",
                tips.len()
            )
        })?;
        self.server_notice.replay_tip = Some(index);
        Ok(())
    }

    pub(super) fn server_notice(&mut self, ui: &mut WindowManager, text: Text<'_>, lines: &[String]) {
        let Some(id) = self.windows.id(ROLE) else {
            if text.profile.front_data().windows.contains_key(ROLE.name()) {
                self.server_notice.pending = Some(lines.to_vec());
            }
            return;
        };
        self.server_notice.pending = None;
        let split = lines.iter().position(|line| line.contains('#'));
        let mut main = lines.to_vec();
        let event = split.map_or_else(Vec::new, |split| {
            let mut event = main.split_off(split);
            if let Some(first) = event.first_mut() {
                *first = first.replacen('#', " ", 1);
            }
            event
        });
        self.server_notice.lines = main.join("\n").replace('|', "\n");
        self.server_notice.first = 0;
        let tips = hud::notice_tips(text.profile);
        let tip = if !lines.is_empty() && event.is_empty() && !tips.is_empty() {
            tips.get(self.server_notice.tip_index(tips.len(), &mut self.random))
                .and_then(|id| text.optional_format(id, &[]))
                .unwrap_or_default()
        } else {
            String::new()
        };
        if let Some(tree) = self.windows.tree_mut(ui, ROLE) {
            let lookup = Lookup::new(text.profile, ROLE, tree, None);
            for (key, value, hidden) in [
                ("txt_notice", String::new(), false),
                ("txt_event", event.join("\n").replace('|', "\n"), event.is_empty()),
                ("txt_tip", tip, !event.is_empty()),
            ] {
                let node = lookup.find(tree, key);
                set_text(tree, node, value);
                if let Some(node) = node {
                    tree.set_hidden(node, hidden);
                }
            }
            if let Some(node) = lookup
                .find(tree, "txt_event_heading")
                .and_then(|node| tree.node_mut(node))
            {
                node.text = if !event.is_empty() {
                    None
                } else if lines.is_empty() {
                    Some(String::new())
                } else {
                    Some(text.hud(HudString::NoticeTipHeading, &[]))
                };
            }
            if let Some(ControlState::Slider(slider)) = lookup
                .find(tree, "scroll")
                .and_then(|id| range_slider(tree, id))
                .and_then(|id| tree.node_mut(id))
                .map(|node| &mut node.control)
            {
                slider.set(0, 0, 0);
            }
        }
        if lines.is_empty() {
            ui.hide_immediately(id);
        } else if self.windows.has_layout(ui, ROLE) {
            if ui.window(id).is_some_and(|window| window.visible()) {
                ui.hide_immediately(id);
            }
            if let Some([left, _, right, _]) = ui.window(id).map(|window| window.rect()) {
                let x = (ui.viewport()[0] as i32).saturating_sub(right.saturating_sub(left));
                ui.move_to(id, [x, hp_bar::scaled(ui, self.settings.notice_y)]);
            }
            ui.show(id, false);
            ui.focus(id);
        }
    }

    pub(crate) fn server_notice_frame(
        &mut self,
        ui: &mut WindowManager,
        text: Text<'_>,
        metrics: &mut impl TextMetrics,
        frame: Option<&mut UiFrame>,
    ) {
        let Some(id) = self.windows.id(ROLE) else { return };
        if let Some(lines) = self.server_notice.pending.take() {
            self.server_notice(ui, text, &lines);
        }
        if !ui.window(id).is_some_and(|window| window.accepts_input()) {
            return;
        }
        let focused = ui.focused() == Some(id);
        let at_rest = ui.window(id).is_some_and(|window| window.allows_hover());
        let Some(tree) = self.windows.tree_mut(ui, ROLE) else {
            return;
        };
        let lookup = Lookup::new(text.profile, ROLE, tree, None);
        let scroll = lookup.find(tree, "scroll");
        let close = lookup.find(tree, "btn_close");
        let slider = scroll.and_then(|id| range_slider(tree, id));
        if let Some(scroll) = scroll {
            tree.set_hidden(scroll, false);
        }
        if let Some(frame) = frame {
            let key = |name| {
                focused
                    && frame.unhandled_keyboard.iter().any(|event| {
                        matches!(event, KeyboardEvent::Key(key) if key.state == ButtonState::Pressed
                    && key.logical == LogicalKey::Named(name))
                    })
            };
            let clicked = frame
                .events
                .iter()
                .any(|event| matches!(event, UiEvent::Click { node } if Some(*node) == close));
            if clicked || (at_rest && (key(NamedKey::Escape) || key(NamedKey::Enter))) {
                ui.hide(id);
                return;
            }
            if let Some(value) = frame.events.iter().find_map(|event| match event {
                UiEvent::ValueChanged { node, value } if Some(*node) == scroll || Some(*node) == slider => {
                    Some(*value)
                }
                _ => None,
            }) {
                self.server_notice.first = value.max(0) as usize;
            } else if focused {
                let keys = isize::from(key(NamedKey::ArrowDown)) - isize::from(key(NamedKey::ArrowUp));
                let wheel = frame.input.wheel[1];
                self.server_notice.first = self
                    .server_notice
                    .first
                    .saturating_add_signed(keys - wheel as isize);
                frame.camera_wheel = [0.0; 2];
            }
        }
        let Some(node) = lookup.find(tree, "txt_notice") else {
            return;
        };
        let Some(control) = tree.node(node) else { return };
        let NodeKind::Text(spec) = &control.kind else {
            return;
        };
        let [l, t, r, b] = control.rect;
        let scale = tree.scale().factor() as f32;
        let gap = text.profile.int("hud.notice.line_gap").unwrap_or(5) as i32;
        let advance = metrics
            .measure(&spec.font, scale, " ")
            .line_height
            .max(spec.font.size * scale)
            + gap as f32 * scale;
        let rows = crate::m10::service_help::visible_rows((b - t) as f32, advance);
        let wrapped = crate::m10::service_help::wrap(&self.server_notice.lines, |part| {
            let part = part.strip_prefix(' ').unwrap_or(part);
            metrics.measure(&spec.font, scale, part).width <= (r - l) as f32
        });
        let max = wrapped.len().saturating_sub(rows);
        self.server_notice.first = self.server_notice.first.min(max);
        let value = wrapped
            .into_iter()
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .skip(self.server_notice.first)
            .take(rows)
            .collect::<Vec<_>>()
            .join("\n");
        set_text(tree, Some(node), value);
        if let Some(node) = tree.node_mut(node)
            && let NodeKind::Text(spec) = &mut node.kind
        {
            spec.single_line = false;
            spec.valign = VerticalAlign::Top;
            spec.line_spacing = gap;
            if let ControlState::Text(state) = &mut node.control {
                state.cell_pitch = true;
            }
        }
        if let Some(slider) = slider
            && let Some(ControlState::Slider(state)) = tree.node_mut(slider).map(|node| &mut node.control)
        {
            state.page = rows.min(i32::MAX as usize) as i32;
            state.set(
                0,
                max.min(i32::MAX as usize) as i32,
                self.server_notice.first as i32,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use cs_world::effects::random::Pcg32;

    use super::*;

    /// HUD-141: without a named tip the notice window's tip is a random pick, one draw of the HUD stream.
    #[test]
    fn hud_141_the_tip_is_a_random_pick_without_a_named_tip() {
        let notice = ServerNotice::default();
        let mut random = Pcg32::new(57, 3);
        let mut expected = Pcg32::new(57, 3);
        let picks: Vec<_> = (0..16).map(|_| notice.tip_index(5, &mut random)).collect();
        let wanted: Vec<_> = (0..16).map(|_| expected.integer(5) as usize).collect();
        assert_eq!(picks, wanted);
        assert!(picks.iter().any(|&pick| pick != picks[0]));
    }

    #[cfg(feature = "dev")]
    mod replay {
        use cs_profile::{
            MemorySource, Profile,
            engine::{engine_tables, profile_schema},
        };

        use super::*;
        use crate::session::messages::CharState;

        const TIPS: &str =
            "notice.tips = ['tips.text.5001', 'tips.text.5002', 'tips.text.5017', 'tips.extra.5002']";

        fn hud() -> (Profile, Hud) {
            let source = MemorySource::new()
                .with(
                    "profile/profile.toml",
                    "name='fixture'\nversion='1.0.0'\nprofile_api='3.0'\n[parts]\nvalues=['hud']",
                )
                .with("profile/hud.toml", TIPS);
            let profile =
                Profile::load(&source, &profile_schema().unwrap(), &engine_tables().unwrap()).unwrap();
            let initial = CharState {
                id: 1,
                name: "Fixture".into(),
                race: 1,
                class: 1,
                nation: 1,
                level: 1,
                zone: 14,
                appearance: vec![],
                equipment: vec![],
                hp: 1,
                hp_max: 1,
                mp: 0,
                mp_max: 0,
                stats: vec![],
                experience: 0,
                experience_next: 1,
                flags: 0,
                social: None,
            };
            let hud = Hud::new(&profile, &initial, 14, 57);
            (profile, hud)
        }

        /// Q-1972 (REF-020A): a replay's `notice_tip` names the tip by its text id, the last segment of the tip's
        /// string id; the notice window then shows that tip at every pick, and the pick still takes its draw.
        #[test]
        fn q1972_the_named_tip_replaces_the_random_pick() {
            let (profile, mut hud) = hud();
            assert_eq!(hud::notice_tips(&profile).len(), 4);
            hud.replay_notice_tip(&profile, 5002).unwrap();
            let mut expected = hud.random.clone();
            for _ in 0..16 {
                assert_eq!(hud.server_notice.tip_index(4, &mut hud.random), 1);
                expected.integer(4);
            }
            assert_eq!(hud.random.next(), expected.next());
            hud.replay_notice_tip(&profile, 5017).unwrap();
            assert_eq!(hud.server_notice.tip_index(4, &mut hud.random), 2);
        }

        /// Q-1972: a text id that no tip carries as its last segment is a setup error, not a random pick.
        #[test]
        fn q1972_a_text_id_no_tip_carries_is_refused() {
            let (profile, mut hud) = hud();
            for id in [5003, 17, 1, 0] {
                assert_eq!(
                    hud.replay_notice_tip(&profile, id),
                    Err(format!(
                        "notice_tip {id} names no tip of hud.notice.tips (4 tips) (Q-1972)"
                    ))
                );
            }
            assert_eq!(hud.server_notice.replay_tip, None);
        }
    }
}
