//! Rectangles in physical window pixels.

/// An axis-aligned rectangle: left, top, width and height in physical window pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    /// A rectangle; negative sizes become zero.
    #[must_use]
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
        }
    }

    /// A rectangle at the origin.
    #[must_use]
    pub fn from_size(w: f32, h: f32) -> Self {
        Self::new(0.0, 0.0, w, h)
    }

    #[must_use]
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    #[must_use]
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }

    /// Whether the point is inside; the right and bottom edges are outside.
    #[must_use]
    pub fn contains(self, [x, y]: [f32; 2]) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// The overlap of two rectangles (empty when they do not meet).
    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        Self::new(
            x,
            y,
            self.right().min(other.right()) - x,
            self.bottom().min(other.bottom()) - y,
        )
    }

    /// The rectangle moved inwards by `by` on every side.
    #[must_use]
    pub fn shrink(self, by: f32) -> Self {
        Self::new(self.x + by, self.y + by, self.w - 2.0 * by, self.h - 2.0 * by)
    }

    /// Splits off a strip of `h` pixels at the top: (top, rest).
    #[must_use]
    pub fn split_top(self, h: f32) -> (Self, Self) {
        let h = h.clamp(0.0, self.h);
        (
            Self::new(self.x, self.y, self.w, h),
            Self::new(self.x, self.y + h, self.w, self.h - h),
        )
    }

    /// Splits off a strip of `h` pixels at the bottom: (rest, bottom).
    #[must_use]
    pub fn split_bottom(self, h: f32) -> (Self, Self) {
        let h = h.clamp(0.0, self.h);
        (
            Self::new(self.x, self.y, self.w, self.h - h),
            Self::new(self.x, self.bottom() - h, self.w, h),
        )
    }

    /// Splits off a strip of `w` pixels at the left: (left, rest).
    #[must_use]
    pub fn split_left(self, w: f32) -> (Self, Self) {
        let w = w.clamp(0.0, self.w);
        (
            Self::new(self.x, self.y, w, self.h),
            Self::new(self.x + w, self.y, self.w - w, self.h),
        )
    }

    /// Splits off a strip of `w` pixels at the right: (rest, right).
    #[must_use]
    pub fn split_right(self, w: f32) -> (Self, Self) {
        let w = w.clamp(0.0, self.w);
        (
            Self::new(self.x, self.y, self.w - w, self.h),
            Self::new(self.right() - w, self.y, w, self.h),
        )
    }

    /// Left, top, right, bottom, as UI draw commands take them.
    #[must_use]
    pub fn ltrb(self) -> [f32; 4] {
        [self.x, self.y, self.right(), self.bottom()]
    }
}

#[cfg(test)]
mod tests {
    use super::Rect;

    #[test]
    fn eng_162_rect_intersection_and_splits_keep_their_edges() {
        let rect = Rect::new(10.0, 20.0, 100.0, 50.0);
        assert_eq!(
            rect.intersect(Rect::new(60.0, 0.0, 100.0, 40.0)),
            Rect::new(60.0, 20.0, 50.0, 20.0)
        );
        assert!(rect.intersect(Rect::new(500.0, 0.0, 1.0, 1.0)).is_empty());
        let (left, rest) = rect.split_left(30.0);
        assert_eq!(left, Rect::new(10.0, 20.0, 30.0, 50.0));
        assert_eq!(rest, Rect::new(40.0, 20.0, 70.0, 50.0));
        let (rest, bottom) = rect.split_bottom(80.0);
        assert_eq!(bottom, rect);
        assert!(rest.is_empty());
        assert!(rect.contains([10.0, 20.0]));
        assert!(!rect.contains([110.0, 20.0]));
    }
}
