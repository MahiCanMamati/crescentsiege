//! Drawing into a UI draw list: solid rectangles, text from the UI text engine, and clipping.
//!
//! The UI system's draw list has no scissor, so the painter clips each command it appends to the
//! current clip rectangle, cutting texture coordinates in proportion.

use cs_formats::layout::Font;
use cs_ui::{
    draw::{UiDrawList, UiFilter, UiQuad, UiTexture},
    text::{TextDraw, TextFrame, TextMeasurement, TextMetrics},
};

use crate::geom::Rect;

/// Horizontal text alignment inside a rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Centre,
    Right,
}

/// Appends clipped draw commands and text for one frame.
#[derive(Debug)]
pub struct Painter<'a> {
    text: TextFrame<'a>,
    font: Font,
    scale: f32,
    clip: Vec<Rect>,
    text_errors: usize,
}

impl<'a> Painter<'a> {
    /// A painter over a text frame, with the font and UI scale used for every text draw.
    pub fn new(text: TextFrame<'a>, font: Font, scale: f32, bounds: Rect) -> Self {
        Self {
            text,
            font,
            scale,
            clip: vec![bounds],
            text_errors: 0,
        }
    }

    /// The draw list being built.
    pub fn list(&mut self) -> &mut UiDrawList {
        self.text.draw_list()
    }

    /// The current clip rectangle.
    #[must_use]
    pub fn clip(&self) -> Rect {
        self.clip.last().copied().unwrap_or_default()
    }

    /// Restricts drawing to `rect` (within the current clip) until the matching [`Self::pop_clip`].
    pub fn push_clip(&mut self, rect: Rect) {
        let clip = self.clip().intersect(rect);
        self.clip.push(clip);
    }

    pub fn pop_clip(&mut self) {
        if self.clip.len() > 1 {
            self.clip.pop();
        }
    }

    /// Text draws the text engine refused this frame (bad placement, a full atlas page).
    #[must_use]
    pub fn text_errors(&self) -> usize {
        self.text_errors
    }

    /// A solid rectangle.
    pub fn fill(&mut self, rect: Rect, colour: u32) {
        self.quad(UiQuad {
            texture: UiTexture::Solid,
            rect: rect.ltrb(),
            uv: [0.0, 0.0, 1.0, 1.0],
            colour,
            filter: UiFilter::Point,
        });
    }

    /// A rectangle outline of `width` pixels drawn inside `rect`.
    pub fn outline(&mut self, rect: Rect, width: f32, colour: u32) {
        let (top, rest) = rect.split_top(width);
        let (middle, bottom) = rest.split_bottom(width);
        let (left, middle) = middle.split_left(width);
        let (_, right) = middle.split_right(width);
        for side in [top, bottom, left, right] {
            self.fill(side, colour);
        }
    }

    /// A solid triangle. Drawn only when it lies wholly inside the clip rectangle.
    pub fn triangle(&mut self, points: [[f32; 2]; 3], colour: u32) {
        let clip = self.clip();
        if points
            .iter()
            .any(|&[x, y]| x < clip.x || y < clip.y || x > clip.right() || y > clip.bottom())
        {
            return;
        }
        let [[x0, y0], [x1, y1], [x2, y2]] = points;
        self.list().quads.push(UiQuad {
            texture: UiTexture::SolidTriangle,
            rect: [x0, y0, x1, y1],
            uv: [x2, y2, 0.0, 0.0],
            colour,
            filter: UiFilter::Point,
        });
    }

    /// A textured rectangle, such as a viewport's image. `uv` is in texels.
    pub fn image(&mut self, rect: Rect, texture: UiTexture, uv: [f32; 4]) {
        self.quad(UiQuad {
            texture,
            rect: rect.ltrb(),
            uv,
            colour: 0xffff_ffff,
            filter: UiFilter::Linear,
        });
    }

    /// Measures one line of text in the theme font.
    pub fn measure(&mut self, text: &str) -> TextMeasurement {
        let font = self.font.clone();
        self.text.measure(&font, self.scale, text)
    }

