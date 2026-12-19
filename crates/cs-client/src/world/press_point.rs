//! TST-042 (developer builds): a window point where a left press selects a given character in the world's own pick,
//! as things are drawn, for the smoke run's fallback click. Each candidate is tested with the camera, cursor ray
//! ([`cursor_ray`]) and press pick ([`WorldEntities::press_character`]) a routed left press uses, so the nearer
//! characters' precedence and the selectable test are the world's own. The attack step also chooses its monster by
//! the world's own `target_nearest_enemy` rule ([`KeyTargets`]), so that its choice is the one the key makes.

use cs_engine::scene::camera::{Aabb, Camera};
use cs_platform::{input::CursorPosition, window::PixelSize};
use cs_world::{
    entities::{Entity, EntityId},
    movement::{Vec2, Vec3},
};
use serde::Serialize;

use super::{PickScene, RenderedPicks, Rules, Selection, cursor_ray, nearest_key_target, part_triangles};
use crate::{
    front::FrontRuntime,
    world::{controls::WorldControls, entities::WorldEntities},
};

/// The key the attack step selects its monster with.
const NEAREST_ENEMY: &str = "target_nearest_enemy";

/// Heights on the vertical line through the drawn box's centre, as shares of its height, tried first.
const LINE: [f32; 7] = [0.5, 0.35, 0.65, 0.2, 0.8, 0.1, 0.9];
/// Columns and rows of the grid over the drawn box's window rectangle, tried after the line.
const GRID: u16 = 7;

/// One point a [`WorldPress::search`] tried, in order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PressCandidate {
    /// The window pixel.
    pub point: [f32; 2],
    /// The UI window that would take a press there; such a point is not tested in the pick.
    pub window: Option<String>,
    /// The character a left press there lands on in the world's pick, `None` for none.
    pub lands_on: Option<EntityId>,
    /// Whether that press selects the character it lands on.
    pub selects: bool,
}

/// The outcome of a [`WorldPress::search`]: the first point whose press selects the target, and every point tried.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(crate) struct PressPointSearch {
    pub point: Option<[f32; 2]>,
    pub tried: Vec<PressCandidate>,
}

/// A left press in the world as the world's input step handles it: its entities and rules, the own skill action's
/// cast lock, and the displayed camera, window size and pixel-centre offset (REN-028) the cursor ray is cast with.
pub(crate) struct WorldPress<'a> {
    pub entities: &'a WorldEntities,
    pub rules: Rules<'a>,
    pub casting: bool,
    pub camera: &'a Camera,
    pub size: PixelSize,
    /// The drawn view's projection shift, the profile's `render.pixel_center_offset`.
    pub pixel_offset: f32,
}

impl WorldPress<'_> {
    /// The character a left press at `cursor` lands on and whether the press selects it.
    pub(crate) fn press(
        &self,
        scene: &mut impl PickScene,
        cursor: CursorPosition,
    ) -> (Option<EntityId>, bool) {
        cursor_ray(self.camera, cursor, self.size, self.pixel_offset).map_or((None, false), |ray| {
            let (hit, selects) = self
                .entities
                .press_character(scene, &self.rules, ray, self.casting);
            (hit.map(|hit| hit.id), selects)
        })
    }

    /// The first [`candidates`] point over `bounds`, the target's drawn box, where a left press selects `target`;
    /// a point `window_at` names a UI window for is skipped, as that window would take the press.
    pub(crate) fn search(
        &self,
        scene: &mut impl PickScene,
        target: EntityId,
        bounds: Aabb,
        mut window_at: impl FnMut(CursorPosition) -> Option<String>,
    ) -> PressPointSearch {
        let mut search = PressPointSearch::default();
        for point in candidates(self.camera, self.size, self.pixel_offset, bounds) {
            let cursor = cursor(point);
            let window = window_at(cursor);
            let (lands_on, selects) = if window.is_some() {
                (None, false)
            } else {
                self.press(scene, cursor)
            };
            search.tried.push(PressCandidate {
                point,
                window,
                lands_on,
                selects,
            });
            if selects && lands_on == Some(target) {
                search.point = Some(point);
                break;
            }
        }
        search
    }
}

/// TST-042 (#83): the monsters as the world's own `target_nearest_enemy` sees them (INP-062): its candidates (alive,
/// known, selectable and hostile), its distance (3-D, from the player's position) and its order.
pub(crate) struct KeyTargets<'a> {
    pub entities: &'a WorldEntities,
    pub rules: Rules<'a>,
    pub position: Vec3,
}

