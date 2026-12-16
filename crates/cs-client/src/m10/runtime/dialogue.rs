use std::collections::{BTreeSet, HashMap, VecDeque};

use cs_formats::{layout::NodeKind, table::Value};
use cs_ui::{NodeId, UiEvent, UiFrame, windows::WindowId};

use crate::{
    front::FrontRuntime,
    session::{
        m10::ClientMessage,
        messages::{EntityId, NpcWindow, ServerMessage},
        npc::{DialogCloseReason, DialogQuest, DialogStyle, PromptKind},
    },
};

const TALK: &str = "npc_dialogue";
const MENU: &str = "npc_dialogue_menu";
const POPUP: &str = "quest_popup";
const PROMPT: &str = "npc_prompt";
const STORY: &str = "story_bottom";
const STORY_WINDOWS: [&str; 3] = ["story_top", "story_middle", STORY];

#[derive(Debug)]
struct Dialog {
    token: Option<u32>,
    helper_message: Option<u32>,
    style: DialogStyle,
    window: String,
    title: String,
    body: String,
    spans: Vec<cs_formats::strings::markup::Span>,
    portrait: u32,
    choices: Vec<String>,
    quest: Option<DialogQuest>,
    duration: f64,
    priority: u8,
    event: Option<String>,
    follow: Vec<u32>,
    sound: Option<u32>,
}

#[derive(Debug)]
enum Content {
    Dialogue(Dialog),
    List {
        npc: EntityId,
        title: String,
        body: String,
        /// The `portraits` row `img_npc` shows; 0 for none.
        portrait: u32,
        choices: Vec<(u32, String)>,
    },
    Prompt {
        token: u32,
        body: String,
        kind: PromptKind,
        limits: (i64, i64, u8),
    },
}

impl Content {
    fn name(&self) -> &str {
        match self {
            Self::Dialogue(dialogue) => &dialogue.window,
            Self::List { .. } => MENU,
            Self::Prompt { .. } => PROMPT,
        }
    }

