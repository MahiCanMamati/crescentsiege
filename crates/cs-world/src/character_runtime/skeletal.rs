//! Skeletal plugs (CHR-035): a whole animated character carried on a wearer's joint, playing its own clips on its
//! own clock.
//!
//! - [`ClipMap`] is a plug's `clip_map` resolved against the plug character's clip table. [`ClipMap::tick`] is one
//!   update of the plug character's [`Animation`]: the clip the wearer's current clip chooses (looped, or once and
//!   held), then a step of the frame time at rate 1, whatever speed the wearer's clip plays at.
//! - [`inner_placement`] places the plug character: plug matrix × current joint matrix × wearer placement, as
//!   CHR-031 places a mesh, then the plug character's own scale.
//! - [`inner_parts`] lists what the plug character draws: its parts only, never a collision part or a plug of its
//!   own.
//!
//! The wearer's clip slot index is the index of the wearer's playing clip in its clip table: the upper-body clip
//! while one plays, else the main clip (the active clip of CHR-032's trail window).

use cs_formats::character::ClipTable;
use cs_formats::character::descriptor::Character;
use cs_formats::character::plug::{ClipMapRow, Plug, PlugClip};
use cs_formats::character::skeleton::{Mat4, mat4_mul};

use crate::animation::{Animation, AnimationError, Controller, Playback, StartOptions};

/// A `clip_map` row whose clip the plug character's clip table lacks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("clip_map[{row}]: the plug character has no {clip}")]
pub struct ClipMapError {
    /// The row's position in the map.
    pub row: usize,
    /// The clip it names.
    pub clip: PlugClip,
}

/// The plug character's clip a wearer clip chooses (CHR-035).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MappedClip {
    /// The clip's index in the plug character's clip table.
    pub clip: usize,
    /// Played once and then held at its end, instead of looped.
    pub once: bool,
}

/// A skeletal plug's `clip_map`, resolved against its character's clip table (CHR-035).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipMap {
    rows: Vec<(u32, u32, MappedClip)>,
}

impl ClipMap {
    /// Resolves `rows` (in order) against the plug character's clip table `clips`: each row's `slot` by index or
    /// name (CHR-012).
    ///
    /// # Errors
    /// The first row whose clip `clips` lacks.
    pub fn resolve(rows: &[ClipMapRow], clips: &ClipTable) -> Result<Self, ClipMapError> {
        let rows = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let clip = match &row.slot {
                    PlugClip::Index(i) => usize::try_from(*i).ok().filter(|i| clips.get(*i).is_some()),
                    PlugClip::Name(name) => clips.index_of(name),
                }
                .ok_or_else(|| ClipMapError {
                    row: index,
                    clip: row.slot.clone(),
                })?;
                Ok((row.from, row.to, MappedClip { clip, once: row.once }))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { rows })
    }

    /// The clip the wearer's clip slot index `wearer` chooses: the first row whose range covers it, or `None` (the
    /// plug keeps its clip).
    #[must_use]
    pub fn choose(&self, wearer: usize) -> Option<MappedClip> {
        self.rows
            .iter()
            .find(|(from, to, _)| (*from as usize..=*to as usize).contains(&wearer))
            .map(|(_, _, mapped)| *mapped)
    }

    /// Applies the map for the wearer's clip `wearer` to the plug character's `animation`: starts the clip it
    /// chooses, blending in over that clip's own `blend_time` as any clip starts (CHR-012), looped or once and held.
    /// A wearer clip in no row, or no wearer clip, keeps the plug's clip; a row naming the playing clip does not
    /// restart it. Returns whether a clip started.
    ///
    /// # Errors
    /// The animation refuses the clip.
    pub fn apply(
        &self,
        animation: &mut Animation<'_>,
        wearer: Option<usize>,
    ) -> Result<bool, AnimationError> {
        let Some(mapped) = wearer.and_then(|wearer| self.choose(wearer)) else {
            return Ok(false);
        };
        animation.start_main(
            mapped.clip,
            StartOptions {
                once_and_hold: mapped.once,
                ..StartOptions::default()
            },
        )
    }

    /// One update of the plug character (CHR-035): [`Self::apply`] for the wearer's clip, then `seconds` of its own
    /// clock at rate 1. The wearer's clip speed plays no part.
    ///
    /// # Errors
    /// The animation refuses the clip or the time step.
    pub fn tick(
        &self,
        animation: &mut Animation<'_>,
        wearer: Option<usize>,
        seconds: f32,
    ) -> Result<(), AnimationError> {
        self.apply(animation, wearer)?;
        animation.advance(Playback::Step { seconds, speed: 1.0 })
    }

    /// The plug character's clip at the start of a wearer clip `wearer` that starts from a plug just loaded: the
    /// clip the map chooses, or clip 0 looped (the clip a plug starts on) when no row covers it. An exporter drives
    /// the plug character with it over each exported wearer clip.
    #[must_use]
    pub fn start_of(&self, wearer: usize) -> MappedClip {
        self.choose(wearer).unwrap_or(MappedClip { clip: 0, once: false })
    }
}