impl KeyTargets<'_> {
    /// What `target_nearest_enemy` would select now among its candidates that `fights` accepts (given each one's
    /// distance), with its distance: the attack step's choice.
    pub(crate) fn nearest(&self, fights: impl Fn(&Entity, f32) -> bool) -> Option<(EntityId, f32)> {
        let distance = |entity: &Entity| entity.motion.displayed.position.distance(self.position);
        let store = &self.entities.store;
        nearest_key_target(
            NEAREST_ENEMY,
            &self.rules,
            store,
            &self.entities.targeting.party,
            self.position,
            |entity| fights(entity, distance(entity)),
        )
        .and_then(|id| store.get(id))
        .map(|entity| (entity.id, distance(entity)))
    }

    /// The monster the attack step fights in place of its `target` after `target_nearest_enemy` left `selected`:
    /// `selected`, with its distance, when it is another of the key's candidates that `fights` accepts, as the key
    /// chose it by its own rule on a newer frame (monsters move, arrive and die between the step's choice and the
    /// key press); None when the key selected the target, nothing, an object or an entity outside the criteria.
    pub(crate) fn adopt(
        &self,
        target: EntityId,
        selected: Option<Selection>,
        fights: impl Fn(&Entity, f32) -> bool,
    ) -> Option<(EntityId, f32)> {
        match selected {
            Some(Selection::Entity(id)) if id != target => {
                self.nearest(|entity, distance| entity.id == id && fights(entity, distance))
            }
            _ => None,
        }
    }
}

/// The world's rules as its input step builds them (`step_world_with_picks`).
fn world_rules<'a>(
    front: &'a FrontRuntime,
    entities: &'a WorldEntities,
    controls: &WorldControls,
) -> Rules<'a> {
    Rules {
        content: &front.content,
        zone: entities.zone(),
        nation: controls.body.nation,
        hide_other_characters: entities.hide_other_characters,
        hostility: entities.hostility(&front.content),
    }
}

impl FrontRuntime {
    /// A left press in the world as the world's input step builds it (`step_world_with_picks`), against `camera`,
    /// the displayed one, the window `size` and the profile's pixel-centre offset; None outside the world.
    pub(crate) fn world_press<'a>(&'a self, camera: &'a Camera, size: PixelSize) -> Option<WorldPress<'a>> {
        let entities = self.world_entities.as_ref()?;
        let controls = self.world_controls.as_ref()?;
        Some(WorldPress {
            entities,
            rules: world_rules(self, entities, controls),
            casting: controls.mover.locks.casting,
            camera,
            size,
            pixel_offset: cs_render::settings::pixel_center_offset(&self.content.profile),
        })
    }

    /// The monsters as `target_nearest_enemy` sees them now, from the player's position as the world's input step
    /// uses it (the mover's); None outside the world.
    pub(crate) fn world_key_targets(&self) -> Option<KeyTargets<'_>> {
        let entities = self.world_entities.as_ref()?;
        let controls = self.world_controls.as_ref()?;
        Some(KeyTargets {
            entities,
            rules: world_rules(self, entities, controls),
            position: controls.mover.position,
        })
    }
}

impl RenderedPicks<'_> {
    /// The world box around what [`PickScene::character`] tests a press against for `entity`, as last drawn: the
    /// drawn model's collision part in its displayed pose when it has one (the press's broad test, INP-051), else
    /// the model's bounds under its placement, or the placeholder's box; None when it has none of them.
    pub(in crate::front) fn drawn_bounds(&mut self, entity: &Entity) -> Option<Aabb> {
        self.entities
            .with_pick_geometry(entity, |geometry| {
                let collision = geometry.collision.and_then(|part| {
                    box_around(part_triangles(part, 0, geometry.palette, geometry.model).flatten())
                });
                collision.or_else(|| {
                    box_around(
                        corners(geometry.local_bounds).map(|corner| geometry.model.transform_point3(corner)),
                    )
                })
            })
            .flatten()
            .or_else(|| self.entities.unloaded_pick_bounds(entity))
    }
}

