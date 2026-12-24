#![allow(clippy::unwrap_used)]

use super::*;
use crate::collision::{FaceTest, segment_hit};
use cs_profile::{
    Profile,
    engine::{engine_tables, profile_schema},
};

struct Ground<'a> {
    height: fn(Vec2) -> f32,
    edge: Option<f32>,
    walls: &'a [[Vec3; 3]],
    surface: Option<Hit>,
    characters: &'a [CharacterContact<'a>],
    uphill_refused: bool,
    /// Terrain steep enough to refuse an uphill step from these points (TER-034).
    steep_under: Option<fn(Vec2) -> bool>,
}

impl MovementWorld for Ground<'_> {
    fn inside(&self, point: Vec2) -> bool {
        self.edge.is_none_or(|edge| point.y <= edge)
    }

    fn terrain_height(&self, point: Vec2) -> Option<f32> {
        self.inside(point).then(|| (self.height)(point))
    }

    fn terrain_allows(&self, from: Vec2, to: Vec2) -> bool {
        (!self.uphill_refused || to.y < from.y) && !self.steep_under.is_some_and(|steep| steep(from))
    }

    fn surface(&self, _: Vec2, _: f32) -> Option<Hit> {
        self.surface
    }

    fn probe(&self, from: Vec3, direction: Vec3, metres: f32, height: Option<f32>) -> Option<Hit> {
        let from = from + Vec3::Y * height.unwrap_or(0.5);
        self.walls
            .iter()
            .filter_map(|wall| {
                segment_hit(
                    from,
                    from + direction * (metres + 0.1),
                    *wall,
                    FaceTest::Front,
                    0.0,
                )
            })
            .min_by(|a, b| a.t.total_cmp(&b.t))
    }

    fn characters(&self) -> &[CharacterContact<'_>] {
        self.characters
    }
}

fn setup() -> (MovementSettings, Mover, Step) {
    let profile = Profile::defaults(&profile_schema().unwrap(), &engine_tables().unwrap());
    let settings = MovementSettings::from_profile(&profile);
    let mover = Mover::new(Vec3::ZERO, 0.0, &settings);
    let step = Step {
        travel_limit: None,
        dt: 0.1,
        zone: 7,
        gm: false,
        speed_factor: 1.0,
        gm_turbo: false,
        free_move_factor: 0.0,
        body: Body {
            height: 1.8,
            radius: 1.0,
            nation: 1,
            turns: true,
        },
    };
    (settings, mover, step)
}

fn flat() -> Ground<'static> {
    Ground {
        height: |_| 0.0,
        edge: None,
        walls: &[],
        surface: None,
        characters: &[],
        uphill_refused: false,
        steep_under: None,
    }
}

fn close(a: f32, b: f32) {
    assert!((a - b).abs() < 0.0001, "{a} != {b}");
}