/// The wearer's clip slot index the clip map reads (CHR-035): the clip-table index of its upper-body clip while one
/// plays, else of its main clip; `None` with no clip (an empty clip table).
#[must_use]
pub fn wearer_clip(animation: &Animation<'_>) -> Option<usize> {
    let clip = animation.upper().unwrap_or(animation.main()).clip;
    (clip != Controller::NO_CLIP).then_some(clip)
}

/// The plug character's placement (CHR-035): plug matrix × current joint matrix × wearer placement, as CHR-031
/// places a mesh, then the plug character's own `scale` (its descriptor's). Column-major, for column vectors.
#[must_use]
pub fn inner_placement(plug: &Plug, joint: &Mat4, placement: &Mat4, scale: [f32; 3]) -> Mat4 {
    let [x, y, z] = scale;
    let scale = [
        x, 0.0, 0.0, 0.0, 0.0, y, 0.0, 0.0, 0.0, 0.0, z, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];
    mat4_mul(placement, &mat4_mul(joint, &mat4_mul(&plug.matrix(), &scale)))
}

/// What a plug character draws (CHR-035): its parts as (slot, part asset), in slot name order. Its collision part,
/// its plugs (and so their effects) are never drawn.
#[must_use]
pub fn inner_parts(descriptor: &Character) -> Vec<(&str, &str)> {
    descriptor
        .parts
        .iter()
        .map(|(slot, part)| (slot.as_str(), part.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use cs_formats::character::descriptor::{JointRange, Layers, PlugEntry};
    use cs_formats::character::plug::JointRef;
    use cs_formats::character::skeleton::{IDENTITY, transform_point};
    use cs_formats::character::{
        Channel, ChannelKeys, Clip, Joint, JointTransform, LoopMode, Skeleton, Timeline,
    };

    use super::*;
    use crate::animation::SpeedLimits;

    /// A two-joint plug character whose joint 1 moves 10 m along x per timeline frame up to frame 10 (then stays at
    /// 100 m), with three clips: `idle`
    /// (frames 0 to 10, looped), `fire` (10 to 20) and `draw` (20 to 24), at 10 frames per second and no blend.
    struct Bow {
        skeleton: Skeleton,
        timeline: Timeline,
        clips: ClipTable,
    }

    impl Bow {
        fn new() -> Self {
            let skeleton = Skeleton::new(
                (0..2)
                    .map(|index| Joint {
                        name: Some(format!("bow{index}")),
                        parent: (index > 0).then_some(0),
                        rest: JointTransform::IDENTITY,
                        inverse_bind: IDENTITY,
                        scale_in_parent_space: false,
                    })
                    .collect(),
            )
            .unwrap();
            let timeline = Timeline::for_skeleton(
                &skeleton,
                10.0,
                vec![Channel {
                    node: 1,
                    times: vec![0.0, 1.0],
                    keys: ChannelKeys::Translation(vec![[0.0; 3], [100.0, 0.0, 0.0]]),
                    keys_per_second: None,
                }],
            )
            .unwrap();
            let clip = |name: &str, start, end| {
                let mut clip = Clip::new(name, start, end);
                clip.rate = 10.0;
                clip.blend_time = 0.0;
                clip.loop_mode = LoopMode::Wrap;
                clip
            };
            let clips = ClipTable::new(vec![
                clip("idle", 0.0, 10.0),
                clip("fire", 10.0, 20.0),
                clip("draw", 20.0, 24.0),
            ])
            .unwrap();
            Self {
                skeleton,
                timeline,
                clips,
            }
        }

        fn animation(&self) -> Animation<'_> {
            Animation::new(
                &self.skeleton,
                &self.timeline,
                &self.clips,
                0,
                &Layers::default(),
                SpeedLimits::default(),
            )
            .unwrap()
        }
    }

    fn row(from: u32, to: u32, slot: PlugClip, once: bool) -> ClipMapRow {
        ClipMapRow { from, to, slot, once }
    }

    fn map(clips: &ClipTable) -> ClipMap {
        ClipMap::resolve(
            &[
                row(0, 13, PlugClip::Index(0), false),
                row(16, 25, PlugClip::Name("draw".into()), true),
                row(26, 30, PlugClip::Index(1), false),
                row(28, 40, PlugClip::Index(2), false),
            ],
            clips,
        )
        .unwrap()
    }

    /// Joint 1's x position in the plug character's current pose.
    fn joint_x(animation: &mut Animation<'_>) -> f32 {
        animation.pose().joint_matrices()[1].w_axis.x
    }

    // CHR-035: a plug starts on its clip 0, looped; a wearer clip in no row (or no wearer clip) keeps the plug's
    // clip; a row naming the playing clip does not restart it; a `once` row plays its clip once and holds its end; the
    // first row covering the wearer's clip wins. The pose is the plug character's own animation at that clip and
    // frame.
    #[test]
    fn chr_035_clip_map_starts_on_clip_0_keeps_and_holds_clips() {
        let bow = Bow::new();
        let map = map(&bow.clips);
        let mut plug = bow.animation();
        assert_eq!((plug.main().clip, plug.main().once_and_hold), (0, false));

        // Clip 0 loops: 1.5 s of a 1 s clip wraps to frame 5 (joint 1 at 50 m).
        map.tick(&mut plug, Some(14), 1.5).unwrap();
        assert_eq!(plug.main().clip, 0, "an unmapped wearer clip keeps clip 0");
        assert!((plug.main().frame - 5.0).abs() < 1e-4, "{:?}", plug.main());
        assert_eq!(plug.main().loop_count, 1);
        assert!((joint_x(&mut plug) - 50.0).abs() < 1e-3);
        map.tick(&mut plug, Some(3), 0.2).unwrap();
        assert_eq!(plug.main().clip, 0);
        assert!(
            (plug.main().frame - 7.0).abs() < 1e-4,
            "the playing clip 0 is not restarted"
        );

        // Wearer slot 16 chooses `draw` once: it starts at its first frame and holds its end.
        map.tick(&mut plug, Some(16), 0.1).unwrap();
        assert_eq!((plug.main().clip, plug.main().once_and_hold), (2, true));
        assert!((plug.main().frame - 21.0).abs() < 1e-4, "{:?}", plug.main());
        map.tick(&mut plug, Some(25), 1.0).unwrap();
        assert_eq!(plug.main().clip, 2);
        assert_eq!(plug.main().frame, 24.0, "a once clip holds its end");
        // Another wearer slot of the same row, and a wearer clip in no row, keep the held clip.
        map.tick(&mut plug, Some(20), 0.5).unwrap();
        map.tick(&mut plug, Some(15), 0.5).unwrap();
        map.tick(&mut plug, None, 0.5).unwrap();
        assert_eq!((plug.main().clip, plug.main().frame), (2, 24.0));
        assert!((joint_x(&mut plug) - 100.0).abs() < 1e-3, "past the last key");

        // Overlapping rows: 28 is in rows 2 and 3; the first wins.
        map.tick(&mut plug, Some(28), 0.25).unwrap();
        assert_eq!((plug.main().clip, plug.main().once_and_hold), (1, false));
        assert!((plug.main().frame - 12.5).abs() < 1e-4);
        map.tick(&mut plug, Some(31), 0.0).unwrap();
        assert_eq!(plug.main().clip, 2);
        assert_eq!(map.choose(41), None);
        assert_eq!(map.start_of(41), MappedClip { clip: 0, once: false });
        assert_eq!(map.start_of(17), MappedClip { clip: 2, once: true });
    }

    // CHR-035: the plug character advances by the frame time at rate 1, however fast the wearer's clip plays.
    #[test]
    fn chr_035_plug_clock_runs_at_rate_1_whatever_the_wearer_speed() {
        let wearer = Bow::new();
        let bow = Bow::new();
        let map = map(&bow.clips);
        for speed in [0.25, 1.0, 3.0] {
            let mut body = wearer.animation();
            let mut plug = bow.animation();
            for _ in 0..4 {
                body.advance(Playback::Step { seconds: 0.05, speed }).unwrap();
                map.tick(&mut plug, wearer_clip(&body), 0.05).unwrap();
            }
            assert!((body.main().frame - 2.0 * speed).abs() < 1e-4, "{speed}");
            assert!(
                (plug.main().frame - 2.0).abs() < 1e-4,
                "speed {speed}: {:?}",
                plug.main()
            );
        }
    }

    // CHR-035: the wearer's clip slot index is its upper-body clip while one plays, else its main clip.
    #[test]
    fn chr_035_wearer_clip_is_the_active_clip() {
        let bow = Bow::new();
        let mut body = bow.animation();
        assert_eq!(wearer_clip(&body), Some(0));
        body.start_main(1, StartOptions::default()).unwrap();
        assert_eq!(wearer_clip(&body), Some(1));
        // A wearer with an upper body (joint 1) playing an upper-body clip: that clip, until it ends.
        let layers = Layers {
            lower: None,
            upper: Some(JointRange {
                first: JointRef::Index(1),
                last: JointRef::Index(1),
            }),
        };
        let mut body = Animation::new(
            &bow.skeleton,
            &bow.timeline,
            &bow.clips,
            0,
            &layers,
            SpeedLimits::default(),
        )
        .unwrap();
        body.start_main(1, StartOptions::default()).unwrap();
        body.start_upper(2, 0.0).unwrap();
        assert_eq!(
            wearer_clip(&body),
            Some(2),
            "the upper-body clip is not the wearer's clip"
        );
        body.clear_upper();
        assert_eq!(wearer_clip(&body), Some(1));
        let empty = ClipTable::new(Vec::new()).unwrap();
        let idle = Animation::new(
            &bow.skeleton,
            &bow.timeline,
            &empty,
            0,
            &Layers::default(),
            SpeedLimits::default(),
        )
        .unwrap();
        assert_eq!(wearer_clip(&idle), None);
    }

    // CHR-035: a row naming a clip the plug character lacks is refused, by index or by name.
    #[test]
    fn chr_035_clip_map_rows_resolve_against_the_plug_clips() {
        let bow = Bow::new();
        let missing = ClipMap::resolve(&[row(0, 0, PlugClip::Index(3), false)], &bow.clips).unwrap_err();
        assert_eq!(
            missing,
            ClipMapError {
                row: 0,
                clip: PlugClip::Index(3)
            }
        );
        let missing = ClipMap::resolve(
            &[
                row(0, 0, PlugClip::Index(2), false),
                row(1, 1, PlugClip::Name("loose".into()), false),
            ],
            &bow.clips,
        )
        .unwrap_err();
        assert_eq!(missing.row, 1);
        let map = ClipMap::resolve(&[row(4, 9, PlugClip::Name("fire".into()), true)], &bow.clips).unwrap();
        assert_eq!(map.choose(4), Some(MappedClip { clip: 1, once: true }));
        assert_eq!(map.choose(9), Some(MappedClip { clip: 1, once: true }));
        assert_eq!(map.choose(10), None);
    }

    // CHR-035: the plug character is placed at plug matrix × current joint matrix × wearer placement (CHR-031), then
    // its own scale.
    #[test]
    fn chr_035_plug_character_is_placed_on_the_joint() {
        let mut plug = Plug::skeletal("items/bow.cschr", JointRef::Index(1), Vec::new());
        plug.offset = [0.0, 1.0, 0.0];
        plug.scale = [2.0, 2.0, 2.0];
        plug.rotation = [0.0, 0.0, 1.0, 0.0];
        let joint = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 5.0, 6.0, 7.0, 1.0,
        ];
        let placement = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 100.0, 0.0, 0.0, 1.0,
        ];
        let world = inner_placement(&plug, &joint, &placement, [1.0, 3.0, 1.0]);
        // (0, 1, 0) in the plug character: its scale (0, 3, 0), the plug's 180° about z and scale 2 (0, −6, 0)
        // plus offset × scale (0, 2, 0), the joint (+5, +6, +7), the placement (+100, 0, 0).
        let point = transform_point(&world, [0.0, 1.0, 0.0]);
        let expected = [105.0, 2.0, 7.0];
        for (got, want) in point.iter().zip(expected) {
            assert!((got - want).abs() < 1e-4, "{point:?}");
        }
        // Moving the joint moves the plug character with it.
        let mut moved = joint;
        moved[12] += 1.0;
        let point = transform_point(
            &inner_placement(&plug, &moved, &placement, [1.0, 3.0, 1.0]),
            [0.0; 3],
        );
        assert!((point[0] - 106.0).abs() < 1e-4, "{point:?}");
    }

    // CHR-035: the plug character draws its parts only: never its collision part or a plug (or effect plug) of its
    // own.
    #[test]
    fn chr_035_plug_character_draws_no_collision_or_plugs() {
        let mut descriptor = Character::new("items/bow.glb", "items/bow_anim.glb", "items/bow.csclips");
        descriptor
            .parts
            .insert("limbs".into(), "items/bow_limbs.glb".into());
        descriptor
            .parts
            .insert("string".into(), "items/bow_string.glb".into());
        descriptor.collision = Some("items/bow_hit.glb".into());
        descriptor.plugs.insert(
            "arrow".into(),
            PlugEntry {
                plug: "items/arrow.csplug".into(),
                joint: None,
            },
        );
        assert_eq!(
            inner_parts(&descriptor),
            [
                ("limbs", "items/bow_limbs.glb"),
                ("string", "items/bow_string.glb")
            ]
        );
    }
}
