//! Vertical scrolling shared by lists, tables and trees: the wheel over the content and a
//! draggable bar.

use crate::{geom::Rect, ui::Ui};

/// A vertical scroll position in physical pixels, with an optional bar drag in progress.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Scroll {
    /// Pixels scrolled from the top.
    pub offset: f32,
    /// Where the bar was grabbed, in pixels from the thumb's top.
    grab: Option<f32>,
}

/// Rows moved by one wheel step.
const ROWS_PER_STEP: f32 = 3.0;

impl Scroll {
    /// Keeps the offset within `content` pixels shown through `view` pixels.
    pub fn clamp(&mut self, content: f32, view: f32) {
        let max = (content - view).max(0.0);
        self.offset = if self.offset.is_finite() {
            self.offset.clamp(0.0, max)
        } else {
            0.0
        };
    }

    /// Scrolls so that the span from `top` to `bottom` (content pixels) is visible.
    pub fn reveal(&mut self, top: f32, bottom: f32, view: f32) {
        if top < self.offset {
            self.offset = top;
        } else if bottom > self.offset + view {
            self.offset = bottom - view;
        }
    }

    /// Handles the wheel over `area` (one step moves three rows of `row` pixels) and drags of the
    /// bar in `track`, draws the bar when the content is taller than the view, and clamps.
    pub fn show(&mut self, ui: &mut Ui<'_>, area: Rect, track: Rect, content: f32, row: f32) {
        let view = area.h;
        let [_, steps] = ui.take_wheel(area);
        self.offset -= steps * ROWS_PER_STEP * row;
        self.clamp(content, view);
        if content <= view || track.h <= 0.0 {
            self.grab = None;
            return;
        }
        let thumb_h = (track.h * view / content).max(ui.px(16.0)).min(track.h);
        let travel = track.h - thumb_h;
        let max = content - view;
        let thumb_y = track.y + travel * self.offset / max;
        let thumb = Rect::new(track.x, thumb_y, track.w, thumb_h);
        let input = ui.input().clone();
        let pointer = ui.pointer();
        if input.left.press && ui.hovered(track) {
            let y = pointer.map_or(0.0, |[_, y]| y);
            // A press on the track away from the thumb centres the thumb under the pointer.
            self.grab = Some(if thumb.contains([thumb.x, y]) {
                y - thumb.y
            } else {
                thumb_h / 2.0
            });
        }
        if !input.left.held {
            self.grab = None;
        }
        if let (Some(grab), Some([_, y])) = (self.grab, pointer)
            && travel > 0.0
        {
            self.offset = ((y - grab - track.y) / travel * max).clamp(0.0, max);
        }
        let thumb_y = track.y + travel * self.offset / max;
        let colours = ui.theme().colours;
        let painter = ui.painter();
        painter.fill(track, colours.track);
        let thumb_colour = if self.grab.is_some() {
            colours.accent
        } else {
            colours.control_hover
        };
        painter.fill(Rect::new(track.x, thumb_y, track.w, thumb_h), thumb_colour);
    }
}