    /// The height of one line of text in the theme font.
    pub fn line_height(&mut self) -> f32 {
        self.measure("Ag").line_height
    }

    /// Draws one line of text with its top-left corner at `origin`, clipped.
    pub fn text_at(&mut self, origin: [f32; 2], text: &str, colour: u32) {
        self.text_in(origin, text, colour, self.clip());
    }

    /// Draws one line of text inside `rect`, centred vertically and aligned horizontally, clipped
    /// to `rect`.
    pub fn text(&mut self, rect: Rect, text: &str, colour: u32, align: Align) {
        if text.is_empty() {
            return;
        }
        let measured = self.measure(text);
        let x = match align {
            Align::Left => rect.x,
            Align::Centre => rect.x + (rect.w - measured.width) / 2.0,
            Align::Right => rect.right() - measured.width,
        };
        let y = rect.y + (rect.h - measured.line_height) / 2.0;
        let clip = self.clip().intersect(rect);
        self.text_in([x.round(), y.round()], text, colour, clip);
    }

    fn text_in(&mut self, origin: [f32; 2], text: &str, colour: u32, clip: Rect) {
        if clip.is_empty() || text.is_empty() {
            return;
        }
        let start = self.list().quads.len();
        let font = self.font.clone();
        let options = TextDraw {
            origin,
            colour,
            ..TextDraw::default()
        };
        if let Err(error) = self.text.draw(&font, self.scale, text, options) {
            self.text_errors += 1;
            tracing::debug!("tool shell text draw failed: {error}");
        }
        let list = self.list();
        let drawn = list.quads.split_off(start.min(list.quads.len()));
        list.quads
            .extend(drawn.into_iter().filter_map(|quad| clip_quad(quad, clip)));
    }

    fn quad(&mut self, quad: UiQuad) {
        let clip = self.clip();
        if let Some(quad) = clip_quad(quad, clip) {
            self.list().quads.push(quad);
        }
    }
}

/// Cuts a quad to `clip`, moving its texture coordinates in proportion. `None` when nothing is left.
#[must_use]
pub fn clip_quad(mut quad: UiQuad, clip: Rect) -> Option<UiQuad> {
    let [left, top, right, bottom] = quad.rect;
    let clipped = [
        left.max(clip.x),
        top.max(clip.y),
        right.min(clip.right()),
        bottom.min(clip.bottom()),
    ];
    let [x0, y0, x1, y1] = clipped;
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    if matches!(quad.texture, UiTexture::SolidTriangle) {
        return Some(quad);
    }
    let [u0, v0, u1, v1] = quad.uv;
    let du = if right > left {
        (u1 - u0) / (right - left)
    } else {
        0.0
    };
    let dv = if bottom > top {
        (v1 - v0) / (bottom - top)
    } else {
        0.0
    };
    quad.uv = [
        u0 + (x0 - left) * du,
        v0 + (y0 - top) * dv,
        u1 - (right - x1) * du,
        v1 - (bottom - y1) * dv,
    ];
    quad.rect = clipped;
    Some(quad)
}

#[cfg(test)]
mod tests {
    use cs_ui::draw::{UiFilter, UiQuad, UiTexture};

    use super::clip_quad;
    use crate::geom::Rect;

    #[test]
    fn eng_162_clipping_cuts_rectangles_and_texture_coordinates_in_proportion() {
        let quad = UiQuad {
            texture: UiTexture::Solid,
            rect: [0.0, 0.0, 10.0, 10.0],
            uv: [100.0, 200.0, 120.0, 220.0],
            colour: 0xffff_ffff,
            filter: UiFilter::Point,
        };
        let clipped = clip_quad(quad.clone(), Rect::new(5.0, 0.0, 100.0, 4.0)).unwrap();
        assert_eq!(clipped.rect, [5.0, 0.0, 10.0, 4.0]);
        assert_eq!(clipped.uv, [110.0, 200.0, 120.0, 208.0]);
        assert!(clip_quad(quad, Rect::new(20.0, 0.0, 5.0, 5.0)).is_none());
    }
}
