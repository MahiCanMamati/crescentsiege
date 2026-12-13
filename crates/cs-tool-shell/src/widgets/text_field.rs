//! A one-line text field: typing, the input method, caret and selection, and the clipboard.

use std::ops::Range;

use cs_platform::window::CursorShape;
use cs_ui::input::{ButtonState, KeyboardEvent, LogicalKey, NamedKey, TextEvent};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    geom::Rect,
    paint::Align,
    ui::{Ui, WidgetId},
};

/// What a text field did this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextFieldResponse {
    /// The text changed.
    pub changed: bool,
    /// Enter was pressed.
    pub submitted: bool,
    /// The field has the keyboard focus.
    pub focused: bool,
}

/// A one-line editable text field.
#[derive(Debug, Clone, PartialEq)]
pub struct TextField {
    id: WidgetId,
    text: String,
    /// Caret and selection anchor, as byte offsets on grapheme boundaries.
    caret: usize,
    anchor: usize,
    scroll: f32,
    composition: Option<String>,
    dragging: bool,
    /// Shown dimmed while the field is empty.
    pub placeholder: String,
    /// The most graphemes the field holds.
    pub max_graphemes: Option<usize>,
    pub enabled: bool,
}

impl Default for TextField {
    fn default() -> Self {
        Self::new("")
    }
}

