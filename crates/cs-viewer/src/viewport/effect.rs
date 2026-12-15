//! An effect subject's framing (ENG-160): the bounds of what one loop of it draws, and a note for the host when it
//! draws nothing.

use std::fmt;

use cs_engine::scene::camera::Aabb;

use super::EngineError;
use crate::capture::effects::{EffectScene, LoopDraws};

/// How much an effect subject's bounds grow past what its loop draws: each half-extent by this fraction (10 %), about
/// the same centre.
pub(super) const EFFECT_BOUNDS_MARGIN: f32 = 0.1;

/// Whether an effect subject draws anything over one loop (ENG-160), for a host to show
/// ([`super::Viewport::effect_visibility`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectVisibility {
    /// Some part draws during the loop; the viewport frames what the loop draws.
    Visible,
    /// Nothing draws during the loop, for this reason; the viewport frames a default 2 m box at the origin.
    NothingDrawn(NothingDrawn),
}

/// Why an effect subject draws nothing over one loop ([`EffectVisibility::NothingDrawn`]). Its text
/// ([`fmt::Display`]) is a short sentence a host can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NothingDrawn {
    /// The effect has no parts.
    NoParts,
    /// No part starts before the effect's life ends.
    NoPartStarts,
    /// Every part that would draw has only empty frames (no texture), which the profile skips (FXR-071,
    /// `effects.empty_frame = "skip"`).
    EmptyFrames,
    /// Parts run, but each is hidden or fully transparent, or has nothing to draw (a mesh part whose shape is missing
    /// or has no parts, a particle part that emits nothing), throughout the loop.
    NothingVisible,
}

impl fmt::Display for NothingDrawn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoParts => "the effect has no parts",
            Self::NoPartStarts => "no part starts before the effect's life ends",
            Self::EmptyFrames => "every part's frames are empty, and the profile skips empty frames",
            Self::NothingVisible => "no part draws anything visible during the effect's loop",
        })
    }
}

/// A shown effect subject: its scene, the box the camera frames it by and whether it draws anything.
pub(super) struct EffectSubject {
    pub(super) scene: EffectScene,
    pub(super) bounds: Aabb,
    pub(super) visibility: EffectVisibility,
}

impl EffectSubject {
    /// Samples one loop of the scene's effects (CPU work, on the loader thread): the bounds are what the loop draws
    /// grown by [`EFFECT_BOUNDS_MARGIN`], or the default box when it draws nothing.
    pub(super) fn new(mut scene: EffectScene) -> Result<Self, EngineError> {
        let (bounds, visibility) = match scene.loop_draws()? {
            LoopDraws::Drawn(drawn) => (with_margin(drawn), EffectVisibility::Visible),
            LoopDraws::Nothing(reason) => (super::default_bounds(), EffectVisibility::NothingDrawn(reason)),
        };
        Ok(Self {
            scene,
            bounds,
            visibility,
        })
    }
}

/// `bounds` with each half-extent grown by [`EFFECT_BOUNDS_MARGIN`] about its centre.
pub(super) fn with_margin(bounds: Aabb) -> Aabb {
    let centre = bounds.center();
    let half = bounds.half_extents() * (1.0 + EFFECT_BOUNDS_MARGIN);
    Aabb::new(centre - half, centre + half)
}