/// The smallest box around `points`; None without a finite point.
fn box_around(points: impl IntoIterator<Item = Vec3>) -> Option<Aabb> {
    points
        .into_iter()
        .filter(|point| point.is_finite())
        .fold(None, |bounds: Option<(Vec3, Vec3)>, point| {
            Some(bounds.map_or((point, point), |(low, high)| (low.min(point), high.max(point))))
        })
        .map(|(low, high)| Aabb::new(low, high))
}

fn corners(bounds: Aabb) -> [Vec3; 8] {
    let [low, high] = [bounds.min, bounds.max];
    [0, 1, 2, 3, 4, 5, 6, 7].map(|bits| {
        Vec3::new(
            if bits & 1 == 0 { low.x } else { high.x },
            if bits & 2 == 0 { low.y } else { high.y },
            if bits & 4 == 0 { low.z } else { high.z },
        )
    })
}

fn cursor([x, y]: [f32; 2]) -> CursorPosition {
    CursorPosition {
        x: f64::from(x),
        y: f64::from(y),
    }
}

/// Where `point` falls in the window as [`cursor_ray`] casts it (the inverse of its projection, shifted `pixel_offset`
/// pixels right and down as the view is drawn), in window pixels, inside the window or not; None at or behind the
/// near plane.
fn project(camera: &Camera, size: PixelSize, pixel_offset: f32, point: Vec3) -> Option<Vec2> {
    let window = Vec2::new(size.width as f32, size.height as f32);
    let along = point - camera.eye();
    let depth = along.dot(camera.forward());
    if size.is_empty() || depth.is_nan() || depth <= camera.near {
        return None;
    }
    let tangent = (camera.fov_y_deg.to_radians() * 0.5).tan();
    let ndc = Vec2::new(
        along.dot(camera.right()) / (depth * tangent * window.x / window.y),
        -along.dot(camera.up()) / (depth * tangent),
    );
    let pixel = (ndc + Vec2::ONE) * window * 0.5 + Vec2::splat(pixel_offset);
    pixel.is_finite().then_some(pixel)
}

/// The window pixel `pixel` falls in, whose cursor ray passes through it, or None outside the window.
fn pixel_in_window(size: PixelSize, pixel: Vec2) -> Option<[f32; 2]> {
    let pixel = pixel.floor();
    let inside =
        pixel.x >= 0.0 && pixel.y >= 0.0 && pixel.x < size.width as f32 && pixel.y < size.height as f32;
    inside.then_some(pixel.to_array())
}