#[test]
fn t_inp_097_placement_ground_and_target_height() {
    let (mut settings, mut mover, step) = setup();
    let sent = Vec3::new(2.0, 4.70, 3.0);
    // Q-2239: outdoors a surface nearer to the sent height than the terrain wins wherever it lies (above the sent
    // height + 1 or below the terrain), and a farther one only between the terrain and the sent height + 1.
    let cases: [(Ground<'_>, bool, f32); 14] = [
        (
            Ground {
                height: |_| 4.7412,
                ..flat()
            },
            false,
            4.7412,
        ),
        (flat(), false, 0.0),
        (placement_surface(sent.y + 0.5), false, sent.y + 0.5),
        (placement_surface(sent.y + 1.0), false, sent.y + 1.0),
        (placement_surface(sent.y + 1.5), false, sent.y + 1.5),
        (placement_surface(sent.y + 1.5), true, sent.y + 1.5),
        (placement_surface(-0.25), true, 0.0),
        (
            Ground {
                height: |_| 4.0,
                ..placement_surface(sent.y + 1.5)
            },
            false,
            4.0,
        ),
        (
            Ground {
                height: |_| 4.0,
                ..placement_surface(sent.y + 0.8)
            },
            false,
            sent.y + 0.8,
        ),
        (
            Ground {
                height: |_| 4.0,
                ..placement_surface(3.0)
            },
            false,
            4.0,
        ),
        (
            Ground {
                height: |_| 6.0,
                ..placement_surface(5.0)
            },
            false,
            5.0,
        ),
        (
            Ground {
                height: |_| 6.0,
                ..placement_surface(5.0)
            },
            true,
            6.0,
        ),
        (placement_surface(-0.25), false, 0.0),
        (
            Ground {
                edge: Some(2.0),
                ..flat()
            },
            false,
            sent.y,
        ),
    ];
    for (world, indoor, expected) in cases {
        settings.indoor_zones = if indoor {
            vec![u32::from(step.zone)]
        } else {
            vec![]
        };
        mover.place(sent, 0.75, false);
        assert!(mover.ground_placement(&world, &settings, step.zone, false));
        assert_eq!(mover.position, sent.with_y(expected));
        assert_eq!(mover.heading, 0.75);
        assert_eq!(mover.target_height, expected);
        for _ in 0..3 {
            mover.advance(&world, &settings, step);
            assert_eq!(mover.position.y, expected);
            assert_eq!(mover.fall_speed, 0.0);
        }
    }
}

fn placement_surface(y: f32) -> Ground<'static> {
    Ground {
        surface: Some(Hit {
            t: 1.0,
            point: Vec3::Y * y,
            normal: Vec3::Y,
        }),
        ..flat()
    }
}

/// A zone collision over x and z from 0 to 4 holding one upward floor at each of `heights`.
fn floors(heights: &[f32]) -> crate::collision::ZoneCollision {
    use crate::collision::{CellKind, Face, Grid, MainCell, ZoneCollision};
    ZoneCollision {
        grid: Grid {
            origin: Vec2::ZERO,
            sub_cell_size: 4.0,
            sub_cells_per_cell: 1,
            cells_x: 1,
            cells_z: 1,
        },
        ray_top: 100.0,
        cells: vec![MainCell {
            kind: CellKind::Normal,
            face_lists: vec![(0..heights.len() as u32).collect()],
            arrival_face_lists: vec![],
        }],
        faces: heights
            .iter()
            .map(|&y| Face {
                vertices: [
                    Vec3::new(0.0, y, 0.0),
                    Vec3::new(0.0, y, 4.0),
                    Vec3::new(4.0, y, 0.0),
                ],
                flags: 0,
            })
            .collect(),
        arrival_faces: None,
    }
}