impl TextField {
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into().replace(['\r', '\n'], " ");
        let end = text.len();
        Self {
            id: WidgetId::next(),
            text,
            caret: end,
            anchor: end,
            scroll: 0.0,
            composition: None,
            dragging: false,
            placeholder: String::new(),
            max_graphemes: None,
            enabled: true,
        }
    }

    /// The identity the field takes the keyboard focus under.
    #[must_use]
    pub fn id(&self) -> WidgetId {
        self.id
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the text and puts the caret at its end.
    pub fn set_text(&mut self, text: impl Into<String>) {
        *self = Self {
            id: self.id,
            placeholder: std::mem::take(&mut self.placeholder),
            max_graphemes: self.max_graphemes,
            enabled: self.enabled,
            ..Self::new(text)
        };
    }

    /// The caret position, a byte offset.
    #[must_use]
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// The selected bytes (empty when nothing is selected).
    #[must_use]
    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    /// The input method's text being composed, not yet part of the text.
    #[must_use]
    pub fn composition(&self) -> Option<&str> {
        self.composition.as_deref()
    }

    /// Draws the field and applies this frame's clicks and, when focused, keys.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> TextFieldResponse {
        let theme = ui.theme().clone();
        let colours = theme.colours;
        let padding = ui.px(theme.metrics.padding);
        let border = ui.px(1.0);
        let area = Rect::new(rect.x + padding, rect.y, rect.w - 2.0 * padding, rect.h);
        let mut response = TextFieldResponse::default();
        let input = ui.input().clone();
        if self.enabled && ui.hovered(rect) {
            ui.set_cursor(CursorShape::Text);
        }
        if !self.enabled {
            ui.unfocus(self.id);
            self.dragging = false;
        } else if ui.pressed(rect) {
            ui.focus(self.id);
            if input.left.double {
                self.anchor = 0;
                self.caret = self.text.len();
            } else {
                self.caret = self.hit(ui, area);
                if !input.modifiers.shift {
                    self.anchor = self.caret;
                }
                self.dragging = true;
            }
        } else if self.dragging && input.left.held {
            self.caret = self.hit(ui, area);
        }
        if !input.left.held {
            self.dragging = false;
        }
        response.focused = ui.focused() == Some(self.id);
        if response.focused {
            let mut modifiers = input.modifiers;
            for event in ui.take_keys(self.id) {
                match event {
                    KeyboardEvent::Modifiers(now) => modifiers = now,
                    KeyboardEvent::Text(text) => response.changed |= self.text_event(text),
                    KeyboardEvent::Key(key) if key.state == ButtonState::Pressed => {
                        let shortcut = modifiers.control || modifiers.logo;
                        match self.key(ui, &key.logical, shortcut, modifiers.shift) {
                            KeyResult::Changed => response.changed = true,
                            KeyResult::Submit => response.submitted = true,
                            KeyResult::Leave => {
                                ui.unfocus(self.id);
                                self.composition = None;
                            }
                            KeyResult::None => {}
                        }
                    }
                    KeyboardEvent::Key(_) => {}
                }
            }
            response.focused = ui.focused() == Some(self.id);
        } else {
            self.composition = None;
        }

        // Keep the caret in view.
        let caret_x = self.x_of(ui, self.caret);
        let width = ui.painter().measure(&self.text).width;
        if caret_x - self.scroll > area.w {
            self.scroll = caret_x - area.w;
        }
        if caret_x < self.scroll {
            self.scroll = caret_x;
        }
        self.scroll = self.scroll.clamp(0.0, (width - area.w).max(0.0) + border);

        let selection = self.selection();
        let start_x = self.x_of(ui, selection.start);
        let end_x = self.x_of(ui, selection.end);
        let line_height = ui.painter().line_height();
        let text_top = (rect.y + (rect.h - line_height) / 2.0).round();
        let caret_rect = Rect::new(area.x + caret_x - self.scroll, text_top, border, line_height);
        if response.focused {
            ui.text_input(caret_rect);
        }
        let painter = ui.painter();
        painter.fill(rect, colours.field);
        let edge = if response.focused {
            colours.accent
        } else {
            colours.border
        };
        painter.outline(rect, border, edge);
        painter.push_clip(area);
        if response.focused && !selection.is_empty() {
            painter.fill(
                Rect::new(
                    area.x + start_x - self.scroll,
                    text_top,
                    end_x - start_x,
                    line_height,
                ),
                colours.selection,
            );
        }
        let origin = [(area.x - self.scroll).round(), text_top];
        if self.text.is_empty() && !response.focused {
            painter.text(area, &self.placeholder, colours.text_dim, Align::Left);
        } else {
            let colour = if self.enabled {
                colours.text
            } else {
                colours.text_disabled
            };
            painter.text_at(origin, &self.text, colour);
        }
        if response.focused {
            if let Some(composition) = self.composition.as_deref().filter(|text| !text.is_empty()) {
                let width = painter.measure(composition).width;
                let at = caret_rect.x;
                painter.fill(Rect::new(at, text_top, width, line_height), colours.field);
                painter.text_at([at.round(), text_top], composition, colours.text);
                painter.fill(
                    Rect::new(at, text_top + line_height - border, width, border),
                    colours.accent,
                );
            } else {
                painter.fill(caret_rect, colours.text);
            }
        }
        painter.pop_clip();
        response
    }

    /// The caret offset nearest the pointer.
    fn hit(&self, ui: &mut Ui<'_>, area: Rect) -> usize {
        let Some([x, _]) = ui.pointer() else {
            return self.caret;
        };
        let local = x - area.x + self.scroll;
        let carets = ui.painter().measure(&self.text).carets;
        carets
            .iter()
            .min_by(|a, b| (a.x - local).abs().total_cmp(&(b.x - local).abs()))
            .map_or(if local <= 0.0 { 0 } else { self.text.len() }, |caret| {
                caret.byte_offset
            })
    }

    /// The x offset of a byte offset from the start of the text.
    fn x_of(&self, ui: &mut Ui<'_>, offset: usize) -> f32 {
        if offset == 0 {
            return 0.0;
        }
        let measured = ui.painter().measure(&self.text);
        measured
            .carets
            .iter()
            .find(|caret| caret.byte_offset == offset)
            .map(|caret| caret.x)
            .unwrap_or_else(|| {
                let prefix = self.text.get(..offset).unwrap_or(&self.text);
                ui.painter().measure(prefix).width
            })
    }

    fn text_event(&mut self, event: TextEvent) -> bool {
        match event {
            TextEvent::Chars(text) | TextEvent::CompositionCommit(text) => {
                self.composition = None;
                self.insert(&text)
            }
            TextEvent::CompositionUpdate { text, .. } => {
                self.composition = (!text.is_empty()).then_some(text);
                false
            }
            TextEvent::CompositionStart | TextEvent::CompositionCancel => {
                self.composition = None;
                false
            }
        }
    }

    fn key(&mut self, ui: &mut Ui<'_>, key: &LogicalKey, shortcut: bool, shift: bool) -> KeyResult {
        match key {
            LogicalKey::Named(NamedKey::Backspace) => {
                if self.selection().is_empty() {
                    self.anchor = previous_boundary(&self.text, self.caret);
                }
                self.delete_selection().into()
            }
            LogicalKey::Named(NamedKey::Delete) => {
                if self.selection().is_empty() {
                    self.anchor = next_boundary(&self.text, self.caret);
                }
                self.delete_selection().into()
            }
            LogicalKey::Named(NamedKey::ArrowLeft) => {
                let selection = self.selection();
                self.caret = if !shift && !selection.is_empty() {
                    selection.start
                } else {
                    previous_boundary(&self.text, self.caret)
                };
                self.collapse(shift);
                KeyResult::None
            }
            LogicalKey::Named(NamedKey::ArrowRight) => {
                let selection = self.selection();
                self.caret = if !shift && !selection.is_empty() {
                    selection.end
                } else {
                    next_boundary(&self.text, self.caret)
                };
                self.collapse(shift);
                KeyResult::None
            }
            LogicalKey::Named(NamedKey::Home) => {
                self.caret = 0;
                self.collapse(shift);
                KeyResult::None
            }
            LogicalKey::Named(NamedKey::End) => {
                self.caret = self.text.len();
                self.collapse(shift);
                KeyResult::None
            }
            LogicalKey::Named(NamedKey::Enter) => KeyResult::Submit,
            LogicalKey::Named(NamedKey::Escape | NamedKey::Tab) => KeyResult::Leave,
            LogicalKey::Character(character) if shortcut => match character.to_lowercase().as_str() {
                "a" => {
                    self.anchor = 0;
                    self.caret = self.text.len();
                    KeyResult::None
                }
                "c" => {
                    self.copy(ui);
                    KeyResult::None
                }
                "x" => {
                    self.copy(ui);
                    self.delete_selection().into()
                }
                "v" => ui.clipboard_text().is_some_and(|text| self.insert(&text)).into(),
                _ => KeyResult::None,
            },
            _ => KeyResult::None,
        }
    }

    fn collapse(&mut self, shift: bool) {
        if !shift {
            self.anchor = self.caret;
        }
    }

    fn copy(&self, ui: &mut Ui<'_>) {
        if let Some(text) = self.text.get(self.selection())
            && !text.is_empty()
        {
            ui.set_clipboard_text(text);
        }
    }

    fn delete_selection(&mut self) -> bool {
        let selection = self.selection();
        if selection.is_empty() || self.text.get(selection.clone()).is_none() {
            return false;
        }
        self.text.replace_range(selection.clone(), "");
        self.caret = selection.start;
        self.anchor = selection.start;
        true
    }

    /// Replaces the selection with `text`, without line breaks or control characters, up to the
    /// grapheme limit.
    fn insert(&mut self, text: &str) -> bool {
        let clean: String = text
            .chars()
            .map(|character| if character == '\n' { ' ' } else { character })
            .filter(|character| !character.is_control())
            .collect();
        let deleted = self.delete_selection();
        let mut clean = clean.as_str();
        if let Some(max) = self.max_graphemes {
            let room = max.saturating_sub(self.text.graphemes(true).count());
            let end = clean
                .grapheme_indices(true)
                .nth(room)
                .map_or(clean.len(), |(index, _)| index);
            clean = clean.get(..end).unwrap_or_default();
        }
        if clean.is_empty() {
            return deleted;
        }
        self.text.insert_str(self.caret, clean);
        self.caret += clean.len();
        self.anchor = self.caret;
        true
    }
}