/// The points a search tries over `bounds`, in order, each once and inside the window: the vertical line through
/// the box's centre at [`LINE`]'s heights, then a [`GRID`] by [`GRID`] grid over the window rectangle the box's
/// corners span, nearest its centre first.
pub(crate) fn candidates(camera: &Camera, size: PixelSize, pixel_offset: f32, bounds: Aabb) -> Vec<[f32; 2]> {
    let mut points: Vec<[f32; 2]> = Vec::new();
    let mut push = |pixel: Option<Vec2>| {
        if let Some(point) = pixel.and_then(|pixel| pixel_in_window(size, pixel))
            && !points.contains(&point)
        {
            points.push(point);
        }
    };
    let centre = bounds.center();
    for share in LINE {
        let height = bounds.min.y + (bounds.max.y - bounds.min.y) * share;
        push(project(
            camera,
            size,
            pixel_offset,
            Vec3::new(centre.x, height, centre.z),
        ));
    }
    let projected: Vec<_> = corners(bounds)
        .into_iter()
        .filter_map(|corner| project(camera, size, pixel_offset, corner))
        .collect();
    if let Some((low, high)) = projected
        .iter()
        .copied()
        .map(|pixel| (pixel, pixel))
        .reduce(|(low, high), (a, b)| (low.min(a), high.max(b)))
    {
        let window = Vec2::new(size.width as f32, size.height as f32);
        let (low, high) = (low.max(Vec2::ZERO), high.min(window));
        let middle = (low + high) * 0.5;
        let mut grid: Vec<Vec2> = (0..GRID)
            .flat_map(|row| (0..GRID).map(move |column| (row, column)))
            .map(|(row, column)| {
                let share = |index: u16| (f32::from(index) + 0.5) / f32::from(GRID);
                low + (high - low) * Vec2::new(share(column), share(row))
            })
            .collect();
        grid.sort_by(|a, b| a.distance_squared(middle).total_cmp(&b.distance_squared(middle)));
        for pixel in grid {
            push(Some(pixel));
        }
    }
    points
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{
        front::{
            pick::{EventObjectHit, Input, PickHits, Selection, ZoneRules, ray_box},
            roles::FrontContent,
        },
        input::routing::{MovementKeys, RoutedInput},
        session::messages::{CharState, EntityKind, ServerMessage},
        world::{
            controls::{Entry, WorldControls},
            hostility::Hostility,
        },
    };
    use cs_engine::{clock::FrameTime, scene::camera::CameraMode};
    use cs_formats::table::{NoResolver, RowInput, Table, TableBuilder};
    use cs_profile::{
        MANIFEST_ID, MemorySource, Profile,
        engine::{engine_tables, npcs::NPC_TEMPLATES, profile_schema},
    };
    use cs_world::{
        collision::{Hit, Ray},
        entities::{Kind, Life},
        movement::MovementWorld,
    };

    const TARGET: EntityId = 2;
    const NEARER: EntityId = 3;
    const SIZE: PixelSize = PixelSize {
        width: 1024,
        height: 768,
    };

    /// Each character is picked within its drawn box only, as a model's bounds are; the precise test hits there too.
    struct Boxes(Vec<(EntityId, Aabb)>);

    impl PickScene for Boxes {
        fn character(&mut self, entity: &Entity, ray: Ray, precise: bool) -> Option<PickHits> {
            let bounds = self.0.iter().find(|(id, _)| *id == entity.id)?.1;
            let point = ray_box(ray.origin, ray.direction, bounds).map(|t| ray.origin + ray.direction * t);
            Some(PickHits {
                bounds: point,
                detail: point.filter(|_| precise),
                ..PickHits::default()
            })
        }

        fn object(&self, _: Ray, _: Option<u32>, _: bool) -> Option<EventObjectHit> {
            None
        }
    }

    struct Flat;

    impl MovementWorld for Flat {
        fn inside(&self, _: Vec2) -> bool {
            true
        }

        fn terrain_height(&self, _: Vec2) -> Option<f32> {
            Some(0.0)
        }

        fn terrain_allows(&self, _: Vec2, _: Vec2) -> bool {
            true
        }

        fn surface(&self, _: Vec2, _: f32) -> Option<Hit> {
            None
        }

        fn probe(&self, _: Vec3, _: Vec3, _: f32, _: Option<f32>) -> Option<Hit> {
            None
        }
    }

    fn fixture() -> (FrontContent, WorldEntities) {
        let tables = engine_tables().unwrap();
        let source = MemorySource::new()
            .with(
                MANIFEST_ID,
                "name = 'press-point-test'\nversion = '1.0.0'\nprofile_api = '3.0'\n[parts]\nvalues = []",
            )
            .with_deferred_references();
        let profile = Profile::load(&source, &profile_schema().unwrap(), &tables).unwrap();
        let mut content = FrontContent::empty(profile).unwrap();
        let mut templates = TableBuilder::new(tables.get(NPC_TEMPLATES).unwrap());
        assert!(templates.push_row(RowInput::new(()).with("id", 1u32).with("body_radius", 0.5f32)));
        content.tables.insert(
            NPC_TEMPLATES.into(),
            Table::from_bytes(templates.finish(&NoResolver).unwrap().bytes()).unwrap(),
        );
        let mut world = WorldEntities::new(&content.profile, 1);
        assert!(world.observe(
            &ServerMessage::EnterWorld {
                zone: 1,
                position: [0.0; 3],
                heading: 0.0,
                character: Box::new(CharState {
                    id: 1,
                    name: "Tester".into(),
                    nation: 1,
                    race: 1,
                    class: 1,
                    level: 1,
                    zone: 1,
                    appearance: vec![],
                    equipment: vec![],
                    hp: 100,
                    hp_max: 100,
                    mp: 0,
                    mp_max: 0,
                    stats: vec![],
                    experience: 0,
                    experience_next: 0,
                    flags: 0,
                    social: None,
                }),
                tick: 0,
                tick_rate: 20,
                time_of_day: 12.0,
                entity: 1,
            },
            &content,
            0.0
        ));
        (content, world)
    }

    fn spawn(world: &mut WorldEntities, content: &FrontContent, id: EntityId, position: Vec3) {
        assert!(world.observe(
            &ServerMessage::EntitySpawn {
                id,
                kind: EntityKind::Monster,
                template: 1,
                name: String::new(),
                position: position.to_array(),
                heading: 0.0,
                nation: 2,
                level: 1,
                hp_pct: 100,
                state: 0,
                appearance: vec![],
                equipment: vec![],
                zone_object: None,
                form: None,
                player: None,
                wear: None,
                social: None,
                standing: None,
                companion: None,
                reach_radius: None,
                arrival: None,
                npc_type: None,
            },
            content,
            0.0
        ));
    }

    /// A camera behind and above the player at the origin, looking along +Z and slightly down.
    fn camera() -> Camera {
        Camera {
            mode: CameraMode::FreeFly,
            position: Vec3::new(0.0, 2.0, -3.0),
            yaw: 0.0,
            pitch: -0.12,
            ..Camera::default()
        }
    }

    fn rules(content: &FrontContent) -> Rules<'_> {
        Rules {
            content,
            zone: 1,
            nation: 1,
            hide_other_characters: false,
            hostility: Hostility::new(content, 1, ZoneRules::default(), &[]),
        }
    }

    fn press<'a>(content: &'a FrontContent, world: &'a WorldEntities, camera: &'a Camera) -> WorldPress<'a> {
        WorldPress {
            entities: world,
            rules: rules(content),
            casting: false,
            camera,
            size: SIZE,
            pixel_offset: 0.0,
        }
    }

    /// A drawn box `height` tall and 0.8 wide about `feet`.
    fn drawn(feet: Vec3, height: f32) -> Aabb {
        Aabb::new(
            feet - Vec3::new(0.4, 0.0, 0.4),
            feet + Vec3::new(0.4, height, 0.4),
        )
    }

    /// A routed left press at `point` through the world's own press handling (INP-050): the selection it leaves.
    fn left_press(
        content: &FrontContent,
        world: &mut WorldEntities,
        scene: &mut Boxes,
        camera: &Camera,
        point: [f32; 2],
    ) -> Option<Selection> {
        let mut routed = RoutedInput {
            world_handlers: true,
            movement: Some(MovementKeys {
                forward: false,
                back: false,
                auto_run: false,
                gated: false,
                left: false,
            }),
            ..RoutedInput::default()
        };
        routed.mouse.cursor = Some(cursor(point));
        routed.mouse.left.press = true;
        routed.mouse.left.held = true;
        let ray = cursor_ray(camera, cursor(point), SIZE, 0.0);
        let mut controls = WorldControls::new(
            &content.profile,
            Entry {
                zone: 1,
                position: [0.0; 3],
                heading: 0.0,
                tick: 0,
                tick_rate: 20,
                nation: 1,
            },
            0.0,
            Some("orbit"),
        );
        world.target_input(
            scene,
            &Flat,
            &rules(content),
            &mut controls,
            Input {
                routed: &routed,
                control: false,
                time: FrameTime {
                    number: 1,
                    now: 0.05,
                    dt: 0.05,
                    clamped: false,
                    fixed: true,
                },
                ray,
                ground_ray: ray,
            },
        );
        world.selected.map(Selection::Entity)
    }

    /// TST-042: a target whose drawn model is a quarter of its table height is missed at the projected mid-height
    /// the world text uses, and the search returns a point on the drawn model where the world's own left press
    /// selects it.
    #[test]
    fn tst_042_press_point_selects_a_model_shorter_than_its_table_height() {
        let (content, mut world) = fixture();
        let feet = Vec3::new(0.0, 0.0, 8.0);
        spawn(&mut world, &content, TARGET, feet);
        let height = world.store.get(TARGET).unwrap().traits.height;
        assert!(height > 0.5, "table height {height}");
        let model = drawn(feet, height * 0.25);
        let mut scene = Boxes(vec![(TARGET, model)]);
        let camera = camera();

        let press_at = press(&content, &world, &camera);
        let middle = project(&camera, SIZE, 0.0, feet + Vec3::Y * (height * 0.5))
            .and_then(|pixel| pixel_in_window(SIZE, pixel))
            .unwrap();
        assert_eq!(
            press_at.press(&mut scene, cursor(middle)),
            (None, false),
            "the table mid-height misses the drawn model"
        );
        let search = press_at.search(&mut scene, TARGET, model, |_| None);
        let point = search.point.unwrap();
        assert_eq!(search.tried.last().map(|tried| tried.point), Some(point));
        assert_eq!(
            search.tried.last().map(|tried| (tried.lands_on, tried.selects)),
            Some((Some(TARGET), true))
        );
        assert_eq!(
            left_press(&content, &mut world, &mut scene, &camera, point),
            Some(Selection::Entity(TARGET))
        );

        // Off the window, nothing is tried.
        let behind = drawn(Vec3::new(0.0, 0.0, -10.0), height);
        let search = press(&content, &world, &camera).search(&mut scene, TARGET, behind, |_| None);
        assert_eq!(search, PressPointSearch::default());
    }

    /// TST-042: a nearer character drawn over the target's centre takes those presses, as the world's pick orders
    /// characters by distance; the search records them and returns a point beside it, where the press selects the
    /// target.
    #[test]
    fn tst_042_press_point_skips_points_a_nearer_character_takes() {
        let (content, mut world) = fixture();
        let feet = Vec3::new(0.0, 0.0, 8.0);
        spawn(&mut world, &content, TARGET, feet);
        spawn(&mut world, &content, NEARER, Vec3::new(0.0, 0.0, 6.0));
        let model = Aabb::new(feet - Vec3::new(1.5, 0.0, 0.4), feet + Vec3::new(1.5, 1.0, 0.4));
        let blocker = drawn(Vec3::new(0.0, 0.0, 6.0), 1.6);
        let mut scene = Boxes(vec![(TARGET, model), (NEARER, blocker)]);
        let camera = camera();

        let search = press(&content, &world, &camera).search(&mut scene, TARGET, model, |_| None);
        let point = search.point.unwrap();
        assert!(
            search.tried.iter().any(|tried| tried.lands_on == Some(NEARER)),
            "{search:?}"
        );
        assert_eq!(
            left_press(&content, &mut world, &mut scene, &camera, point),
            Some(Selection::Entity(TARGET))
        );
    }

    /// TST-042: a point a UI window would take is recorded with the window and not pressed; the search goes on past
    /// it, and finds nothing when windows cover every point.
    #[test]
    fn tst_042_press_point_skips_points_under_a_window() {
        let (content, mut world) = fixture();
        let feet = Vec3::new(0.0, 0.0, 8.0);
        spawn(&mut world, &content, TARGET, feet);
        let model = drawn(feet, 1.6);
        let mut scene = Boxes(vec![(TARGET, model)]);
        let camera = camera();
        let press_at = press(&content, &world, &camera);
        let first = candidates(&camera, SIZE, 0.0, model)[0];

        // A chat-like window over the target's lower part, the first candidate included.
        let window = |cursor: CursorPosition| (cursor.y >= f64::from(first[1])).then(|| "chat".to_owned());
        let search = press_at.search(&mut scene, TARGET, model, window);
        let point = search.point.unwrap();
        assert!(point[1] < first[1], "{point:?} under the window");
        assert_eq!(
            search.tried[0],
            PressCandidate {
                point: first,
                window: Some("chat".into()),
                lands_on: None,
                selects: false,
            }
        );
        assert_eq!(
            left_press(&content, &mut world, &mut scene, &camera, point),
            Some(Selection::Entity(TARGET))
        );

        let search =
            press(&content, &world, &camera).search(&mut scene, TARGET, model, |_| Some("cover".into()));
        assert_eq!(search.point, None);
        assert!(!search.tried.is_empty());
        assert!(search.tried.iter().all(|tried| tried.window.is_some()));
    }

    /// The monsters as the key sees them from a player at the origin.
    fn key_targets<'a>(content: &'a FrontContent, world: &'a WorldEntities) -> KeyTargets<'a> {
        KeyTargets {
            entities: world,
            rules: rules(content),
            position: Vec3::ZERO,
        }
    }

    /// The world's own `target_nearest_enemy` press (INP-062) from a player at the origin: the selection it leaves.
    fn nearest_enemy_key(content: &FrontContent, world: &mut WorldEntities) -> Option<Selection> {
        let routed = RoutedInput {
            actions: vec![NEAREST_ENEMY.into()],
            world_handlers: true,
            ..RoutedInput::default()
        };
        let mut controls = WorldControls::new(
            &content.profile,
            Entry {
                zone: 1,
                position: [0.0; 3],
                heading: 0.0,
                tick: 0,
                tick_rate: 20,
                nation: 1,
            },
            0.0,
            Some("orbit"),
        );
        world.target_input(
            &mut Boxes(Vec::new()),
            &Flat,
            &rules(content),
            &mut controls,
            Input {
                routed: &routed,
                control: false,
                time: FrameTime {
                    number: 1,
                    now: 0.05,
                    dt: 0.05,
                    clamped: false,
                    fixed: true,
                },
                ray: None,
                ground_ray: None,
            },
        );
        world.selected.map(Selection::Entity)
    }

    /// TST-042 (#83): the attack step chose a monster behind the camera, where no click can select it; another of
    /// the same template arrives nearer before the key press, and the world's own key selects that one. The step's
    /// choice by the key's rule, made again, is the key's; the key's selection is adopted as the kill's target when
    /// it meets the step's criteria, and not otherwise.
    #[test]
    fn tst_042_attack_adopts_the_monster_the_target_key_selects() {
        let (content, mut world) = fixture();
        let fights = |entity: &Entity, distance: f32| {
            entity.kind == Kind::Monster
                && entity.life == Life::Alive
                && distance <= 40.0
                && entity.template == 1
        };
        let behind = Vec3::new(0.0, 0.0, -8.0);
        spawn(&mut world, &content, TARGET, behind);
        assert_eq!(key_targets(&content, &world).nearest(fights), Some((TARGET, 8.0)));
        let camera = camera();
        assert!(
            project(&camera, SIZE, 0.0, behind + Vec3::Y)
                .is_none_or(|pixel| pixel_in_window(SIZE, pixel).is_none()),
            "the step's choice is out of view"
        );

        spawn(&mut world, &content, NEARER, Vec3::new(0.0, 0.0, 6.0));
        assert_eq!(
            nearest_enemy_key(&content, &mut world),
            Some(Selection::Entity(NEARER))
        );
        let selected = world.selected.map(Selection::Entity);
        let keys = key_targets(&content, &world);
        assert_eq!(
            keys.nearest(fights),
            Some((NEARER, 6.0)),
            "the step's choice is the key's"
        );
        assert_eq!(keys.adopt(TARGET, selected, fights), Some((NEARER, 6.0)));

        // The step's own target, nothing, an object or a monster outside the step's criteria is not adopted.
        assert_eq!(keys.adopt(NEARER, selected, fights), None);
        assert_eq!(keys.adopt(TARGET, None, fights), None);
        assert_eq!(keys.adopt(TARGET, Some(Selection::Object(7)), fights), None);
        assert_eq!(keys.adopt(TARGET, selected, |_, distance| distance <= 5.0), None);
        assert_eq!(
            keys.adopt(TARGET, selected, |entity, _| entity.template != 1),
            None
        );
        assert_eq!(keys.nearest(|entity, _| entity.id != NEARER), Some((TARGET, 8.0)));
    }

    /// REN-028, INP-050 (Q-2034): a point the drawn view, shifted half a pixel right and down, shows at a pixel's
    /// centre is found at that centre, and a press there lands on a character drawn over a sliver around it only.
    #[test]
    fn ren_028_press_point_projects_as_drawn() {
        let (content, mut world) = fixture();
        let camera = camera();
        let pixel = Vec2::new(512.0, 300.0);
        // The unshifted lens's point the drawn pixel centre shows: half a pixel up and left of it.
        let offset = 0.5;
        let lens = pixel + Vec2::splat(0.5 - offset);
        let ndc = lens * 2.0 / Vec2::new(SIZE.width as f32, SIZE.height as f32) - Vec2::ONE;
        let tangent = (camera.fov_y_deg.to_radians() * 0.5).tan();
        let depth = 8.0;
        let point = camera.eye()
            + (camera.forward() + camera.right() * ndc.x * tangent * SIZE.width as f32 / SIZE.height as f32
                - camera.up() * ndc.y * tangent)
                * depth;
        let projected = project(&camera, SIZE, offset, point).unwrap();
        assert!(
            projected.abs_diff_eq(pixel + Vec2::splat(0.5), 1e-3),
            "{projected} is not the centre of {pixel}"
        );

        // A box a few millimetres across around the point: only the ray through the drawn pixel centre hits it.
        spawn(&mut world, &content, TARGET, point - Vec3::Y);
        let mut scene = Boxes(vec![(TARGET, Aabb::new(point - 0.002, point + 0.002))]);
        let press_at = WorldPress {
            pixel_offset: offset,
            ..press(&content, &world, &camera)
        };
        assert_eq!(
            press_at.press(&mut scene, cursor(pixel.to_array())),
            (Some(TARGET), true)
        );
    }
}
