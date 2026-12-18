//! Sliders (UIS-037).

use cs_formats::layout::Rect;

use crate::{
    input::{CursorPosition, UiInput},
    placement::contains,
};

#[derive(Debug)]
pub struct Slider {
    min: i32,
    max: i32,
    value: i32,
    pub page: i32,
    pub(super) drag: Option<f64>,
    /// The last non-empty range and value that placed the thumb, as `[min, max, value]`.
    /// At an empty range (max = min) the thumb stays where these put it, or at its layout
    /// position if no range has placed it yet (UIS-037).
    placed: Option<[i32; 3]>,
    /// The slider has been resized since load, so its track image takes its rectangle from then on (UIS-037,
    /// Q-2003, Q-2005).
    pub(super) fitted: bool,
}

impl Default for Slider {
    fn default() -> Self {
        Self {
            min: 0,
            max: 100,
            value: 0,
            page: 2,
            drag: None,
            placed: None,
            fitted: false,
        }
    }
}

impl Slider {
    pub fn set(&mut self, min: i32, max: i32, value: i32) {
        self.min = min;
        self.max = max.max(min);
        self.value = value.clamp(self.min, self.max);
        self.place();
    }

    #[must_use]
    pub fn value(&self) -> i32 {
        self.value
    }

    pub fn set_value(&mut self, value: i32) -> bool {
        let value = value.clamp(self.min, self.max);
        let changed = value != self.value;
        self.value = value;
        self.place();
        changed
    }

    /// Records the thumb's position while the range is non-empty.
    fn place(&mut self) {
        if self.min != self.max {
            self.placed = Some([self.min, self.max, self.value]);
        }
    }

    pub(super) fn step(&mut self, amount: i32) -> bool {
        self.set_value(self.value.saturating_add(amount))
    }

    pub(super) fn thumb_rect(&self, geometry: Geometry) -> Rect {
        let [l, t, r, b] = geometry.thumb;
        let [min, max, value] = if self.min == self.max {
            match self.placed {
                Some(placed) => placed,
                // No range has placed the thumb yet: it stays where the layout draws it.
                None => return geometry.thumb,
            }
        } else {
            [self.min, self.max, self.value]
        };
        let [lo, hi] = geometry.thumb_span();
        let start = geometry.start() + (offset(min, max, value, geometry) * geometry.travel()).round();
        let end = start + (hi - lo);
        if geometry.vertical {
            [l, start as i32, r, end as i32]
        } else {
            [start as i32, t, end as i32, b]
        }
    }

    /// Returns whether the pointer was used and whether the value changed.
    pub(super) fn mouse(&mut self, geometry: Geometry, input: &UiInput) -> (bool, bool) {
        if let Some(grab) = self.drag {
            if !input.left.held {
                self.drag = None;
                if !input.left.release {
                    return (true, false);
                }
            }
            let changed = input.cursor.is_some_and(|point| {
                let travel = geometry.travel();
                if travel <= 0.0 {
                    return false;
                }
                let fraction = (geometry.axis(point) - geometry.start() - grab) / travel;
                let origin = if geometry.classic { 0 } else { self.min };
                let value = f64::from(origin) + fraction * (f64::from(self.max) - f64::from(self.min));
                self.set_value(value.round() as i32)
            });
            return (true, changed);
        }
        let Some(point) = input.cursor.filter(|_| input.left.press) else {
            return (false, false);
        };
        let thumb = self.thumb_rect(geometry);
        if contains(thumb, point) {
            let [x, y, _, _] = thumb;
            let start = if geometry.vertical { y } else { x };
            self.drag = Some(geometry.axis(point) - f64::from(start));
            (true, false)
        } else if contains(geometry.track, point) {
            let [x, y, _, _] = thumb;
            let start = if geometry.vertical { y } else { x };
            let page = self.page.max(0);
            let delta = if geometry.axis(point) < f64::from(start) {
                -page
            } else {
                page
            };
            (true, self.step(delta))
        } else {
            (false, false)
        }
    }
}

/// The thumb's fraction of the travel for a non-empty range (`min < max`).
fn offset(min: i32, max: i32, value: i32, geometry: Geometry) -> f64 {
    let origin = if geometry.classic { 0 } else { min };
    (f64::from(value) - f64::from(origin)) / (f64::from(max) - f64::from(min))
}

#[derive(Clone, Copy)]
pub(super) struct Geometry {
    pub track: Rect,
    pub thumb: Rect,
    pub vertical: bool,
    pub classic: bool,
}

impl Geometry {
    fn axis(self, point: CursorPosition) -> f64 {
        if self.vertical { point.y } else { point.x }
    }

    fn span(self, [l, t, r, b]: Rect) -> [f64; 2] {
        if self.vertical {
            [f64::from(t), f64::from(b)]
        } else {
            [f64::from(l), f64::from(r)]
        }
    }

    fn start(self) -> f64 {
        let [start, _] = self.span(self.track);
        start
    }

    fn thumb_span(self) -> [f64; 2] {
        self.span(self.thumb)
    }

    fn travel(self) -> f64 {
        let [start, end] = self.span(self.track);
        let [lo, hi] = self.thumb_span();
        (end - start - (hi - lo)).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::MouseButtonState;

    /// A horizontal 40 px track whose layout draws the 8 px thumb at x = 24.
    fn geometry() -> Geometry {
        Geometry {
            track: [0, 0, 40, 8],
            thumb: [24, 0, 32, 8],
            vertical: false,
            classic: false,
        }
    }

    fn press_at(x: f64) -> UiInput {
        UiInput {
            cursor: Some(CursorPosition { x, y: 4.0 }),
            left: MouseButtonState {
                press: true,
                held: true,
                ..MouseButtonState::default()
            },
            ..UiInput::default()
        }
    }

    #[test] // UIS-037 (Q-1973): a range of zero never placed the thumb, so it stays at its layout position.
    fn uis_037_a_fresh_slider_at_an_empty_range_draws_its_thumb_where_the_layout_puts_it() {
        let mut slider = Slider::default();
        slider.set(5, 5, 5);
        assert_eq!(slider.thumb_rect(geometry()), [24, 0, 32, 8]);
        let classic = Geometry {
            classic: true,
            ..geometry()
        };
        assert_eq!(slider.thumb_rect(classic), [24, 0, 32, 8]);
        // A press on the thumb or the track at an empty range moves nothing.
        assert_eq!(slider.mouse(geometry(), &press_at(4.0)), (true, false));
        assert_eq!(slider.mouse(geometry(), &press_at(26.0)), (true, false));
        assert_eq!(slider.mouse(geometry(), &press_at(2.0)), (true, false));
        assert_eq!(slider.value(), 5);
        assert_eq!(slider.thumb_rect(geometry()), [24, 0, 32, 8]);
    }

    #[test] // UIS-037 (Q-1973): at an empty range the thumb keeps the position the last range gave it.
    fn uis_037_shrinking_to_an_empty_range_keeps_the_thumb_where_it_was() {
        let mut slider = Slider::default();
        slider.set(0, 10, 10);
        assert_eq!(slider.thumb_rect(geometry()), [32, 0, 40, 8]);
        slider.set(0, 0, 0);
        assert_eq!(slider.thumb_rect(geometry()), [32, 0, 40, 8]);
        assert!(!slider.step(-2));
        assert_eq!(slider.thumb_rect(geometry()), [32, 0, 40, 8]);
        // A non-empty range places it again.
        slider.set(0, 4, 2);
        assert_eq!(slider.thumb_rect(geometry()), [16, 0, 24, 8]);
    }
}