enum KeyResult {
    None,
    Changed,
    Submit,
    Leave,
}

impl From<bool> for KeyResult {
    fn from(changed: bool) -> Self {
        if changed { Self::Changed } else { Self::None }
    }
}

fn previous_boundary(text: &str, offset: usize) -> usize {
    text.grapheme_indices(true)
        .map(|(index, _)| index)
        .take_while(|&index| index < offset)
        .last()
        .unwrap_or(0)
}

fn next_boundary(text: &str, offset: usize) -> usize {
    text.grapheme_indices(true)
        .map(|(index, _)| index)
        .find(|&index| index > offset)
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use cs_ui::input::{NamedKey, TextEvent};

    use super::TextField;
    use crate::{
        geom::Rect,
        widgets::testing::{
            Harness, character, control_keys, glyphs, keys, move_to, named, press_at, release_at, typed,
        },
    };

    const RECT: Rect = Rect {
        x: 10.0,
        y: 10.0,
        w: 300.0,
        h: 22.0,
    };

    fn focus(harness: &mut Harness, field: &mut TextField) {
        let (response, _) = harness.frame(press_at(300.0, 20.0), |ui| field.show(ui, RECT));
        assert!(response.focused);
        harness.frame(release_at(300.0, 20.0), |ui| field.show(ui, RECT));
    }

    #[test]
    fn eng_162_text_field_takes_typing_only_while_focused() {
        let mut harness = Harness::new();
        let mut field = TextField::new("");
        field.placeholder = "Search".into();
        // Not focused: typing goes to the host.
        let (output, list) = harness.frame_output(keys(vec![typed("x")]), |ui| field.show(ui, RECT));
        assert_eq!(field.text(), "");
        assert_eq!(output.unhandled_keys.len(), 1);
        assert!(glyphs(&list, harness.theme().colours.text_dim) > 0);
        focus(&mut harness, &mut field);
        assert!(harness.platform.ime_allowed);
        let (response, _) = harness.frame(keys(vec![typed("héllo"), typed(" wörld")]), |ui| {
            field.show(ui, RECT)
        });
        assert!(response.changed);
        assert_eq!(field.text(), "héllo wörld");
        assert_eq!(field.caret(), field.text().len());
        // Enter submits; Escape leaves the field, and later typing is not taken.
        let (response, _) = harness.frame(keys(vec![named(NamedKey::Enter)]), |ui| field.show(ui, RECT));
        assert!(response.submitted && !response.changed);
        let (response, _) = harness.frame(keys(vec![named(NamedKey::Escape)]), |ui| field.show(ui, RECT));
        assert!(!response.focused);
        harness.frame(keys(vec![typed("!")]), |ui| field.show(ui, RECT));
        assert_eq!(field.text(), "héllo wörld");
        assert!(!harness.platform.ime_allowed);
        // A click elsewhere also takes the focus away.
        focus(&mut harness, &mut field);
        harness.frame(press_at(500.0, 300.0), |ui| field.show(ui, RECT));
        let (response, _) = harness.frame(move_to(500.0, 300.0), |ui| field.show(ui, RECT));
        assert!(!response.focused);
    }

    #[test]
    fn eng_162_text_field_edits_by_grapheme_and_uses_the_clipboard() {
        let mut harness = Harness::new();
        let mut field = TextField::new("abc");
        focus(&mut harness, &mut field);
        // Backspace removes a whole grapheme (e + combining acute is one).
        harness.frame(keys(vec![typed("e\u{301}"), named(NamedKey::Backspace)]), |ui| {
            field.show(ui, RECT)
        });
        assert_eq!(field.text(), "abc");
        harness.frame(
            keys(vec![
                named(NamedKey::Home),
                named(NamedKey::Delete),
                named(NamedKey::ArrowRight),
                typed("X"),
            ]),
            |ui| field.show(ui, RECT),
        );
        assert_eq!(field.text(), "bXc");
        // Select all, copy, type over it, paste back after it.
        harness.frame(control_keys(vec![character("a"), character("c")]), |ui| {
            field.show(ui, RECT)
        });
        assert_eq!(harness.platform.clipboard.as_deref(), Some("bXc"));
        harness.frame(keys(vec![typed("Z")]), |ui| field.show(ui, RECT));
        assert_eq!(field.text(), "Z");
        harness.frame(control_keys(vec![character("v")]), |ui| field.show(ui, RECT));
        assert_eq!(field.text(), "ZbXc");
        // Shift+Left selects back one; cut removes it.
        let mut input = keys(vec![named(NamedKey::ArrowLeft)]);
        input.modifiers.shift = true;
        harness.frame(input, |ui| field.show(ui, RECT));
        assert_eq!(field.selection(), 3..4);
        harness.frame(control_keys(vec![character("x")]), |ui| field.show(ui, RECT));
        assert_eq!(field.text(), "ZbX");
        assert_eq!(harness.platform.clipboard.as_deref(), Some("c"));
        // The grapheme limit and line breaks.
        field.max_graphemes = Some(5);
        harness.frame(keys(vec![typed("1\n234")]), |ui| field.show(ui, RECT));
        assert_eq!(field.text(), "ZbX1 ");
        // Composition is shown but not inserted until committed.
        harness.frame(
            keys(vec![
                named(NamedKey::Backspace),
                named(NamedKey::Backspace),
                cs_ui::input::KeyboardEvent::Text(TextEvent::CompositionUpdate {
                    text: "ka".into(),
                    cursor: None,
                }),
            ]),
            |ui| field.show(ui, RECT),
        );
        assert_eq!(field.text(), "ZbX");
        assert_eq!(field.composition(), Some("ka"));
        harness.frame(
            keys(vec![cs_ui::input::KeyboardEvent::Text(
                TextEvent::CompositionCommit("K".into()),
            )]),
            |ui| field.show(ui, RECT),
        );
        assert_eq!(field.text(), "ZbXK");
        assert_eq!(field.composition(), None);
    }

    #[test]
    fn eng_162_text_field_places_the_caret_where_clicked() {
        let mut harness = Harness::new();
        let mut field = TextField::new("abcdef");
        // Left of the text: caret at the start; far right: at the end.
        harness.frame(press_at(17.0, 20.0), |ui| field.show(ui, RECT));
        assert_eq!(field.caret(), 0);
        harness.frame(release_at(17.0, 20.0), |ui| field.show(ui, RECT));
        harness.frame(press_at(300.0, 20.0), |ui| field.show(ui, RECT));
        assert_eq!(field.caret(), 6);
        // Dragging back to the start selects everything.
        harness.frame(crate::widgets::testing::held_at(12.0, 20.0), |ui| {
            field.show(ui, RECT)
        });
        assert_eq!(field.selection(), 0..6);
        harness.frame(release_at(12.0, 20.0), |ui| field.show(ui, RECT));
        // A click in the middle lands between characters.
        harness.frame(press_at(16.0 + 3.0 * 7.3, 20.0), |ui| field.show(ui, RECT));
        assert!((1..6).contains(&field.caret()), "caret {}", field.caret());
    }
}