/// INP-097 (Q-2239): the surface is the one nearest to the sent height + 1, above or below the terrain. With no height
/// sent (0), terrain at 12.64 and floors at 12.70 and 11.19, the floor below the terrain is nearer to 0 than the
/// terrain and wins outdoors; with only the floor above, the terrain wins; indoors the higher of the terrain and that
/// surface wins. Floors at 4.30 and 5.25 under a sent 4.70 pick 5.25, the one nearest to 5.70, not 4.30.
#[test]
fn t_inp_097_placement_takes_the_surface_nearest_the_sent_height_plus_one() {
    let (mut settings, _, step) = setup();
    let profile = Profile::defaults(&profile_schema().unwrap(), &engine_tables().unwrap());
    let world = |heights: &[f32], terrain: fn(Vec2) -> f32| ZoneWorld {
        collision: floors(heights),
        settings: crate::collision::CollisionSettings::from_profile(&profile).unwrap(),
        terrain,
    };
    let point = Vec2::ONE;
    // The floors, the terrain, the sent height, and the outdoor and indoor heights.
    type Case = (&'static [f32], fn(Vec2) -> f32, f32, f32, f32);
    let cases: [Case; 3] = [
        (&[12.70, 11.19], |_| 12.64, 0.0, 11.19, 12.64),
        (&[12.70], |_| 12.64, 0.0, 12.64, 12.70),
        (&[4.30, 5.25], |_| 0.0, 4.70, 5.25, 5.25),
    ];
    for (heights, terrain, sent, outdoor, indoor) in cases {
        let world = world(heights, terrain);
        settings.indoor_zones = vec![];
        close(
            placement_height(&world, &settings, step.zone, point, sent).unwrap(),
            outdoor,
        );
        settings.indoor_zones = vec![u32::from(step.zone)];
        close(
            placement_height(&world, &settings, step.zone, point, sent).unwrap(),
            indoor,
        );
    }
}

#[test]
fn t_inp_098_correction_supersedes_pending_placement() {
    let (settings, mut mover, step) = setup();
    mover.place(Vec3::Y * 4.70, 0.0, false);
    let corrected = Vec3::new(2.0, 3.0, 4.0);
    mover.correct(corrected, 0.75);
    mover.advance(&flat(), &settings, step);
    assert_eq!(mover.position, corrected);
    assert_eq!(mover.target_height, corrected.y);
    assert_eq!(mover.heading, 0.75);
}

#[test]
fn t_inp_097_stacked_surfaces_are_filtered_before_selecting_the_nearest() {
    use crate::collision::{CellKind, Face, Grid, MainCell, ZoneCollision};

    let faces = [4.65, 5.20, 6.20]
        .map(|y| Face {
            vertices: [
                Vec3::new(0.0, y, 0.0),
                Vec3::new(0.0, y, 4.0),
                Vec3::new(4.0, y, 0.0),
            ],
            flags: 0,
        })
        .to_vec();
    let collision = ZoneCollision {
        grid: Grid {
            origin: Vec2::ZERO,
            sub_cell_size: 4.0,
            sub_cells_per_cell: 1,
            cells_x: 1,
            cells_z: 1,
        },
        ray_top: 10.0,
        cells: vec![MainCell {
            kind: CellKind::Normal,
            face_lists: vec![vec![0, 1, 2]],
            arrival_face_lists: vec![],
        }],
        faces,
        arrival_faces: None,
    };
    let point = Vec2::ONE;
    close(collision.nearest_surface(point, 4.70).unwrap().point.y, 4.65);
    close(
        collision
            .nearest_surface_where(point, 4.70, |y| y > 4.68 && y < 5.70)
            .unwrap()
            .point
            .y,
        5.20,
    );
}

#[test]
fn t_inp_07_gaits_turning_and_locks() {
    let (settings, mut mover, mut step) = setup();
    let ground = flat();
    assert_eq!(mover.toggle_sit(), Some(true));
    let start = mover.command(Command::Forward, &ground, &settings, step, true);
    assert_eq!(start.posture, Some(false));
    assert!(start.start);
    assert_eq!(mover.mode.action(), "run");
    close(mover.speed(&settings, step), 4.5);
    mover.toggle_run();
    assert_eq!(mover.mode.action(), "walk");
    close(mover.speed(&settings, step), 1.5);
    mover.command(Command::Back, &ground, &settings, step, false);
    mover.toggle_run();
    assert_eq!(mover.mode.action(), "walk_back");
    close(mover.speed(&settings, step), -1.5);
    assert!(mover.turn_toward(6.0, &ground, &settings, step));
    close(mover.heading, 6.0);
    step.body.turns = false;
    assert!(!mover.turn_toward(1.0, &ground, &settings, step));
    assert!(mover.turn(1.0, &ground, &settings, step));

    mover.form = Form {
        speed: 3.0,
        turn_locked: true,
        disabled: vec!["toggle_run".into()],
        ..Form::default()
    };
    assert!(!mover.turn(0.5, &ground, &settings, step));
    mover.toggle_run();
    assert!(mover.running);
    step.gm = true;
    step.gm_turbo = true;
    step.free_move_factor = 2.0;
    step.speed_factor = 1.5;
    close(mover.speed(&settings, step), -90.0);
    mover.stop();
    for lock in [
        Locks {
            dead: true,
            ..Locks::default()
        },
        Locks {
            awaiting_placement: true,
            ..Locks::default()
        },
        Locks {
            stunned: true,
            ..Locks::default()
        },
        Locks {
            rooted: true,
            ..Locks::default()
        },
        Locks {
            merchant: true,
            ..Locks::default()
        },
    ] {
        mover.locks = lock;
        let refused = mover.command(Command::Forward, &ground, &settings, step, true);
        assert_eq!(refused.merchant_question, lock.merchant);
        assert!(!refused.start);
        assert_eq!(mover.mode, Mode::Stopped);
    }
    mover.locks = Locks {
        casting: true,
        ..Locks::default()
    };
    assert_eq!(mover.toggle_sit(), None);
    mover.locks = Locks {
        changing_posture: true,
        ..Locks::default()
    };
    assert_eq!(mover.toggle_sit(), None);
    mover.locks = Locks::default();
    mover.form.move_locked = true;
    assert!(
        !mover
            .command(Command::AutoRun, &ground, &settings, step, true)
            .start
    );
}

#[test]
fn t_inp_08_crossing_a_destination_and_blocked_auto_run() {
    let (mut settings, mut mover, mut step) = setup();
    step.dt = 0.2;
    settings.arrive = 0.01;
    mover.destination = Some(Vec3::Z * 0.8);
    let ground = flat();
    assert!(
        mover
            .command(Command::Forward, &ground, &settings, step, true)
            .start
    );
    assert!(mover.advance(&ground, &settings, step).stop);
    close(mover.position.z, 0.9);
    close(mover.heading, 0.0);

    for stays in [false, true] {
        settings.auto_run_stays_after_block = stays;
        assert!(
            mover
                .command(Command::AutoRun, &ground, &settings, step, true)
                .start
        );
        let edge = Ground {
            edge: Some(mover.position.z + 0.1),
            ..flat()
        };
        assert!(mover.advance(&edge, &settings, step).blocked);
        assert_eq!(mover.auto_run, stays);
        if stays {
            assert!(
                mover
                    .command(Command::AutoRun, &ground, &settings, step, true)
                    .stop
            );
        }
    }
}

#[test]
fn t_inp_09_wall_slide_slope_map_edge_and_indoor_limits() {
    let (mut settings, mut mover, mut step) = setup();
    let wall = [
        Vec3::new(-2.0, -2.0, 0.2),
        Vec3::new(0.0, 3.0, 0.2),
        Vec3::new(2.0, -2.0, 0.2),
    ];
    let blocked = Ground {
        walls: &[wall],
        ..flat()
    };
    mover.heading = std::f32::consts::FRAC_PI_4;
    assert!(
        mover
            .command(Command::Forward, &blocked, &settings, step, true)
            .blocked
    );
    assert_eq!(mover.position, Vec3::ZERO);
    settings.slide = true;
    assert!(
        mover
            .command(Command::Forward, &blocked, &settings, step, true)
            .start
    );
    mover.advance(&blocked, &settings, step);
    close(mover.position.x, 0.45 * std::f32::consts::FRAC_1_SQRT_2);
    close(mover.position.z, 0.0);

    mover.place(Vec3::ZERO, 0.0, false);
    let slope = Ground {
        height: |point| point.y,
        uphill_refused: true,
        ..flat()
    };
    assert!(mover.advance(&slope, &settings, step).blocked);
    step.gm = true;
    assert!(
        mover
            .command(Command::Forward, &slope, &settings, step, true)
            .start
    );
    mover.advance(&slope, &settings, step);
    close(mover.position.y, 0.45);
    let edge = Ground {
        edge: Some(0.5),
        ..flat()
    };
    assert!(mover.advance(&edge, &settings, step).blocked);

    mover.place(Vec3::ZERO, 0.0, false);
    settings.indoor_zones.push(u32::from(step.zone));
    step.gm = false;
    let stair = Ground {
        height: |point| if point.y > 0.0 { 0.7 } else { 0.0 },
        ..flat()
    };
    assert!(
        mover
            .command(Command::Forward, &stair, &settings, step, true)
            .blocked
    );
}

/// TST-042A: a refused step names the check that refused it, on the outcome and on the mover, whether the start of a
/// move or a later frame was refused; a step that moves clears it.
#[test]
fn tst_042a_a_refused_step_names_its_check() {
    let (mut settings, mut mover, mut step) = setup();
    let wall = [
        Vec3::new(-2.0, -2.0, 0.2),
        Vec3::new(0.0, 3.0, 0.2),
        Vec3::new(2.0, -2.0, 0.2),
    ];
    let blocked = Ground {
        walls: &[wall],
        ..flat()
    };
    let outcome = mover.command(Command::Forward, &blocked, &settings, step, true);
    assert_eq!(outcome.refusal, Some(Refusal::ObjectFace));
    assert_eq!(mover.refusal, Some(Refusal::ObjectFace));

    let outcome = mover.command(Command::Forward, &flat(), &settings, step, true);
    assert!(outcome.start && outcome.refusal.is_none());
    mover.advance(&flat(), &settings, step);
    assert_eq!(mover.refusal, None);

    mover.place(Vec3::ZERO, 0.0, false);
    let slope = Ground {
        height: |point| point.y,
        uphill_refused: true,
        ..flat()
    };
    let outcome = mover.advance(&slope, &settings, step);
    assert_eq!(outcome.refusal, Some(Refusal::TerrainSlope));
    assert_eq!(mover.refusal, Some(Refusal::TerrainSlope));

    mover.place(Vec3::ZERO, 0.0, false);
    assert!(
        mover
            .command(Command::Forward, &flat(), &settings, step, true)
            .start
    );
    let edge = Ground {
        edge: Some(0.2),
        ..flat()
    };
    assert_eq!(
        mover.advance(&edge, &settings, step).refusal,
        Some(Refusal::ZoneEdge)
    );

    mover.place(Vec3::ZERO, 0.0, false);
    settings.indoor_zones.push(u32::from(step.zone));
    step.gm = false;
    let stair = Ground {
        height: |point| if point.y > 0.0 { 0.7 } else { 0.0 },
        ..flat()
    };
    let outcome = mover.command(Command::Forward, &stair, &settings, step, true);
    assert_eq!(outcome.refusal, Some(Refusal::GroundStep));
    assert_eq!(Refusal::GroundStep.name(), "ground step");
}

#[test]
fn t_inp_09_surface_height_ledge_and_standing_fall() {
    let (mut settings, _, mut step) = setup();
    step.dt = 0.01;
    let surface = |y| {
        Some(Hit {
            t: 1.0,
            point: Vec3::Y * y,
            normal: Vec3::Y,
        })
    };
    for (height, expected) in [(0.2, 0.2), (0.3, 0.0)] {
        let mut mover = Mover::new(Vec3::ZERO, 0.0, &settings);
        let ground = Ground {
            surface: surface(height),
            ..flat()
        };
        mover.command(Command::Forward, &ground, &settings, step, true);
        mover.advance(&ground, &settings, step);
        close(mover.position.y, expected);
    }
    for stock in [false, true] {
        settings.stock_frame_scaling = stock;
        step.dt = 1.0 / 60.0;
        let mut mover = Mover::new(Vec3::Y, 0.0, &settings);
        mover.command(Command::Forward, &flat(), &settings, step, true);
        mover.advance(&flat(), &settings, step);
        close(mover.position.y, 1.0 - 588.0 / 3600.0);
        mover.stop();
        mover.advance(&flat(), &settings, step);
        close(mover.position.y, 1.0 - 3.0 * 588.0 / 3600.0);
        mover.advance(&flat(), &settings, step);
        mover.advance(&flat(), &settings, step);
        close(mover.position.y, 0.0);
    }
}

#[test]
fn t_inp_09_character_selection_and_walk_on() {
    let (mut settings, mut mover, step) = setup();
    let player = CharacterContact {
        position: Vec3::Z,
        height: 1.8,
        nation: 2,
        look: 4,
        player: true,
        gm: false,
        alive: true,
        hostile: true,
        linked_to_object: false,
        walk_on: false,
        platform: false,
        triangles: &[],
    };
    for (contact, blocked) in [
        (player, true),
        (
            CharacterContact {
                hostile: false,
                ..player
            },
            false,
        ),
        (CharacterContact { gm: true, ..player }, false),
        (
            CharacterContact {
                linked_to_object: true,
                ..player
            },
            false,
        ),
    ] {
        let ground = Ground {
            characters: &[contact],
            ..flat()
        };
        assert_eq!(
            mover
                .command(Command::Forward, &ground, &settings, step, true)
                .blocked,
            blocked
        );
        mover.stop();
    }
    let npc = CharacterContact {
        player: false,
        hostile: false,
        ..player
    };
    settings.npc_always.push(npc.look);
    let ground = Ground {
        characters: &[npc],
        ..flat()
    };
    assert!(
        mover
            .command(Command::Forward, &ground, &settings, step, true)
            .blocked
    );
    settings.npc_never.push(npc.look);
    assert!(
        mover
            .command(Command::Forward, &ground, &settings, step, true)
            .start
    );

    // The walking surface is below the feet at the destination, above the terrain.
    mover.position = Vec3::Y * 0.25;
    mover.target_height = mover.position.y;
    let bridge = [[
        Vec3::new(-2.0, 0.2, 0.0),
        Vec3::new(0.0, 0.2, 2.0),
        Vec3::new(2.0, 0.2, 0.0),
    ]];
    let bridge = CharacterContact {
        walk_on: true,
        triangles: &bridge,
        ..npc
    };
    let ground = Ground {
        characters: &[bridge],
        ..flat()
    };
    mover.advance(&ground, &settings, step);
    close(mover.position.y, 0.2);
}

#[test]
fn t_inp_07_and_09_form_radius_probes_refuse_turn_and_step() {
    let (settings, mut mover, mut step) = setup();
    let wall = [
        Vec3::new(-3.0, -2.0, 1.3),
        Vec3::new(0.0, 3.0, 1.3),
        Vec3::new(3.0, -2.0, 1.3),
    ];
    let world = Ground {
        walls: &[wall],
        ..flat()
    };
    assert!(mover.turn(0.1, &world, &settings, step));
    mover.form.turn_probe = 1.0;
    assert!(!mover.turn(0.0, &world, &settings, step));
    close(mover.heading, 0.1);
    assert!(
        mover
            .command(Command::Forward, &world, &settings, step, true)
            .blocked
    );
    step.gm = true;
    assert!(mover.turn(0.0, &world, &settings, step));
    assert!(
        mover
            .command(Command::Forward, &world, &settings, step, true)
            .start
    );
}

#[test]
fn t_inp_09_walk_on_hit_uses_only_the_low_probe_and_ground_height() {
    let (settings, mut mover, step) = setup();
    let bridge = [[
        Vec3::new(-2.0, 0.2, 0.0),
        Vec3::new(0.0, 0.2, 2.0),
        Vec3::new(2.0, 0.2, 0.0),
    ]];
    let platform = CharacterContact {
        position: Vec3::Z,
        height: 1.8,
        nation: 2,
        look: 1,
        player: false,
        gm: false,
        alive: true,
        hostile: true,
        linked_to_object: false,
        walk_on: true,
        platform: false,
        triangles: &bridge,
    };
    let blocker = CharacterContact {
        walk_on: false,
        triangles: &[],
        ..platform
    };
    let wall = |bottom, top| {
        [
            Vec3::new(-2.0, bottom, 0.2),
            Vec3::new(0.0, top, 0.2),
            Vec3::new(2.0, bottom, 0.2),
        ]
    };
    for (walls, expected_y) in [([wall(0.72, 0.81)], Some(0.3)), ([wall(0.83, 0.93)], None)] {
        mover.position = Vec3::Y * 0.25;
        mover.target_height = mover.position.y;
        mover.mode = Mode::Run;
        let surface = Hit {
            point: Vec3::Y * 0.3,
            normal: Vec3::Y,
            t: 0.0,
        };
        let ground = Ground {
            walls: &walls,
            surface: Some(surface),
            characters: &[platform, blocker],
            ..flat()
        };
        let outcome = mover.advance(&ground, &settings, step);
        if let Some(height) = expected_y {
            assert!(!outcome.blocked);
            close(mover.position.y, height);
            assert!(mover.position.z > 0.0);
        } else {
            assert!(outcome.blocked);
            assert_eq!(mover.position, Vec3::Y * 0.25);
        }
    }
}

// INP-002: heading 0 faces +z, and turning left (a larger heading) swings the facing toward +x.
#[test]
fn inp_002_heading_faces_sin_cos_and_turning_left_increases_it() {
    let close = |a: Vec3, b: Vec3| assert!(a.abs_diff_eq(b, 1e-6), "{a} != {b}");
    close(facing(0.0), Vec3::Z);
    close(facing(std::f32::consts::FRAC_PI_2), Vec3::X);
    close(facing(-std::f32::consts::FRAC_PI_2), Vec3::NEG_X);
    close(facing(std::f32::consts::PI), Vec3::NEG_Z);
    let left = facing(0.25);
    assert!(left.x > 0.0 && left.y == 0.0);
    assert!((left.length() - 1.0).abs() < 1e-6);
}

/// Zone faces over a heightfield, probing as `ZoneGeometry` does when no placed object is near.
struct ZoneWorld {
    collision: crate::collision::ZoneCollision,
    settings: crate::collision::CollisionSettings,
    terrain: fn(Vec2) -> f32,
}

impl MovementWorld for ZoneWorld {
    fn inside(&self, _: Vec2) -> bool {
        true
    }

    fn terrain_height(&self, point: Vec2) -> Option<f32> {
        Some((self.terrain)(point))
    }

    fn terrain_allows(&self, _: Vec2, _: Vec2) -> bool {
        true
    }

    fn surface(&self, point: Vec2, reference_y: f32) -> Option<Hit> {
        self.collision.nearest_surface(point, reference_y)
    }

    fn probe(&self, from: Vec3, direction: Vec3, metres: f32, height: Option<f32>) -> Option<Hit> {
        let settings = crate::collision::CollisionSettings {
            probe_height: height.unwrap_or(self.settings.probe_height),
            ..self.settings
        };
        self.collision
            .movement_probe(from, direction, metres, &settings, None)
            .hit
    }

    fn probe_height(&self) -> f32 {
        self.settings.probe_height
    }
}

/// A zone with s = 4 m and k = 4 (the ZON-110 defaults) over x 320 … 368, z −480 … −432, holding a
/// boundary wall across x 340.44 … 351.05 at z ≈ −465.6 from −5000 to +5000 in y (the zone's ray top),
/// with both facing pairs, listed in the sub-cells i 5 … 7 of row j 3 that it crosses.
fn tall_wall_world(terrain: fn(Vec2) -> f32) -> ZoneWorld {
    use crate::collision::{CellKind, CollisionSettings, Face, Grid, MainCell, ZoneCollision};
    let corner = |x: f32, z: f32, y: f32| Vec3::new(x, y, z);
    let [a, b, c, d] = [
        corner(340.44, -465.63, -5000.0),
        corner(351.05, -465.54, -5000.0),
        corner(351.05, -465.54, 5000.0),
        corner(340.44, -465.63, 5000.0),
    ];
    let mut cells = vec![
        MainCell {
            kind: CellKind::Normal,
            face_lists: vec![Vec::new(); 16],
            arrival_face_lists: Vec::new(),
        };
        9
    ];
    for i in 5_usize..8 {
        *cells
            .get_mut(i / 4)
            .unwrap()
            .face_lists
            .get_mut(3 * 4 + i % 4)
            .unwrap() = (0..4).collect();
    }
    let profile = Profile::defaults(&profile_schema().unwrap(), &engine_tables().unwrap());
    ZoneWorld {
        collision: ZoneCollision {
            grid: Grid {
                origin: Vec2::new(320.0, -480.0),
                sub_cell_size: 4.0,
                sub_cells_per_cell: 4,
                cells_x: 3,
                cells_z: 3,
            },
            ray_top: 5000.0,
            cells,
            faces: [[a, b, c], [a, c, d], [a, d, c], [a, c, b]]
                .map(|vertices| Face { vertices, flags: 0 })
                .to_vec(),
            arrival_faces: None,
        },
        settings: CollisionSettings::from_profile(&profile).unwrap(),
        terrain,
    }
}

/// INP-089 step 2 tilts u towards the terrain at N for a walker on the terrain, and INP-091 then
/// compares the probe's t along that u with the horizontal step. A walker one frame short of a
/// boundary wall on a 0.6 slope must still be stopped by it, as on level ground.
#[test]
fn zon_045_a_walker_on_sloped_terrain_does_not_step_through_a_tall_wall() {
    const WALL_Z: f32 = -465.585_4; // the front face's z at x = 345.7
    let (settings, _, mut step) = setup();
    let level = tall_wall_world(|_| 16.0);
    let slope = tall_wall_world(|p| 16.0 + (WALL_Z - p.y) * 0.6);
    // Walking at 1.5 m/s, s = 1.5 dt and m = s + 1.5 × 0.0016667; with u tilted by the 0.6 slope, the
    // probe reaches the wall at t = D / 0.857, so a gap D in m × 0.857 … s is not refused.
    for (fps, gap) in [(30.0, 0.048), (60.0, 0.0245)] {
        step.dt = 1.0 / fps;
        for (name, world) in [("level", &level), ("0.6 slope", &slope)] {
            let z = WALL_Z + gap;
            let start = Vec3::new(345.7, (world.terrain)(Vec2::new(345.7, z)), z);
            let mut mover = Mover::new(start, std::f32::consts::PI, &settings);
            mover.running = false;
            let command = mover.command(Command::Forward, world, &settings, step, true);
            let advance = mover.advance(world, &settings, step);
            assert!(
                command.blocked && mover.position == start,
                "{name} at {fps} Hz, {gap} m short of the wall: not blocked ({:?}, {:?}); moved from \
                 z {} to {}, the wall is at {WALL_Z}",
                command.blocked,
                advance.blocked,
                start.z,
                mover.position.z,
            );
        }
    }
}

#[test]
fn inp_092_a_step_off_an_object_onto_terrain_tests_the_slope_at_the_next_position() {
    // The walker stands on an object surface (a bridge deck end) at y 1.0 above a steep bank; the next position is
    // flat terrain a little higher. INP-092 applies TER-034 at N, so the steep bank under P doesn't refuse the step.
    let (settings, mut mover, step) = setup();
    let ground = Ground {
        height: |point| if point.y < 0.2 { -3.0 } else { 1.04 },
        steep_under: Some(|point| point.y < 0.2),
        ..flat()
    };
    mover.place(Vec3::new(0.0, 1.0, 0.0), 0.0, false);
    assert!(
        mover
            .command(Command::Forward, &ground, &settings, step, true)
            .start
    );
    let outcome = mover.advance(&ground, &settings, step);
    assert!(
        !outcome.blocked,
        "stepping off the deck onto level terrain was refused by the slope under the deck"
    );
    assert!(mover.position.z > 0.2, "moved to z {}", mover.position.z);
    close(mover.position.y, 1.04);

    // The same step from steep terrain onto steep terrain is still refused.
    let (settings, mut mover, step) = setup();
    let steep = Ground {
        height: |point| point.y,
        steep_under: Some(|_| true),
        ..flat()
    };
    mover.place(Vec3::new(0.0, 0.0, 0.0), 0.0, false);
    // The first step is tried when the command starts, so it doesn't start.
    let outcome = mover.command(Command::Forward, &steep, &settings, step, true);
    assert!(outcome.blocked && !outcome.start);
    mover.advance(&steep, &settings, step);
    close(mover.position.z, 0.0);
}