    fn token(&self) -> Option<u32> {
        match self {
            Self::Dialogue(dialogue) => dialogue.token,
            Self::Prompt { token, .. } => Some(*token),
            Self::List { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Choice(usize),
    Previous,
    Next,
}

fn buttons(count: usize, page_size: usize, page: usize) -> Vec<Button> {
    let start = page.saturating_mul(page_size).min(count);
    let end = start.saturating_add(page_size).min(count);
    (page > 0)
        .then_some(Button::Previous)
        .into_iter()
        .chain((start..end).map(Button::Choice))
        .chain((end < count).then_some(Button::Next))
        .collect()
}

#[derive(Debug)]
struct Active {
    window: WindowId,
    content: Content,
    page: usize,
    buttons: Vec<Button>,
}

#[derive(Debug)]
struct Popup {
    window: WindowId,
    dialog: Dialog,
    started: f64,
    fade_started: Option<f64>,
}

#[derive(Debug, Default)]
pub(super) struct State {
    active: Option<Active>,
    queue: VecDeque<Dialog>,
    popup: Option<Popup>,
    popup_colour: Option<u32>,
    popup_layout_colours: HashMap<NodeId, u32>,
    milestones: BTreeSet<u32>,
    story_waiting: Option<Dialog>,
    story_overlay: Option<Story>,
    intro_checked: bool,
    story_closing: Option<(f64, f64)>,
    /// REF-020A (Q-1828): the portrait a quest list addressed to no NPC shows in the capture
    /// replay, from its setup's `quest_menu.portrait`; none outside a replay.
    replay_list_portrait: Option<u32>,
}

#[derive(Debug)]
enum Story {
    Intro {
        text: Vec<String>,
        index: usize,
        elapsed: f32,
        rate: f32,
        remaining: f32,
        hold: f32,
        left: String,
        right: String,
        shown: bool,
    },
}

impl State {
    pub(super) fn window(&self) -> Option<WindowId> {
        self.active.as_ref().map(|active| active.window)
    }

    pub(super) fn overlay_running(&self) -> bool {
        self.story_overlay.is_some() || self.story_closing.is_some()
    }

    pub(super) fn story_visible(&self) -> bool {
        match &self.story_overlay {
            Some(Story::Intro { shown, .. }) => *shown,
            None => self.story_closing.is_some() || self.story_dialogue_running(),
        }
    }

    pub(super) fn story_dialogue_running(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.content.name() == STORY)
    }

    pub(super) fn npc_list(&self) -> Option<EntityId> {
        match &self.active.as_ref()?.content {
            Content::List { npc, .. } => Some(*npc),
            _ => None,
        }
    }
}

impl FrontRuntime {
    pub(super) fn observe_nqp_dialogue(&mut self, message: &ServerMessage) {
        match message {
            ServerMessage::NpcDialog {
                npc,
                token,
                style,
                window,
                title,
                fallback_title,
                text,
                args,
                portrait,
                choices,
                quest,
                close_after,
                sound,
            } => {
                let name = window.clone().unwrap_or_else(|| {
                    match style {
                        DialogStyle::Talk if choices.len() <= 2 => TALK,
                        DialogStyle::Talk | DialogStyle::Menu => MENU,
                        DialogStyle::Popup => POPUP,
                        DialogStyle::Viewer | DialogStyle::ViewerPick => "quest_viewer",
                        DialogStyle::Story => STORY,
                    }
                    .to_owned()
                });
                let max_time = self.content.profile.float("nqp.popup.max_time").unwrap_or(30.0);
                let duration = close_after
                    .filter(|seconds| *seconds > 0)
                    .map_or(max_time, f64::from);
                let title = self.nqp_title(
                    *npc,
                    title.as_ref().map(|id| id.as_str()),
                    fallback_title.as_ref().map(|id| id.as_str()),
                    name == TALK,
                    args,
                );
                let dialog = Dialog {
                    helper_message: None,
                    token: Some(*token),
                    style: *style,
                    window: name,
                    title,
                    body: self.nqp_personal(text.as_str(), args),
                    spans: self.nqp_spans(text.as_str(), args),
                    portrait: *portrait,
                    choices: choices
                        .iter()
                        .map(|choice| self.nqp_personal(choice.label.as_str(), &choice.args))
                        .collect(),
                    quest: quest.clone(),
                    duration: duration.min(max_time),
                    priority: self.content.profile.int("nqp.popup.priority").unwrap_or(5) as u8,
                    event: None,
                    follow: Vec::new(),
                    sound: sound.filter(|id| *id != 0),
                };
                if *style == DialogStyle::Popup {
                    let mute = self
                        .settings
                        .value("helper.mute_quest_talks")
                        .and_then(toml::Value::as_bool)
                        == Some(true);
                    if self.nqp_window(&dialog.window).is_none() || quest.is_some() && mute {
                        self.close_nqp_token(*token, DialogCloseReason::Closed);
                    } else {
                        self.enqueue_popup(dialog);
                        self.advance_nqp_dialogue();
                    }
                } else if dialog.window == STORY && self.nqp_story_running() {
                    self.nqp.dialogue.story_waiting = Some(dialog);
                } else {
                    if dialog.window == TALK {
                        self.close_nqp_popup(Some(DialogCloseReason::Closed));
                    }
                    self.open_nqp_dialogue(Content::Dialogue(dialog));
                }
            }
            ServerMessage::NpcPrompt {
                token,
                text,
                args,
                kind,
                min,
                max,
                max_len,
                ..
            } => {
                self.open_nqp_dialogue(Content::Prompt {
                    token: *token,
                    body: self.nqp_personal(text.as_str(), args),
                    kind: *kind,
                    limits: (*min, *max, *max_len),
                });
            }
            ServerMessage::NpcQuestList {
                npc,
                title,
                text,
                args,
                quests,
                more,
                extra,
                portrait,
            } => {
                let show_done = self.content.profile.bool("quests.npc_list_done").unwrap_or(true);
                // Q-1828: the trailing `extra` entries follow `quests` (the NPC-less replay list).
                let mut listed: Vec<_> = quests
                    .iter()
                    .chain(extra)
                    .filter_map(|entry| {
                        let status = entry
                            .status
                            .or_else(|| self.nqp.quests.record(entry.quest).map(|row| row.status));
                        if !show_done && status == Some(crate::session::npc::QuestStatus::Done) {
                            return None;
                        }
                        Some((
                            self.nqp_list_order(entry.quest, *npc, status)?,
                            entry.quest,
                            status,
                        ))
                    })
                    .collect();
                // A list addressed to no NPC (REF-020A) keeps the server's order: quest id, then
                // giver entry (Q-1828).
                if *npc != 0 {
                    listed.sort_by_key(|&(order, id, _)| (order, id));
                }
                if let [(_, quest, _)] = listed.as_slice()
                    && !more
                    && self
                        .content
                        .profile
                        .bool("nqp.quests.skip_single")
                        .unwrap_or(true)
                {
                    self.close_nqp_dialogue(false);
                    self.nqp_send(ClientMessage::NpcQuestChoose {
                        npc: *npc,
                        quest: *quest,
                    });
                    return;
                }
                let mut choices: Vec<_> = listed
                    .into_iter()
                    .map(|(_, id, status)| {
                        let mut title = self.nqp_quest_title(id);
                        if let Some(suffix) = self.nqp_status_suffix(status) {
                            title.push(' ');
                            title.push_str(&suffix);
                        }
                        (id, title)
                    })
                    .collect();
                if *more {
                    choices.push((
                        0,
                        self.nqp_text(
                            self.content
                                .profile
                                .str("nqp.quests.more")
                                .unwrap_or("quests.more"),
                            &[],
                        ),
                    ));
                }
                // NQP-027 (Q-1938): an NPC's list shows the wire portrait (0: the layout's own
                // image). REF-020A (Q-1828): a list addressed to no NPC shows the replay setup's
                // portrait, if any, else the wire one (which the server leaves out there).
                let portrait = if *npc == 0 {
                    self.nqp.dialogue.replay_list_portrait.unwrap_or(*portrait)
                } else {
                    *portrait
                };
                self.open_nqp_dialogue(Content::List {
                    npc: *npc,
                    portrait,
                    title: self.nqp_title(
                        Some(*npc),
                        title.as_ref().map(|id| id.as_str()),
                        None,
                        false,
                        args,
                    ),
                    body: self.nqp_personal(text.as_str(), args),
                    choices,
                });
            }
            ServerMessage::NpcDialogClose { token, .. } => {
                if self
                    .nqp
                    .dialogue
                    .active
                    .as_ref()
                    .is_some_and(|active| active.content.token() == Some(*token))
                {
                    self.close_nqp_dialogue(false);
                }
                if self
                    .nqp
                    .dialogue
                    .popup
                    .as_ref()
                    .is_some_and(|popup| popup.dialog.token == Some(*token))
                {
                    self.close_nqp_popup(None);
                }
                self.nqp
                    .dialogue
                    .queue
                    .retain(|entry| entry.token != Some(*token));
                if self
                    .nqp
                    .dialogue
                    .story_waiting
                    .as_ref()
                    .is_some_and(|entry| entry.token == Some(*token))
                {
                    self.nqp.dialogue.story_waiting = None;
                }
            }
            ServerMessage::NpcWindowClose {
                npc,
                window: NpcWindow::Quests,
                ..
            } if self.nqp.dialogue.npc_list() == Some(*npc) => {
                self.close_nqp_dialogue(false);
            }
            _ => {}
        }
    }

    fn nqp_title(
        &self,
        npc: Option<EntityId>,
        title: Option<&str>,
        fallback_title: Option<&str>,
        talk: bool,
        args: &[String],
    ) -> String {
        if let Some(title) = title {
            return self.nqp_personal(title, args);
        }
        let npc = npc
            .and_then(|id| self.world_entities()?.get(id))
            .filter(|npc| crate::hud::subject_visible(npc));
        let plate = || npc.map(|npc| self.content.entity_name(&self.options.language, npc).into_owned());
        if talk
            && self
                .content
                .profile
                .bool("nqp.dialogue.plate_title")
                .unwrap_or(false)
            && let Some(name) = plate().filter(|name| !name.is_empty())
        {
            return name;
        }
        fallback_title
            .map(|title| self.nqp_personal(title, args))
            .or_else(plate)
            .unwrap_or_default()
    }

    fn open_nqp_dialogue(&mut self, content: Content) {
        self.close_nqp_dialogue(false);
        let Some(window) = self.nqp_window(content.name()) else {
            if let Some(token) = content.token() {
                self.close_nqp_token(token, DialogCloseReason::Closed);
            }
            return;
        };
        self.nqp.dialogue.active = Some(Active {
            window,
            content,
            page: 0,
            buttons: Vec::new(),
        });
        self.draw_nqp_dialogue();
        self.ui.windows.show(window, false);
        self.ui.windows.focus(window);
        if let Some(node) = self.nqp_control(PROMPT, "edit_value")
            && self
                .nqp
                .dialogue
                .active
                .as_ref()
                .is_some_and(|active| matches!(active.content, Content::Prompt { .. }))
            && let Some(window) = self.ui.windows.window_mut(window)
        {
            window.tree.focus_entry(Some(node));
        }
    }

    pub(super) fn close_nqp_dialogue(&mut self, send: bool) {
        let Some(active) = self.nqp.dialogue.active.take() else {
            return;
        };
        if active.content.name() == STORY {
            self.hide_nqp_story();
        } else {
            self.ui.windows.hide_immediately(active.window);
        }
        if active.content.name() == "quest_viewer" {
            self.clear_dialogue_viewer();
        }
        if send {
            if let Some(token) = active.content.token() {
                self.close_nqp_token(token, DialogCloseReason::Closed);
            } else if let Content::List { npc, .. } = active.content
                && !self.nqp_menu_open(npc)
            {
                self.nqp_close_npc_window(npc, NpcWindow::Quests);
            }
        }
    }

    pub(super) fn close_all_nqp_dialogue(&mut self) {
        self.close_nqp_dialogue(false);
        if let Some(popup) = self.nqp.dialogue.popup.take() {
            self.ui.windows.hide_immediately(popup.window);
            if popup.dialog.token.is_none() && popup.fade_started.is_none() {
                let mut dialog = popup.dialog;
                dialog.duration -= (self.time.now - popup.started).max(0.0);
                if dialog.duration > 0.0 {
                    dialog.sound = None;
                    self.nqp.dialogue.queue.push_front(dialog);
                }
            }
        }
        self.nqp.dialogue.queue.retain(|popup| popup.token.is_none());
        self.nqp.dialogue.story_waiting = None;
        self.hide_nqp_story();
    }

    fn close_nqp_token(&mut self, token: u32, reason: DialogCloseReason) {
        self.nqp_send(ClientMessage::NpcDialogClose { token, reason });
    }

    fn close_nqp_popup(&mut self, reason: Option<DialogCloseReason>) {
        if let Some(popup) = self.nqp.dialogue.popup.take() {
            self.ui.windows.hide_immediately(popup.window);
            if let (Some(token), Some(reason)) = (
                popup.dialog.token,
                reason.filter(|_| popup.fade_started.is_none()),
            ) {
                self.close_nqp_token(token, reason);
            }
        }
    }

    pub(super) fn nqp_popup_opacity(&self) -> Option<(WindowId, f32)> {
        let popup = self.nqp.dialogue.popup.as_ref()?;
        let started = popup.fade_started?;
        let fade = self.content.profile.float("nqp.popup.fade").unwrap_or(0.8);
        Some((
            popup.window,
            if fade > 0.0 {
                (1.0 - (self.time.now - started) / fade) as f32
            } else {
                0.0
            },
        ))
    }

    pub(super) fn advance_nqp_dialogue(&mut self) {
        if self.screen != crate::front::Screen::World {
            return;
        }
        self.advance_nqp_story();
        if !self.nqp_story_running()
            && let Some(dialog) = self.nqp.dialogue.story_waiting.take()
        {
            self.open_nqp_dialogue(Content::Dialogue(dialog));
        }
        let now = self.time.now;
        if let Some(popup) = &self.nqp.dialogue.popup {
            let fade = self.content.profile.float("nqp.popup.fade").unwrap_or(0.8);
            if let Some(started) = popup.fade_started {
                if now - started >= fade {
                    self.close_nqp_popup(None);
                }
            } else if now - popup.started >= popup.dialog.duration {
                let token = popup.dialog.token;
                if let Some(token) = token {
                    self.close_nqp_token(token, DialogCloseReason::Timeout);
                }
                if fade == 0.0 {
                    self.close_nqp_popup(None);
                } else if let Some(popup) = &mut self.nqp.dialogue.popup {
                    popup.fade_started = Some(now);
                    let name = popup.dialog.window.clone();
                    self.nqp_hidden(&name, "btn_0", true);
                    self.nqp_hidden(&name, "btn_1", true);
                }
            } else {
                let frame = self
                    .content
                    .profile
                    .float("nqp.dialogue.portrait_frame")
                    .unwrap_or(0.5);
                let second = now - popup.started >= frame && now - popup.started < 2.0 * frame;
                let name = popup.dialog.window.clone();
                let (first, alternate) = self.nqp_portrait(popup.dialog.portrait);
                self.nqp_texture(&name, "img_npc", if second { alternate.or(first) } else { first });
            }
        }
        if self.nqp.dialogue.popup.is_some()
            || self.nqp_story_running()
            || self
                .nqp
                .dialogue
                .active
                .as_ref()
                .is_some_and(|active| active.content.name() == STORY)
        {
            return;
        }
        if self.familiar_speech_row().is_some() {
            return;
        }
        let Some(dialog) = self.nqp.dialogue.queue.pop_front() else {
            return;
        };
        if let Some(id) = dialog.helper_message
            && self.try_familiar_speech(id)
        {
            return;
        }
        let Some(window) = self.nqp_window(&dialog.window) else {
            if let Some(token) = dialog.token {
                self.close_nqp_token(token, DialogCloseReason::Closed);
            }
            return;
        };
        let name = &dialog.window;
        let two = dialog.choices.len() >= 2;
        let extended = dialog.choices.len() == 1;
        for (role, hidden) in [("txt_talk", extended), ("txt_talk_ext", !extended)] {
            self.nqp_set_text(
                name,
                role,
                if hidden {
                    String::new()
                } else {
                    dialog.body.clone()
                },
            );
            self.nqp_hidden(name, role, hidden);
            if !hidden {
                self.nqp_markup(name, role, Some(dialog.spans.clone()));
            }
        }
        let role = if extended { "txt_talk_ext" } else { "txt_talk" };
        if let Some(id) = self.nqp_control(name, role)
            && let Some(node) = self
                .ui
                .windows
                .window_mut(window)
                .and_then(|window| window.tree.node_mut(id))
            && let NodeKind::Text(spec) = &mut node.kind
        {
            let colours = &mut self.nqp.dialogue;
            let layout_colour = *colours.popup_layout_colours.entry(id).or_insert(spec.colour);
            spec.colour = if dialog.helper_message.is_some() {
                self.content
                    .profile
                    .int("nqp.popup.helper_colour")
                    .map_or(layout_colour, |argb| argb as u32)
            } else {
                colours.popup_colour.unwrap_or(layout_colour)
            };
            colours.popup_colour = Some(spec.colour);
        }
        let labels = if two {
            (dialog.choices.first(), dialog.choices.get(1))
        } else {
            (None, dialog.choices.first())
        };
        for (role, text) in [("btn_0", labels.0), ("btn_1", labels.1)] {
            self.nqp_hidden(name, role, text.is_none());
            self.nqp_set_text(name, role, text.cloned().unwrap_or_default());
        }
        self.nqp_texture(name, "img_npc", self.nqp_portrait(dialog.portrait).0);
        self.ui
            .windows
            .add_layout_style(window, cs_formats::layout::WindowStyle::NeverFocus);
        // UIS-023 "shown by the engine" (Q-1787): no other window hides and focus stays where it is; the popup
        // still goes in front by its own `always_on_top`.
        self.ui.windows.show_without_opening(window, true);
        if let Some(popup) = self.ui.windows.window(window) {
            let [left, top, right, bottom] = popup.rect();
            let [width, height] = self.ui.windows.viewport().map(|side| side as i32);
            let inset = popup
                .tree
                .scale()
                .pixels(self.content.profile.int("nqp.popup.bottom").unwrap_or(41) as i32);
            self.ui
                .windows
                .move_to(window, [width - (right - left), height - (bottom - top) - inset]);
        }
        self.nqp.popup_sounds.extend(dialog.sound);
        self.nqp.dialogue.popup = Some(Popup {
            window,
            dialog,
            started: now,
            fade_started: None,
        });
    }

    fn draw_nqp_dialogue(&mut self) {
        let Some(mut active) = self.nqp.dialogue.active.take() else {
            return;
        };
        let name = active.content.name();
        match &active.content {
            Content::Prompt {
                body,
                kind,
                limits: (_, _, max_len),
                ..
            } => {
                self.nqp_set_text(name, "txt_title", String::new());
                self.nqp_set_text(name, "txt_message", body.clone());
                self.nqp_set_text(name, "edit_value", String::new());
                if let Some(id) = self.nqp_control(name, "edit_value")
                    && let Some(node) = self
                        .ui
                        .windows
                        .window_mut(active.window)
                        .and_then(|window| window.tree.node_mut(id))
                    && let NodeKind::Entry(entry) = &mut node.kind
                {
                    if *kind == PromptKind::Number {
                        entry.digits = false;
                    }
                    entry.max_bytes = if *kind == PromptKind::Number {
                        20
                    } else {
                        (*max_len).into()
                    };
                }
            }
            Content::Dialogue(dialog) if name == STORY => {
                self.nqp_set_text("story_top", "str_story", dialog.body.clone());
                self.nqp_markup("story_top", "str_story", Some(dialog.spans.clone()));
                self.nqp_set_text("story_middle", "str_intro", String::new());
                let (left, right) = self.nqp_portrait(dialog.portrait);
                self.nqp_texture("story_middle", "img_left", left);
                self.nqp_texture("story_middle", "img_right", right);
                self.nqp_hidden(STORY, "txt_skip", true);
                for index in 0..2 {
                    let choice = dialog.choices.get(index);
                    self.nqp_hidden(STORY, &format!("img_{index}"), choice.is_none());
                    self.nqp_hidden(STORY, &format!("btn_{index}"), choice.is_none());
                    self.nqp_set_text(
                        STORY,
                        &format!("btn_{index}"),
                        choice.cloned().unwrap_or_default(),
                    );
                }
                self.show_nqp_story(true, true);
            }
            Content::Dialogue(dialog) if name == "quest_viewer" => {
                self.draw_dialogue_viewer(
                    dialog.quest.as_ref(),
                    dialog.portrait,
                    &dialog.body,
                    &dialog.choices,
                );
                self.nqp_markup(name, "txt_note", Some(dialog.spans.clone()));
            }
            content => {
                let (title, body, portrait, choices) = match content {
                    Content::Dialogue(dialog) => (
                        &dialog.title,
                        &dialog.body,
                        dialog.portrait,
                        dialog.choices.iter().map(String::as_str).collect::<Vec<_>>(),
                    ),
                    Content::List {
                        title,
                        body,
                        portrait,
                        choices,
                        ..
                    } => (
                        title,
                        body,
                        *portrait,
                        choices.iter().map(|(_, label)| label.as_str()).collect(),
                    ),
                    Content::Prompt { .. } => unreachable!("prompts are drawn separately"),
                };
                self.nqp_set_text(name, "txt_title", title.clone());
                self.nqp_set_text(name, "txt_talk", body.clone());
                let spans = match content {
                    Content::Dialogue(dialog) => Some(dialog.spans.clone()),
                    _ => None,
                };
                self.nqp_markup(name, "txt_talk", spans);
                // NQP-027 (Q-1938): a quest list without a portrait shows the layout's own image.
                match content {
                    Content::List { .. } if portrait == 0 => self.nqp_authored_textures(name, "img_npc"),
                    _ => self.nqp_texture(name, "img_npc", self.nqp_portrait(portrait).0),
                }
                let talk = name == TALK;
                let page_size = if talk {
                    2
                } else {
                    self.content
                        .profile
                        .int("nqp.menu.page_size")
                        .unwrap_or(10)
                        .clamp(1, 12) as usize
                };
                active.buttons = buttons(choices.len(), page_size, active.page);
                let mut last = self.nqp_control(name, "txt_talk");
                for index in 0..if talk { 2 } else { 14 } {
                    let (group, button) = menu_roles(talk, index);
                    let label = match active.buttons.get(index) {
                        Some(Button::Choice(choice)) => choices.get(*choice).map(|label| (*label).to_owned()),
                        Some(Button::Previous) => Some(
                            self.nqp_text(
                                self.content
                                    .profile
                                    .str("nqp.menu.previous")
                                    .unwrap_or("quests.menu.previous"),
                                &[],
                            ),
                        ),
                        Some(Button::Next) => Some(
                            self.nqp_text(
                                self.content
                                    .profile
                                    .str("nqp.menu.next")
                                    .unwrap_or("quests.menu.next"),
                                &[],
                            ),
                        ),
                        None => None,
                    };
                    self.nqp_hidden(name, &group, label.is_none());
                    self.nqp_hidden(name, &button, label.is_none());
                    if label.is_some() {
                        last = self.nqp_control(name, &group).or(last);
                    }
                    self.nqp_set_text(name, &button, label.unwrap_or_default());
                }
                if self.content.profile.bool("nqp.dialogue.fit").unwrap_or(true) {
                    self.fit_nqp_dialogue(name, active.window, last, !talk);
                }
            }
        }
        self.nqp.dialogue.active = Some(active);
    }

    fn fit_nqp_dialogue(&mut self, name: &str, id: WindowId, last: Option<cs_ui::NodeId>, center: bool) {
        let Some(bottom) = self.nqp_control(name, "img_bottom") else {
            return;
        };
        let Some(window) = self.ui.windows.window_mut(id) else {
            return;
        };
        let Some(tail) = last
            .and_then(|last| window.tree.node(last))
            .map(|node| node.rect[3])
        else {
            return;
        };
        let Some(image) = window.tree.node(bottom) else {
            return;
        };
        let [left, top, right, end] = image.rect;
        let new_end = tail.saturating_add(end - top);
        cs_ui::controls::image::set_rect(&mut window.tree, bottom, [left, tail, right, new_end]);
        let [left, top, right, _] = window.rect();
        self.ui
            .windows
            .set_region(id, [left, top, right, new_end.max(top)]);
        if center {
            let [width, height] = self.ui.windows.viewport().map(|side| side as i32);
            self.ui
                .windows
                .move_to(id, [(width - (right - left)) / 2, (height - (new_end - top)) / 2]);
        }
    }

    /// REF-020A (Q-1828): the portrait the capture replay's next quest lists addressed to no NPC
    /// show, from the setup's `quest_menu.portrait`; `None` keeps none.
    #[cfg(any(test, feature = "dev"))]
    pub(crate) fn set_replay_list_portrait(&mut self, portrait: Option<u32>) {
        self.nqp.dialogue.replay_list_portrait = portrait;
    }

    pub(super) fn nqp_portrait(&self, id: u32) -> (Option<String>, Option<String>) {
        let row = (id != 0)
            .then(|| self.content.tables.get("portraits")?.get(id))
            .flatten();
        let asset = |name| match row.and_then(|row| row.get(name)) {
            Some(Value::Asset(asset)) => Some(asset.to_owned()),
            _ => None,
        };
        (asset("first"), asset("second"))
    }

    /// Whether a quest pop-up is showing and not yet answered.
    pub fn quest_popup_open(&self) -> bool {
        self.nqp
            .dialogue
            .popup
            .as_ref()
            .is_some_and(|popup| popup.fade_started.is_none())
    }

    /// Closes a showing quest pop-up as its close does, then lets the next queued one start.
    pub fn close_quest_popup(&mut self) {
        self.close_nqp_popup(Some(DialogCloseReason::Closed));
        self.advance_nqp_dialogue();
    }

    /// Whether a story text overlay (NQP-051) is showing and can still be skipped.
    /// NQP-051's story windows are showing (intro, dialogue or closing fade); they take every key press.
    pub fn story_windows_shown(&self) -> bool {
        self.nqp.dialogue.story_visible()
    }

    /// A story dialogue is showing, which only one of its choices ends (NQP-051).
    pub fn story_dialogue_shown(&self) -> bool {
        self.nqp.dialogue.story_dialogue_running()
    }

    pub fn story_overlay_skippable(&self) -> bool {
        self.nqp.dialogue.story_overlay.is_some() && self.nqp.dialogue.story_closing.is_none()
    }

    /// Skips a showing story text overlay as Escape or a click on it does.
    pub fn skip_story_overlay(&mut self) {
        if self.story_overlay_skippable() {
            self.fade_nqp_story();
        }
    }

    pub(super) fn nqp_dialogue_input(&mut self, frame: &UiFrame, escape: Option<WindowId>) {
        if self.nqp.dialogue.overlay_running() {
            if self.nqp.dialogue.story_closing.is_none()
                && (escape.is_some_and(|id| Some(id) == self.nqp_window(STORY)) || frame.input.left.press)
            {
                self.fade_nqp_story();
            }
            return;
        }
        if let Some(popup) = &self.nqp.dialogue.popup
            && popup.fade_started.is_none()
        {
            let choices = popup.dialog.choices.len();
            let name = popup.dialog.window.as_str();
            let choice = if choices >= 2 && self.nqp_clicked(frame, name, "btn_0") {
                Some(0)
            } else if choices > 0 && self.nqp_clicked(frame, name, "btn_1") {
                Some(u8::from(choices >= 2))
            } else {
                None
            };
            if let Some(choice) = choice {
                let token = popup.dialog.token;
                let next = popup
                    .dialog
                    .follow
                    .get(usize::from(choice))
                    .copied()
                    .filter(|&id| id != 0);
                if token.is_none_or(|token| {
                    self.nqp_send(ClientMessage::NpcAnswer {
                        token,
                        choice,
                        pick: None,
                    })
                }) {
                    if let Some(popup) = &mut self.nqp.dialogue.popup {
                        popup.fade_started = Some(self.time.now);
                    }
                    if let Some(next) = next {
                        self.enqueue_helper_row(next);
                    }
                }
            }
        }
        let Some(active) = &self.nqp.dialogue.active else {
            return;
        };
        let name = active.content.name();
        let escaped = escape == Some(active.window);
        if (escaped
            && name != STORY
            && (name != PROMPT || self.content.profile.bool("nqp.prompt.escape").unwrap_or(true)))
            || self.nqp_clicked(frame, name, "btn_close")
            || self.nqp_clicked(frame, name, "btn_hide")
            || self.nqp_clicked(frame, name, "group_bottom/btn_close")
            || (name == PROMPT && self.nqp_clicked(frame, name, "btn_cancel"))
        {
            self.close_nqp_dialogue(true);
            return;
        }
        if let Content::Prompt {
            token, kind, limits, ..
        } = &active.content
        {
            let Some(node) = self.nqp_control(name, "edit_value") else {
                return;
            };
            if self.nqp_clicked(frame, name, "btn_ok") || frame.events.contains(&UiEvent::Submit { node }) {
                let value = self
                    .ui
                    .windows
                    .window(active.window)
                    .and_then(|window| window.tree.node(node))
                    .and_then(|node| node.text.as_deref())
                    .unwrap_or_default();
                if let Some((number, text)) = prompt_answer(*kind, *limits, value)
                    && self.nqp_send(ClientMessage::NpcPromptAnswer {
                        token: *token,
                        number,
                        text,
                    })
                {
                    self.close_nqp_dialogue(false);
                }
            }
            return;
        }
        let action = if matches!(name, STORY | "quest_viewer") {
            (0..2)
                .find(|index| {
                    let role = if name == STORY {
                        format!("btn_{index}")
                    } else {
                        format!("group_bottom/btn_menu_{index}")
                    };
                    self.nqp_clicked(frame, name, &role)
                })
                .map(Button::Choice)
        } else {
            active.buttons.iter().enumerate().find_map(|(index, button)| {
                self.nqp_clicked(frame, name, &menu_roles(name == TALK, index).1)
                    .then_some(*button)
            })
        };
        match action {
            Some(Button::Previous | Button::Next) => {
                if let Some(active) = &mut self.nqp.dialogue.active {
                    active.page = if action == Some(Button::Previous) {
                        active.page.saturating_sub(1)
                    } else {
                        active.page + 1
                    };
                    self.draw_nqp_dialogue();
                }
            }
            Some(Button::Choice(choice)) => {
                let request = match &active.content {
                    Content::Dialogue(dialog) if choice < dialog.choices.len() => {
                        let pick = self.nqp.quests.pick();
                        if choice == 0 && dialog.style == DialogStyle::ViewerPick && pick.is_none() {
                            self.nqp_info(self.nqp_text("quests.pick_first", &[]), 0xffff_ffff);
                            return;
                        }
                        let Some(token) = dialog.token else { return };
                        ClientMessage::NpcAnswer {
                            token,
                            choice: choice as u8,
                            pick: (dialog.style == DialogStyle::ViewerPick && choice == 0)
                                .then_some(pick)
                                .flatten(),
                        }
                    }
                    Content::List { npc, choices, .. } => {
                        let Some((quest, _)) = choices.get(choice) else {
                            return;
                        };
                        ClientMessage::NpcQuestChoose {
                            npc: *npc,
                            quest: *quest,
                        }
                    }
                    _ => return,
                };
                let story = name == STORY;
                if self.nqp_send(request) {
                    if story {
                        self.nqp.dialogue.active = None;
                        self.fade_nqp_story();
                    } else {
                        self.close_nqp_dialogue(false);
                    }
                }
            }
            None => {}
        }
    }
}

fn menu_roles(talk: bool, index: usize) -> (String, String) {
    if talk {
        (format!("group_{index}"), format!("btn_normal_{index}"))
    } else {
        (format!("group_menu_{index}"), format!("btn_{index}"))
    }
}

fn prompt_answer(
    kind: PromptKind,
    (min, max, max_len): (i64, i64, u8),
    value: &str,
) -> Option<(Option<i64>, Option<String>)> {
    match kind {
        PromptKind::Number => {
            let number = value.parse().ok()?;
            (value.len() <= 20 && (min..=max).contains(&number)).then_some((Some(number), None))
        }
        PromptKind::Text => {
            (!value.is_empty() && value.len() <= usize::from(max_len)).then(|| (None, Some(value.to_owned())))
        }
    }
}

impl FrontRuntime {
    fn enqueue_popup(&mut self, dialog: Dialog) {
        let at = self
            .nqp
            .dialogue
            .queue
            .partition_point(|other| other.priority <= dialog.priority);
        self.nqp.dialogue.queue.insert(at, dialog);
    }

    /// The events of the queued and shown helper messages, in queue order, the shown one last.
    #[cfg(test)]
    pub(super) fn queued_helper_events(&self) -> Vec<String> {
        self.queued_helper_dialogs()
            .filter_map(|dialog| dialog.event.clone())
            .collect()
    }

    /// The `helper_messages` rows queued and shown, in the same order.
    #[cfg(test)]
    pub(super) fn queued_helper_messages(&self) -> Vec<u32> {
        self.queued_helper_dialogs()
            .filter_map(|dialog| dialog.helper_message)
            .collect()
    }

    #[cfg(test)]
    fn queued_helper_dialogs(&self) -> impl Iterator<Item = &Dialog> {
        self.nqp
            .dialogue
            .queue
            .iter()
            .chain(self.nqp.dialogue.popup.as_ref().map(|popup| &popup.dialog))
            .filter(|dialog| dialog.helper_message.is_some())
    }

    pub(super) fn clear_nqp_helper_queue(&mut self) {
        self.nqp.dialogue.milestones.clear();
        self.remove_nqp_helper_event(None);
    }

    fn remove_nqp_helper_event(&mut self, event: Option<&str>) {
        let matches = |dialog: &Dialog| {
            dialog.helper_message.is_some() && event.is_none_or(|name| dialog.event.as_deref() == Some(name))
        };
        self.nqp.dialogue.queue.retain(|dialog| !matches(dialog));
        if self
            .nqp
            .dialogue
            .popup
            .as_ref()
            .is_some_and(|popup| matches(&popup.dialog))
        {
            self.close_nqp_popup(None);
        }
        if let Some(id) = self.familiar_speech_row()
            && event.is_none_or(|name| self.helper_event(id) == Some(name))
        {
            self.clear_own_familiar_speech();
        }
    }

    fn helper_event(&self, id: u32) -> Option<&str> {
        match self.content.tables.get("helper_messages")?.get(id)?.get("event") {
            Some(Value::Str(event)) => Some(event),
            _ => None,
        }
    }

    fn prepare_nqp_helper_event(&mut self, event: &str) -> bool {
        use crate::m10::{field, profile_str};
        let removals: Vec<_> = self
            .content
            .profile
            .list("nqp.helper.removes")
            .unwrap_or_default()
            .iter()
            .filter_map(|row| {
                if field(row, "event").and_then(profile_str) != Some(event) {
                    return None;
                }
                field(row, "removes").and_then(profile_str).map(str::to_owned)
            })
            .collect();
        for removes in removals {
            self.remove_nqp_helper_event(Some(&removes));
        }
        if !self.nqp_helper_allowed() {
            return false;
        }
        let listed = |name| {
            self.content
                .profile
                .list(name)
                .unwrap_or_default()
                .iter()
                .any(|value| profile_str(value) == Some(event))
        };
        let muted = self
            .settings
            .value("helper.mute_messages")
            .and_then(toml::Value::as_bool)
            == Some(true);
        if muted && !listed("nqp.helper.always") {
            return false;
        }
        let contains_event = |dialog: &Dialog| dialog.event.as_deref() == Some(event);
        !listed("nqp.helper.once_queued")
            || !(self.nqp.dialogue.queue.iter().any(contains_event)
                || self
                    .nqp
                    .dialogue
                    .popup
                    .as_ref()
                    .is_some_and(|popup| contains_event(&popup.dialog))
                || self
                    .familiar_speech_row()
                    .is_some_and(|id| self.helper_event(id) == Some(event)))
    }

    pub(crate) fn enqueue_helper_event(&mut self, event: &str, key: Option<i32>) {
        if self.familiar_event_withheld(event) || !self.prepare_nqp_helper_event(event) {
            return;
        }
        let candidates: Vec<_> = self
            .content
            .tables
            .get("helper_messages")
            .into_iter()
            .flat_map(|table| table.rows())
            .filter(|row| {
                matches!(row.get("event"), Some(Value::Str(name)) if name == event)
                    && key.is_none_or(
                        |key| matches!(row.get("key"), Some(Value::Int(value)) if value == i64::from(key)),
                    )
                    && self.helper_filters(*row)
            })
            .filter_map(|row| match row.get("id") {
                Some(Value::UInt(id)) => Some(id as u32),
                _ => None,
            })
            .collect();
        let index = if candidates.len() > 1 {
            self.hud
                .as_mut()
                .map_or(0, |hud| hud.random.integer(candidates.len() as u32) as usize)
        } else {
            0
        };
        if let Some(&id) = candidates.get(index) {
            self.enqueue_helper_row(id);
        }
    }

    fn helper_filters(&self, row: cs_formats::table::RowRef<'_>) -> bool {
        let Some(player) = &self.player else { return false };
        let player_zone = player.zone;
        let player = &player.character.summary;
        let range = |field, value: Option<u64>, wrap| {
            let Some(Value::List(values)) = row.get(field) else {
                return true;
            };
            let [Value::UInt(min), Value::UInt(max)] = values.as_slice() else {
                return false;
            };
            (*min == 0 && *max == 0)
                || value.is_some_and(|value| {
                    if wrap && min > max {
                        value >= *min || value <= *max
                    } else {
                        (*min..=*max).contains(&value)
                    }
                })
        };
        let wall_clock = self.nqp.clock.map(|clock| clock.weekday_hour(self.time.now));
        (!matches!(row.get("speaker"), Some(Value::Enum { name: "pet", .. }))
            || self.familiar_speaker(row).is_some())
            && !matches!(row.get("nations"), Some(Value::List(nations))
                if !nations.is_empty() && !nations.contains(&Value::UInt(u64::from(player.nation))))
            && !matches!(row.get("zone"), Some(Value::UInt(zone)) if zone != 0 && zone != u64::from(player_zone))
            && range("levels", Some(u64::from(player.level)), false)
            && range("hours", wall_clock.map(|(_, hour)| hour), true)
            && !matches!(row.get("weekday"), Some(Value::UInt(day)) if day < 7
                && Some(day) != wall_clock.map(|(weekday, _)| weekday))
    }

    fn enqueue_helper_row(&mut self, id: u32) {
        let Some(row) = self
            .content
            .tables
            .get("helper_messages")
            .and_then(|table| table.get(id))
        else {
            return;
        };
        let Some(Value::Text(text)) = row.get("text") else {
            return;
        };
        let nation = self
            .player
            .as_ref()
            .map_or(0, |player| player.character.summary.nation);
        let portraits = match row.get("portraits") {
            Some(Value::List(rows)) => rows,
            _ => Vec::new(),
        };
        let portrait = [nation, 0]
            .into_iter()
            .find_map(|nation| {
                portraits.iter().find_map(|row| {
                    let mut fields = row.record_fields()?;
                    let Some(Value::UInt(country)) =
                        fields.find_map(|(field, value)| (field == "nation").then_some(value))
                    else {
                        return None;
                    };
                    if *country != u64::from(nation) {
                        return None;
                    }
                    match row
                        .record_fields()?
                        .find_map(|(field, value)| (field == "portrait").then_some(value))
                    {
                        Some(Value::UInt(portrait)) => Some(*portrait as u32),
                        _ => None,
                    }
                })
            })
            .unwrap_or_default();
        let mut choices = Vec::new();
        let mut follow = Vec::new();
        if let Some(Value::List(answers)) = row.get("answers") {
            for answer in answers {
                let Some(fields) = answer.record_fields() else {
                    continue;
                };
                let (mut label, mut next) = (None, 0);
                for (field, value) in fields {
                    match (field, value) {
                        ("label", Value::Text(text)) => label = Some(self.nqp_personal(text, &[])),
                        ("next", Value::UInt(id)) => next = *id as u32,
                        _ => {}
                    }
                }
                if let Some(label) = label {
                    choices.push(label);
                    follow.push(next);
                }
            }
        }
        let max = self
            .content
            .profile
            .float("nqp.popup.max_time_helper")
            .unwrap_or(30.0);
        let duration = match row.get("time") {
            Some(Value::F32(seconds)) if seconds > 0.0 => f64::from(seconds).min(max),
            _ => max,
        };
        let priority = match row.get("priority") {
            Some(Value::UInt(priority)) => priority as u8,
            _ => 5,
        };
        let event = match row.get("event") {
            Some(Value::Str(event)) => Some(event.to_owned()),
            _ => None,
        };
        let sound = match row.get("sound") {
            Some(Value::UInt(id)) if id > 0 => Some(id as u32),
            _ => None,
        };
        let dialog = Dialog {
            helper_message: Some(id),
            token: None,
            style: DialogStyle::Popup,
            window: POPUP.into(),
            title: String::new(),
            body: self.nqp_personal(text, &[]),
            spans: self.nqp_spans(text, &[]),
            portrait,
            choices,
            quest: None,
            duration,
            priority,
            event,
            follow,
            sound,
        };
        self.enqueue_popup(dialog);
    }

    pub(crate) fn nqp_milestone(&mut self) {
        let Some(player) = &self.player else { return };
        let current = (
            u64::from(player.character.summary.level),
            player.character.experience,
        );
        let passed: Vec<_> = self
            .content
            .tables
            .get("helper_messages")
            .into_iter()
            .flat_map(|table| table.rows())
            .filter_map(|row| {
                let (
                    Some(Value::Str("milestone")),
                    Some(Value::UInt(id)),
                    Some(Value::List(levels)),
                    Some(Value::UInt(experience)),
                ) = (
                    row.get("event"),
                    row.get("id"),
                    row.get("levels"),
                    row.get("experience"),
                )
                else {
                    return None;
                };
                let [Value::UInt(level), _] = levels.as_slice() else {
                    return None;
                };
                let id = id as u32;
                ((*level, experience) <= current
                    && !self.nqp.dialogue.milestones.contains(&id)
                    && self.helper_filters(row))
                .then_some((id, matches!(row.get("suppressed"), Some(Value::Bool(true)))))
            })
            .collect();
        self.nqp
            .dialogue
            .milestones
            .extend(passed.iter().map(|(id, _)| *id));
        if let Some((id, false)) = passed.into_iter().max_by_key(|(id, _)| *id)
            && self.prepare_nqp_helper_event("milestone")
        {
            self.enqueue_helper_row(id);
        }
    }
    pub(in crate::front) fn nqp_chat_keyword(&mut self, text: &str) {
        let text = text.to_lowercase();
        let rows: Vec<_> = self
            .content
            .tables
            .get("helper_keywords")
            .into_iter()
            .flat_map(|table| table.rows())
            .filter_map(|row| {
                let (Some(Value::Str(word)), Some(Value::Int(key)), Some(Value::UInt(chance))) =
                    (row.get("word"), row.get("key"), row.get("chance"))
                else {
                    return None;
                };
                text.contains(&word.to_lowercase())
                    .then_some((key as i32, chance as u32))
            })
            .collect();
        let Some(hud) = &mut self.hud else { return };
        let keys: Vec<_> = rows
            .into_iter()
            .filter_map(|(key, chance)| (hud.random.integer(100) < chance).then_some(key))
            .collect();
        if let Some(&key) = keys.get(hud.random.integer(keys.len().max(1) as u32) as usize) {
            self.enqueue_helper_event("chat_keyword", Some(key));
        }
    }
}

impl FrontRuntime {
    pub(super) fn start_nqp_intro(&mut self) {
        if std::mem::replace(&mut self.nqp.dialogue.intro_checked, true) {
            return;
        }
        if self.nqp_story_running() || self.nqp.dialogue.active.is_some() {
            return;
        }
        use crate::m10::{field, profile_str};
        use cs_profile::ProfileValue;
        let Some(row) = self.content.profile.get("nqp.intro") else {
            return;
        };
        let Some(ProfileValue::Int(quest)) = field(row, "quest") else {
            return;
        };
        if self.nqp.quests.record(*quest as u32).is_some() {
            return;
        }
        let string = |key| field(row, key).and_then(profile_str);
        let (Some(text), Some(left), Some(right)) = (string("text"), string("left"), string("right")) else {
            return;
        };
        let (Some(ProfileValue::Float(rate)), Some(ProfileValue::Float(hold))) =
            (field(row, "rate"), field(row, "hold"))
        else {
            return;
        };
        let text = self.nqp_personal(text, &[]);
        let mut units = Vec::new();
        let mut rest = text.as_str();
        while !rest.is_empty() {
            if let Some(tail) = rest.strip_prefix("<br>") {
                units.push("<br>".to_owned());
                rest = tail;
            } else if let Some(ch) = rest.chars().next() {
                units.push(ch.to_string());
                rest = rest.get(ch.len_utf8()..).unwrap_or_default();
            }
        }
        self.nqp.dialogue.story_overlay = Some(Story::Intro {
            text: units,
            index: 0,
            elapsed: 0.0,
            rate: *rate as f32,
            remaining: *hold as f32,
            hold: *hold as f32,
            left: left.to_owned(),
            right: right.to_owned(),
            shown: false,
        });
    }

    fn show_nqp_story(&mut self, middle: bool, choices: bool) {
        self.remember_story_focus();
        let windows = STORY_WINDOWS.map(|name| self.nqp_window(name));
        if !choices {
            self.nqp_hidden(STORY, "txt_skip", false);
            for index in 0..2 {
                self.nqp_hidden(STORY, &format!("btn_{index}"), true);
                self.nqp_hidden(STORY, &format!("img_{index}"), true);
            }
        }
        for (index, id) in windows
            .into_iter()
            .enumerate()
            .filter_map(|(index, id)| id.map(|id| (index, id)))
        {
            if index == 1 && !middle {
                self.ui.windows.hide_immediately(id);
            } else if index == 2 {
                self.ui.windows.show_without_opening(id, true);
            } else {
                self.ui.windows.show_passive(id);
            }
        }
    }

    fn hide_nqp_story(&mut self) {
        self.nqp.dialogue.story_overlay = None;
        self.nqp.dialogue.story_closing = None;
        for name in STORY_WINDOWS {
            if let Some(id) = self.nqp_window(name) {
                self.ui.windows.hide_without_refocus(id);
            }
        }
    }

    fn fade_nqp_story(&mut self) {
        self.nqp.dialogue.story_closing = Some((self.time.now, 0.8));
    }

    pub(super) fn nqp_story_opacity(&self) -> [Option<(WindowId, f32)>; 3] {
        STORY_WINDOWS.map(|name| {
            let (start, duration) = self.nqp.dialogue.story_closing?;
            Some((
                self.nqp_window(name)?,
                if duration > 0.0 {
                    (1.0 - (self.time.now - start) / duration) as f32
                } else {
                    0.0
                },
            ))
        })
    }

    fn advance_nqp_story(&mut self) {
        if let Some((start, duration)) = self.nqp.dialogue.story_closing {
            if self.time.now - start >= duration {
                self.hide_nqp_story();
                if let Some(dialog) = self.nqp.dialogue.story_waiting.take() {
                    self.open_nqp_dialogue(Content::Dialogue(dialog));
                }
            }
            return;
        }
        let Some(mut story) = self.nqp.dialogue.story_overlay.take() else {
            return;
        };
        let mut done = false;
        match &mut story {
            Story::Intro {
                text,
                index,
                elapsed,
                rate,
                remaining,
                hold,
                left,
                right,
                shown,
            } => {
                if !*shown {
                    self.nqp_set_text("story_middle", "str_intro", String::new());
                    self.nqp_set_text("story_top", "str_story", String::new());
                    self.nqp_texture("story_middle", "img_left", Some(left.clone()));
                    self.nqp_texture("story_middle", "img_right", Some(right.clone()));
                    self.show_nqp_story(true, false);
                    *shown = true;
                } else {
                    *elapsed += self.time.dt;
                    *remaining -= self.time.dt;
                    if *elapsed >= *rate && *index < text.len() {
                        *elapsed = 0.0;
                        *index += 1;
                        self.nqp_set_text(
                            "story_middle",
                            "str_intro",
                            text.iter().take(*index).map(String::as_str).collect(),
                        );
                        if *index < text.len() {
                            *remaining = *hold;
                        }
                    }
                    done = *remaining <= 0.0;
                }
            }
        }
        self.nqp.dialogue.story_overlay = Some(story);
        if done {
            self.fade_nqp_story();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t_nqp_03_menu_pages_keep_wire_indices() {
        for count in [1, 2, 10] {
            assert_eq!(
                buttons(count, 10, 0),
                (0..count).map(Button::Choice).collect::<Vec<_>>()
            );
        }
        for count in [11, 12] {
            assert_eq!(buttons(count, 10, 0).last(), Some(&Button::Next));
            assert_eq!(
                buttons(count, 10, 1),
                [Button::Previous]
                    .into_iter()
                    .chain((10..count).map(Button::Choice))
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(
            buttons(12, 4, 1),
            [
                Button::Previous,
                Button::Choice(4),
                Button::Choice(5),
                Button::Choice(6),
                Button::Choice(7),
                Button::Next
            ]
        );
    }

    use crate::session::npc::NpcQuest;

    /// `npc_dialogue_menu` with a title, text, portrait image and 14 choice groups, each holding its button.
    fn menu_layout() -> String {
        let mut layout = String::from(
            "[[root.children]]\nid='txt_title'\nkind='text'\nrect=[0,0,200,16]\nfont={role='ui',size=12}\n\
             [[root.children]]\nid='txt_talk'\nkind='text'\nrect=[0,16,200,40]\nfont={role='ui',size=12}\n\
             [[root.children]]\nid='img_npc'\nkind='image'\nrect=[200,0,240,40]\n",
        );
        for index in 0..14 {
            let top = 40 + index * 16;
            layout.push_str(&format!(
                "[[root.children]]\nkind='window'\nid='group_menu_{index}'\nrect=[0,{top},200,{}]\n\
                 [[root.children.children]]\nkind='button'\nid='btn_{index}'\nrect=[0,0,160,16]\n",
                top + 16
            ));
        }
        layout
    }

    /// A runtime with quests 1 to 40 (titled `Q<id>`, `list_order` falling as the id rises), quest 41 whose title is
    /// empty, portrait 3 and the menu window open.
    fn menu_front() -> FrontRuntime {
        menu_front_with(&menu_layout())
    }

    /// [`menu_front`] with the window layout `layout`.
    fn menu_front_with(layout: &str) -> FrontRuntime {
        let quests: String = (1..=41)
            .map(|id| format!("[[row]]\nid={id}\ntitle='fx.q{id}'\nlist_order={}\n", 100 - id))
            .collect();
        let strings: String = (1..=40)
            .map(|id| format!("'fx.q{id}'='Q{id}'\n"))
            .chain(["'fx.q41'=''\n'fx.greet'='Pick one'\n".to_owned()])
            .collect();
        let (mut front, _) = super::super::helper_tests::front_with(
            "",
            "[nqp.quests]\nskip_single=false",
            &[
                ("quests", quests.as_str()),
                ("portraits", "[[row]]\nid=3\nfirst='tex/portrait-list.ktx2'\n"),
            ],
            &[(MENU, layout)],
            &strings,
        );
        front.ui.windows.create(MENU, 1).unwrap();
        front
    }

    fn quest_list(npc: EntityId, quests: &[u32], extra: &[u32]) -> ServerMessage {
        let entries = |ids: &[u32]| {
            ids.iter()
                .map(|&quest| NpcQuest { quest, status: None })
                .collect::<Vec<_>>()
        };
        ServerMessage::NpcQuestList {
            npc,
            title: None,
            text: cs_formats::strings::StringId("fx.greet".into()),
            args: vec![],
            quests: entries(quests),
            more: false,
            extra: entries(extra),
            portrait: 0,
        }
    }

    /// [`quest_list`] with the trailing `portrait` (Q-1938).
    fn quest_list_with_portrait(npc: EntityId, quests: &[u32], portrait: u32) -> ServerMessage {
        let mut list = quest_list(npc, quests, &[]);
        if let ServerMessage::NpcQuestList { portrait: field, .. } = &mut list {
            *field = portrait;
        }
        list
    }

    /// The shown menu choices' labels, in button order.
    fn labels(front: &FrontRuntime) -> Vec<String> {
        let window = front.ui.windows.window(front.nqp_window(MENU).unwrap()).unwrap();
        (0..14)
            .filter_map(|index| {
                let group = front.nqp_control(MENU, &format!("group_menu_{index}"))?;
                let button = front.nqp_control(MENU, &format!("btn_{index}"))?;
                let shown = !window.tree.node(group)?.hidden;
                let label = window.tree.node(button)?.text.clone().unwrap_or_default();
                shown.then_some(label)
            })
            .collect()
    }

    /// The `img_npc` texture, when shown.
    fn portrait(front: &FrontRuntime) -> Option<String> {
        let window = front.ui.windows.window(front.nqp_window(MENU).unwrap()).unwrap();
        let node = window
            .tree
            .node(front.nqp_control(MENU, "img_npc").unwrap())
            .unwrap();
        match &node.kind {
            NodeKind::Image { texture, .. } if !node.hidden => texture.clone(),
            _ => None,
        }
    }

    /// Clicks the menu's `btn_<index>`.
    fn click(front: &mut FrontRuntime, index: usize) {
        let node = front.nqp_control(MENU, &format!("btn_{index}")).unwrap();
        let frame = UiFrame {
            events: vec![UiEvent::Click { node }],
            ..Default::default()
        };
        front.nqp_dialogue_input(&frame, None);
    }

    fn titles(ids: impl IntoIterator<Item = u32>) -> Vec<String> {
        ids.into_iter().map(|id| format!("Q{id}")).collect()
    }

    /// REF-020A (Q-1828): a quest list addressed to no NPC shows the replay setup's portrait; without one, or for a
    /// list at an NPC, `img_npc` stays empty as before.
    #[test]
    fn q1828_npcless_list_shows_the_replay_portrait_only_when_set() {
        let mut front = menu_front();
        front.observe_nqp_dialogue(&quest_list(0, &[1, 2], &[]));
        assert_eq!(portrait(&front), None);
        front.set_replay_list_portrait(Some(3));
        front.observe_nqp_dialogue(&quest_list(0, &[1, 2], &[]));
        assert_eq!(portrait(&front).as_deref(), Some("tex/portrait-list.ktx2"));
        front.observe_nqp_dialogue(&quest_list(12, &[1, 2], &[]));
        assert_eq!(portrait(&front), None);
        front.set_replay_list_portrait(None);
        front.observe_nqp_dialogue(&quest_list(0, &[1, 2], &[]));
        assert_eq!(portrait(&front), None);
    }

    /// NQP-027 (Q-1938): a quest list without a portrait (0, or absent) shows the layout's own `img_npc` image; with
    /// one, that portrait. The list addressed to no NPC without a replay portrait does the same.
    #[test]
    fn q1938_quest_list_without_a_portrait_shows_the_layouts_own_image() {
        let layout = menu_layout().replace(
            "id='img_npc'\nkind='image'\n",
            "id='img_npc'\nkind='image'\ntexture='tex/layout-npc.ktx2'\n",
        );
        let mut front = menu_front_with(&layout);
        front.observe_nqp_dialogue(&quest_list_with_portrait(12, &[1, 2], 0));
        assert_eq!(portrait(&front).as_deref(), Some("tex/layout-npc.ktx2"));
        front.observe_nqp_dialogue(&quest_list_with_portrait(12, &[1, 2], 3));
        assert_eq!(portrait(&front).as_deref(), Some("tex/portrait-list.ktx2"));
        front.observe_nqp_dialogue(&quest_list_with_portrait(0, &[1, 2], 0));
        assert_eq!(portrait(&front).as_deref(), Some("tex/layout-npc.ktx2"));
    }

    /// NQP-027 (Q-1938): a quest list at an NPC shows its `portrait` in `img_npc` as NQP-024 does; 0 or an unknown
    /// id leaves `img_npc` empty, and the replay setup's portrait (Q-1828) does not apply to it.
    #[test]
    fn q1938_npc_quest_list_shows_its_portrait() {
        let mut front = menu_front();
        front.observe_nqp_dialogue(&quest_list_with_portrait(12, &[1, 2], 3));
        assert_eq!(portrait(&front).as_deref(), Some("tex/portrait-list.ktx2"));
        front.observe_nqp_dialogue(&quest_list_with_portrait(12, &[1, 2], 0));
        assert_eq!(portrait(&front), None);
        front.observe_nqp_dialogue(&quest_list_with_portrait(12, &[1, 2], 99));
        assert_eq!(portrait(&front), None);
        front.set_replay_list_portrait(Some(3));
        front.observe_nqp_dialogue(&quest_list_with_portrait(12, &[1, 2], 0));
        assert_eq!(portrait(&front), None);
        // The list addressed to no NPC keeps the replay setup's portrait.
        front.observe_nqp_dialogue(&quest_list_with_portrait(0, &[1, 2], 0));
        assert_eq!(portrait(&front).as_deref(), Some("tex/portrait-list.ktx2"));
    }

    /// The `img_npc` frame `index`'s texture and normalised uv as drawn: the uv divided by `size`, the texture's
    /// level-0 size, when it counts texels.
    fn frame_drawn(front: &FrontRuntime, index: usize, size: [u32; 2]) -> (Option<String>, [f32; 4]) {
        let window = front.ui.windows.window(front.nqp_window(MENU).unwrap()).unwrap();
        let image = front.nqp_control(MENU, "img_npc").unwrap();
        let frame = window.tree.node(image).unwrap().children()[index];
        let quad = window.tree.image_quad(frame, u32::MAX).unwrap();
        let [width, height] = size.map(|side| side as f32);
        let uv = match quad.texture {
            cs_ui::draw::UiTexture::MappedAsset { .. } => quad.uv,
            _ => {
                let [u0, v0, u1, v1] = quad.uv;
                [u0 / width, v0 / height, u1 / width, v1 / height]
            }
        };
        (quad.texture.asset_id().map(str::to_owned), uv)
    }

    /// LAY-022 (Q-1942): an animated `img_npc` whose two frames are authored with 256 × 256 textures, the first drawn
    /// whole and the second's left half, shows a smaller or larger portrait the same way: each frame keeps its uv's
    /// fraction of its authored texture, so the portrait fills the rect rather than repeating. A list without a
    /// portrait puts each frame's own texture back, drawn with its authored texels.
    #[test]
    fn q1942_animated_portrait_frames_keep_their_authored_fraction() {
        let layout = menu_layout().replace(
            "id='img_npc'\nkind='image'\nrect=[200,0,240,40]\n",
            "id='img_npc'\nkind='image'\nrect=[200,0,456,256]\nanimated=true\nfps=2\n\
             [[root.children.children]]\nkind='image'\nrect=[0,0,256,256]\ntexture='tex/frame-a.ktx2'\n\
             uv=[0,0,256,256]\n\
             [[root.children.children]]\nkind='image'\nrect=[0,0,256,256]\ntexture='tex/frame-b.ktx2'\n\
             uv=[0,0,128,256]\n",
        );
        let mut front = menu_front_with(&layout);
        front.content.image_sizes = std::sync::Arc::new(
            [("tex/frame-a.ktx2", [256, 256]), ("tex/frame-b.ktx2", [256, 256])]
                .map(|(id, size)| (id.to_owned(), size))
                .into(),
        );
        let portrait = Some("tex/portrait-list.ktx2".to_owned());
        // The portrait's own size does not matter: the same fraction fills the rect, smaller or larger.
        for size in [[64, 64], [512, 1024]] {
            front.observe_nqp_dialogue(&quest_list_with_portrait(12, &[1, 2], 3));
            assert_eq!(
                frame_drawn(&front, 0, size),
                (portrait.clone(), [0.0, 0.0, 1.0, 1.0])
            );
            assert_eq!(
                frame_drawn(&front, 1, size),
                (portrait.clone(), [0.0, 0.0, 0.5, 1.0])
            );
        }
        front.observe_nqp_dialogue(&quest_list_with_portrait(12, &[1, 2], 0));
        let window = front.ui.windows.window(front.nqp_window(MENU).unwrap()).unwrap();
        let image = front.nqp_control(MENU, "img_npc").unwrap();
        assert!(!window.tree.node(image).unwrap().hidden);
        for (index, texture, uv) in [
            (0, "tex/frame-a.ktx2", [0.0, 0.0, 256.0, 256.0]),
            (1, "tex/frame-b.ktx2", [0.0, 0.0, 128.0, 256.0]),
        ] {
            let frame = window.tree.node(image).unwrap().children()[index];
            let quad = window.tree.image_quad(frame, u32::MAX).unwrap();
            assert_eq!(
                (quad.texture, quad.uv),
                (cs_ui::draw::UiTexture::Asset(texture.into()), uv)
            );
        }
    }

    /// NQP-027 (Q-1828): `extra` follows `quests`, so a list of 64 entries (repeats included) pages ten at a time
    /// through seven pages; Next page shows only while entries remain, and the list addressed to no NPC keeps the
    /// server's order although `list_order` falls as the id rises.
    #[test]
    fn q1828_extra_entries_follow_quests_and_page_ten_at_a_time() {
        let mut front = menu_front();
        let quests: Vec<u32> = (1..=32).collect();
        let extra: Vec<u32> = (33..=40).chain(33..=40).chain(1..=16).collect();
        front.observe_nqp_dialogue(&quest_list(0, &quests, &extra));
        let all: Vec<u32> = quests.iter().chain(&extra).copied().collect();
        assert_eq!(all.len(), 64);
        let next = front.nqp_text("quests.menu.next", &[]);
        let previous = front.nqp_text("quests.menu.previous", &[]);
        for page in 0..7 {
            let shown = labels(&front);
            let start = page * 10;
            let end = (start + 10).min(all.len());
            let mut expected = Vec::new();
            if page > 0 {
                expected.push(previous.clone());
            }
            expected.extend(titles(all[start..end].iter().copied()));
            if end < all.len() {
                expected.push(next.clone());
            }
            assert_eq!(shown, expected, "page {page}");
            if page < 6 {
                click(&mut front, shown.len() - 1);
            }
        }
        // The last page (4 entries) offers no Next page.
        assert!(!labels(&front).contains(&next));
        // At an NPC the list is still sorted by `list_order`.
        front.observe_nqp_dialogue(&quest_list(12, &[1, 2, 3], &[]));
        assert_eq!(labels(&front), titles([3, 2, 1]));
    }

    /// NQP-027 (Q-1828): a page that ends the list offers no Next page, also when it is full.
    #[test]
    fn q1828_a_full_last_page_offers_no_next_page() {
        let mut front = menu_front();
        let quests: Vec<u32> = (1..=20).collect();
        front.observe_nqp_dialogue(&quest_list(0, &quests, &[]));
        let next = front.nqp_text("quests.menu.next", &[]);
        assert_eq!(labels(&front).last(), Some(&next));
        click(&mut front, 10);
        let mut expected = vec![front.nqp_text("quests.menu.previous", &[])];
        expected.extend(titles(11..=20));
        assert_eq!(labels(&front), expected);
    }

    /// NQP-027 (Q-1828): a quest whose title is empty in the client's language stays listed, with an empty label.
    #[test]
    fn q1828_an_untitled_quest_is_listed_with_an_empty_label() {
        let mut front = menu_front();
        front.observe_nqp_dialogue(&quest_list(0, &[1, 41, 2], &[]));
        assert_eq!(labels(&front), ["Q1", "", "Q2"]);
    }

    #[test]
    fn t_nqp_03_prompt_checks_numeric_bounds_and_utf8_bytes() {
        assert_eq!(
            prompt_answer(PromptKind::Number, (-3, 2, 0), "-3"),
            Some((Some(-3), None))
        );
        assert_eq!(prompt_answer(PromptKind::Number, (-3, 2, 0), "3"), None);
        assert!(prompt_answer(PromptKind::Text, (0, 0, 2), "é").is_some());
        assert_eq!(prompt_answer(PromptKind::Text, (0, 0, 2), "éé"), None);
    }
}
