//! ENG-165 and T-ENG-18's viewport half on a synthetic package: a dressed character, its dressing result and its clip
//! controls, drawn on the shared headless device.

use std::collections::BTreeMap;

use cs_engine::assets::{ReleaseProfile, read_kind};
use cs_engine::scene::character::PoseRequest;
use cs_formats::character::descriptor;
use cs_formats::character::{ClipTable, Skeleton, Timeline, clips};
use cs_world::animation::{
    Animation, CharacterKind, Controller, Playback, SpeedLimits, StartOptions, layers_from_profile,
};
use cs_world::items::outfit::Outfit;
use cs_world::items::{ItemAudience, ItemCatalog};
use cs_world::looks::{Appearance, LookSource, LooksTable};
use glam::Mat4;

use super::*;
use crate::dressing::{EmptyReason, EmptySlot, Hand, Origin, SlotName};
use crate::fixtures::{
    CHARACTER, COAT, GLAIVE, GLOWING_GLAIVE, HELM, HELM_PART, PLAYER, SIMPLE_CLOAK, VARIANT_TRAIL, WHOLE,
    dressed, dressing, equipment,
};

/// What `cs-client` dresses for `dressing`: cs-world's dresser for a player, called as the client's entity loader
/// calls it, with the package's own tables.
fn client_outfit(viewport: &Viewport, dressing: &Dressing) -> Outfit {
    let assets = viewport.assets().unwrap();
    let resolver = &assets.resolver;
    let source = ReleaseProfile(resolver);
    let looks = LooksTable::open_from(assets.profile.profile.tables(), &source).unwrap();
    let items = ItemCatalog::open((*assets.profile.items).clone(), &source, ItemAudience::Client).unwrap();
    let id: AssetId = CHARACTER.parse().unwrap();
    let descriptor = descriptor::parse(&read_kind(resolver, &id, AssetKind::Character).unwrap()).unwrap();
    let skeleton_id: AssetId = descriptor.skeleton.parse().unwrap();
    let skeleton =
        Skeleton::from_slice(&read_kind(resolver, &skeleton_id, AssetKind::Skeleton).unwrap()).unwrap();
    looks
        .dress_with_social(
            &items,
            LookSource::Player {
                race_class_look: Some(dressing.looks),
                appearance: Appearance {
                    face: dressing.face,
                    hair: dressing.hair,
                },
                form: None,
            },
            &dressing.equipment,
            &descriptor,
            &skeleton,
            None,
            None,
        )
        .unwrap()
}

fn shown_character(viewport: &mut Viewport) -> &mut cs_engine::scene::character::Character {
    let Some(Preview::Character(character)) =
        viewport.parts().unwrap().object.map(|object| &mut object.preview)
    else {
        panic!("the dressed subject is not a character");
    };
    character
}

// ENG-165, T-ENG-18: a dressed character reaches Ready and draws, wearing what `cs-client` dresses for the same looks
// row, appearance and equipment (ITM-070 to ITM-077, the variant's visuals by ITM-020): its dressing result names
// those parts, plugs, effect plugs and hand visuals, each with the item it came from, and each slot left empty with
// why; the unknown item number and the slot the package lacks are skipped and listed. Its cloaks simulate (CHR-040).
#[test]
fn eng_165_a_dressed_character_wears_what_the_client_dresses() {
    let folder = folder(dressed);
    let mut viewport = viewport(folder.path());
    let dressing = dressing(None);
    let pixels = show(&mut viewport, Subject::Dressed(dressing.clone()));
    assert_drawn(&pixels, "a dressed character");
    let outfit = client_outfit(&viewport, &dressing);
    let result = viewport
        .dressing()
        .expect("a dressed subject has a dressing result")
        .clone();

    // The result is the client's outfit, explained.
    let parts: BTreeMap<String, String> = result
        .parts
        .iter()
        .map(|part| (part.slot.clone(), part.asset.to_string()))
        .collect();
    assert_eq!(parts, outfit.parts, "the parts are not the client's");
    let plugs: BTreeMap<String, String> = result
        .plugs
        .iter()
        .map(|plug| (plug.slot.clone(), plug.asset.to_string()))
        .collect();
    let client_plugs: BTreeMap<String, String> = outfit
        .plugs
        .iter()
        .map(|(slot, plug)| (slot.clone(), plug.asset.clone()))
        .collect();
    assert_eq!(plugs, client_plugs, "the plugs are not the client's");
    let effects: Vec<(String, bool)> = result
        .effects
        .iter()
        .map(|effect| (effect.asset.to_string(), effect.gated))
        .collect();
    let client_effects: Vec<(String, bool)> = outfit
        .effect_plugs
        .iter()
        .map(|effect| (effect.asset.clone(), effect.gated))
        .collect();
    assert_eq!(effects, client_effects, "the effect plugs are not the client's");

    // Each piece with where it came from.
    let item = |slot, item| Origin::Item { slot, item };
    let part = |slot: &str| {
        result
            .part(slot)
            .unwrap_or_else(|| panic!("no {slot} part: {result:#?}"))
    };
    assert_eq!(
        (part("upper").asset.as_str(), part("upper").origin),
        (WHOLE, item(3, COAT))
    );
    assert_eq!(
        (part("hair").asset.as_str(), part("hair").origin),
        (HELM_PART, item(4, HELM)),
        "the helm does not replace the hair"
    );
    assert_eq!(
        (part("face").asset.as_str(), part("face").origin),
        ("looks/parts/face07.part.glb", Origin::Face(7))
    );
    assert!(result.parts.iter().all(|part| part.in_package), "{result:#?}");
    let right = result.plug("right").expect("the glaive has no plug");
    assert_eq!(
        (right.asset.as_str(), right.origin),
        ("characters/hero/sword.csplug", item(0, GLOWING_GLAIVE))
    );
    let back = result.plug("back").expect("the cloak has no plug");
    assert_eq!(
        (back.asset.as_str(), back.origin),
        ("characters/hero/cloak_simple.csplug", item(1, SIMPLE_CLOAK))
    );
    assert_eq!(
        result.plug("mantle").map(|plug| plug.origin),
        Some(Origin::Character)
    );
    let [visual] = result.visuals.as_slice() else {
        panic!("one hand holds an item: {:#?}", result.visuals);
    };
    assert_eq!(visual.hand, Hand::Right);
    assert_eq!(visual.origin, item(0, GLOWING_GLAIVE));
    assert_eq!(
        visual.plug.as_ref().map(AssetId::as_str),
        Some("characters/hero/sword.csplug")
    );
    assert_eq!(
        (visual.glow_effect, visual.trail_colour),
        (Some(2), Some(VARIANT_TRAIL)),
        "the variant's glow and trail colour do not apply"
    );
    assert_eq!(
        visual.glow_effect,
        outfit.right.visuals.glow_effect.map(u32::from)
    );
    assert_eq!(visual.trail_colour, outfit.right.visuals.trail_colour);
    let [effect] = result.effects.as_slice() else {
        panic!("one effect plug: {:#?}", result.effects);
    };
    assert_eq!(
        (effect.asset.as_str(), effect.origin),
        ("fx/socket.csfxplug", item(0, GLOWING_GLAIVE))
    );

    // The empty slots, and the items skipped, with why.
    let empty = |slot| {
        result
            .empty
            .iter()
            .filter(|empty| empty.slot == slot)
            .map(|empty| empty.reason.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        empty(SlotName::Part("lower".to_owned())),
        [EmptyReason::Hidden {
            item: None,
            by: item(3, COAT)
        }]
    );
    assert_eq!(
        empty(SlotName::Equipment(2)),
        [EmptyReason::UnknownItem { item: 9999 }],
        "the unknown item number is not listed"
    );
    assert_eq!(
        empty(SlotName::Equipment(77)),
        [EmptyReason::UnknownSlot { item: GLAIVE }]
    );
    assert!(
        !result
            .empty
            .iter()
            .any(|EmptySlot { slot, .. }| matches!(slot, SlotName::Equipment(0 | 1 | 3 | 4))),
        "a worn item that shows is listed empty: {:#?}",
        result.empty
    );

    // The character drawn wears the listed parts and plugs.
    let character = shown_character(&mut viewport);
    let worn: BTreeMap<String, String> = character
        .part_slots()
        .filter_map(|(slot, id)| Some((slot.to_owned(), id?.to_string())))
        .collect();
    assert_eq!(
        worn, parts,
        "the character drawn does not wear the result's parts"
    );
    let attached: BTreeMap<String, String> = character
        .plug_slots()
        .filter_map(|(slot, plug)| Some((slot.to_owned(), plug?.0.to_owned())))
        .collect();
    assert_eq!(
        attached, plugs,
        "the character drawn does not carry the result's plugs"
    );

    // CHR-040: the cloaks it wears simulate as the subject updates.
    let cloaks = character.cloak_positions();
    assert!(!cloaks.is_empty(), "the dressed character has no cloak");
    viewport.update(STEP).unwrap();
    assert_ne!(
        shown_character(&mut viewport).cloak_positions(),
        cloaks,
        "the cloaks did not move in update"
    );
}

/// The skinning matrices of the character shown, as its last draw posed it.
fn drawn_pose(viewport: &mut Viewport) -> Vec<Mat4> {
    viewport.prepare_frame().unwrap();
    shown_character(viewport)
        .with_pick_geometry(cs_engine::scene::Placement::default(), |geometry| {
            geometry.palette.to_vec()
        })
        .expect("the character was not drawn")
}

/// `cs-client`'s animation (cs-world's) of the synthetic player, over `clips` or its own clip table, handed to `pose`
/// with the player's own clip table.
fn client_animation<R>(
    viewport: &Viewport,
    clips: Option<&ClipTable>,
    pose: impl FnOnce(&mut Animation<'_>, &ClipTable) -> R,
) -> R {
    let assets = viewport.assets().unwrap();
    let resolver = &assets.resolver;
    let read = |id: &str, kind| read_kind(resolver, &id.parse().unwrap(), kind).unwrap();
    let descriptor = descriptor::parse(&read(CHARACTER, AssetKind::Character)).unwrap();
    let skeleton = Skeleton::from_slice(&read(&descriptor.skeleton, AssetKind::Skeleton)).unwrap();
    let timeline = Timeline::from_slice(&read(&descriptor.timeline, AssetKind::Animation)).unwrap();
    let table = clips::parse(&read(&descriptor.clips, AssetKind::Animation)).unwrap();
    let profile = &assets.profile.profile;
    let layers = layers_from_profile(profile, CharacterKind::Player, &descriptor.layers).unwrap();
    let mut animation = Animation::new(
        &skeleton,
        &timeline,
        clips.unwrap_or(&table),
        0,
        &layers,
        SpeedLimits::from_profile(profile).unwrap(),
    )
    .unwrap();
    pose(&mut animation, &table)
}

/// The skinning matrices `cs-client`'s animation gives the synthetic player `seconds` after it started the clip
/// `name` at speed 1.
fn client_pose(viewport: &Viewport, name: &str, seconds: f32) -> Vec<Mat4> {
    client_animation(viewport, None, |animation, table| {
        animation
            .start_main(
                table.index_of(name).unwrap(),
                StartOptions {
                    blend_time: Some(0.0),
                    force: true,
                    ..StartOptions::default()
                },
            )
            .unwrap();
        animation.advance(Playback::Step { seconds, speed: 1.0 }).unwrap();
        animation.pose().skin_matrices().to_vec()
    })
}

/// The skinning matrices `cs-client`'s animation gives the synthetic player with no clip (ENT-056's rest pose): an
/// empty clip table leaves its main controller at `Controller::NO_CLIP`.
fn client_rest_pose(viewport: &Viewport) -> Vec<Mat4> {
    let empty = clips::parse(b"clip = []\n").unwrap();
    client_animation(viewport, Some(&empty), |animation, _| {
        assert_eq!(animation.main().clip, Controller::NO_CLIP);
        animation
            .advance(Playback::Step {
                seconds: 0.5,
                speed: 1.0,
            })
            .unwrap();
        animation.pose().skin_matrices().to_vec()
    })
}

fn assert_same_pose(drawn: &[Mat4], client: &[Mat4], what: &str) {
    assert_eq!(drawn.len(), client.len(), "{what}");
    for (joint, (drawn, client)) in drawn.iter().zip(client).enumerate() {
        assert!(
            drawn.abs_diff_eq(*client, 1e-4),
            "{what}: joint {joint} is posed {drawn:?}, the client poses it {client:?}"
        );
    }
}

// ENG-165, T-ENG-18: seeking a clip to a time poses the skeleton at once (the next draw, with no update between) as
// `cs-client`'s animation poses it that long after it started the clip, whether the clip is paused or playing; a
// paused clip stays there across updates.
#[test]
fn eng_165_seeking_a_clip_poses_as_the_client_does_at_that_time() {
    let folder = folder(dressed);
    let mut viewport = viewport(folder.path());
    show(&mut viewport, Subject::Dressed(dressing(Some("walk"))));

    viewport.set_playing(false).unwrap();
    viewport.seek(0.37).unwrap();
    let paused = client_pose(&viewport, "walk", 0.37);
    assert_same_pose(&drawn_pose(&mut viewport), &paused, "a paused seek");
    for _ in 0..3 {
        viewport.update(STEP).unwrap();
    }
    assert_same_pose(&drawn_pose(&mut viewport), &paused, "a paused clip after updates");

    viewport.set_playing(true).unwrap();
    viewport.seek(0.81).unwrap();
    let client = client_pose(&viewport, "walk", 0.81);
    assert_same_pose(&drawn_pose(&mut viewport), &client, "a playing seek");
    assert!(viewport.clip_status().unwrap().playing, "a seek stopped the clip");
}

fn time(viewport: &Viewport) -> f32 {
    viewport.clip_status().unwrap().time.expect("no clip is shown")
}

fn assert_time(viewport: &Viewport, expected: f32, what: &str) {
    let time = time(viewport);
    assert!(
        (time - expected).abs() < 1e-3,
        "{what}: the clip is at {time} s, not {expected} s"
    );
}

// ENG-165: the host selects a clip by its slot and reads its length and time; a paused clip does not advance in
// `update`, the speed scales its time (and is clamped to 0.1 to 4), a clip that does not loop stops at its end and one
// that does wraps, and with no clip (cleared, or none in the dressing) the character holds its rest pose while a
// clip's pose moves.
#[test]
fn eng_165_the_host_plays_pauses_speeds_loops_and_clears_a_clip() {
    let folder = folder(dressed);
    let mut viewport = viewport(folder.path());
    let mut plain = Dressing::new(PLAYER);
    plain.clip = Some("walk".to_owned());
    show(&mut viewport, Subject::Dressed(plain));
    assert!(
        viewport.clip_slots().iter().any(|slot| slot.name == "attack"),
        "{:?}",
        viewport.clip_slots()
    );
    let status = viewport.clip_status().unwrap();
    assert_eq!(status.slot.as_deref(), Some("walk"));
    assert_eq!(
        status.length,
        Some(1.0),
        "the walk clip is 30 frames at 30 per second"
    );
    assert!(
        status.playing && status.looping && status.speed == 1.0,
        "{status:?}"
    );

    viewport.seek(0.25).unwrap();
    viewport.set_playing(false).unwrap();
    for _ in 0..3 {
        viewport.update(STEP).unwrap();
    }
    assert_time(&viewport, 0.25, "a paused clip");

    viewport.set_playing(true).unwrap();
    assert_eq!(viewport.set_speed(2.0).unwrap(), 2.0);
    viewport.update(Duration::from_millis(100)).unwrap();
    assert_time(&viewport, 0.45, "a clip at speed 2");
    assert_eq!(
        viewport.set_speed(10.0).unwrap(),
        4.0,
        "the speed is not clamped to 4"
    );
    assert_eq!(
        viewport.set_speed(0.0).unwrap(),
        0.1,
        "the speed is not clamped to 0.1"
    );
    assert!(viewport.set_speed(f32::NAN).is_err());
    assert_eq!(viewport.clip_status().unwrap().speed, 0.1);
    viewport.set_speed(1.0).unwrap();

    viewport.set_looping(false).unwrap();
    viewport.seek(0.9).unwrap();
    viewport.update(Duration::from_millis(300)).unwrap();
    assert_time(&viewport, 1.0, "a clip played once past its end");
    viewport.update(Duration::from_millis(300)).unwrap();
    assert_time(&viewport, 1.0, "a clip played once after its end");
    assert!(!viewport.clip_status().unwrap().looping);

    viewport.set_looping(true).unwrap();
    viewport.seek(0.9).unwrap();
    viewport.update(Duration::from_millis(300)).unwrap();
    assert_time(&viewport, 0.2, "a looping clip past its end");

    assert!(matches!(
        viewport.select_clip(Some("no such slot")),
        Err(ViewportError::Missing(_))
    ));

    // The rest pose holds while a clip's pose moves (the cloaks, which move on their own, are off).
    shown_character(&mut viewport).cloaks = false;
    let moving = draw(&mut viewport);
    viewport.update(Duration::from_millis(200)).unwrap();
    assert_ne!(draw(&mut viewport), moving, "the walk clip did not move");
    viewport.select_clip(None).unwrap();
    let status = viewport.clip_status().unwrap();
    assert_eq!((status.slot, status.length, status.time), (None, None, None));
    assert!(
        viewport.seek(0.5).is_err(),
        "the rest pose has no clip to seek in"
    );
    assert!(matches!(viewport.object().unwrap().pose, Some(PoseRequest::Rest)));
    let rest = draw(&mut viewport);
    viewport.update(Duration::from_millis(200)).unwrap();
    assert_eq!(draw(&mut viewport), rest, "the rest pose moved");
    viewport.select_clip(Some("walk")).unwrap();
    assert_ne!(
        draw(&mut viewport),
        rest,
        "a clip selected after the rest pose did not show"
    );
    assert_eq!(viewport.clip_status().unwrap().slot.as_deref(), Some("walk"));

    // A dressing without a clip loads in the rest pose.
    show(&mut viewport, Subject::Dressed(Dressing::new(PLAYER)));
    assert!(matches!(viewport.object().unwrap().pose, Some(PoseRequest::Rest)));
    assert_eq!(viewport.clip_status().unwrap().slot, None);
    shown_character(&mut viewport).cloaks = false;
    let loaded = draw(&mut viewport);
    viewport.update(Duration::from_millis(200)).unwrap();
    assert_eq!(draw(&mut viewport), loaded, "a dressing without a clip moved");

    // A subject that is not a character has no clip controls.
    let mesh = first_of(&viewport, AssetKind::Mesh, "meshes/");
    show(&mut viewport, Subject::Model(mesh));
    assert!(viewport.clip_status().is_none() && viewport.clip_slots().is_empty());
    assert!(matches!(
        viewport.set_playing(true),
        Err(ViewportError::Unsupported(_))
    ));
}

// ENG-165, ENG-160: a dressed character loads on the loader thread; held there it waits on the character its looks
// row names, then on each part and plug it wears, and it ends Ready and drawn. A looks row the package lacks fails
// as a value.
#[test]
fn eng_165_a_dressed_load_reports_its_character_then_its_pieces() {
    let folder = folder(dressed);
    let package = open_folder(folder.path(), Limits::default()).unwrap();
    let gpu = GpuDevice::headless().unwrap();
    let (prepare_gate, prepare_hook) = super::PrepareGate::new();
    let (steps, step_hook) = super::StepGate::new();
    let mut viewport = Viewport::with_hooks(&gpu, config_for(package), prepare_hook, step_hook).unwrap();
    prepare_gate.started();
    prepare_gate.release();
    while viewport.is_preparing() {
        if steps.next(Duration::from_millis(20)).is_some() {
            steps.release();
        }
        let _ = viewport.update(STEP);
    }
    let character: AssetId = CHARACTER.parse().unwrap();
    let gate = super::Gate::on(&mut viewport);
    viewport.set_subject(Subject::Dressed(dressing(None)));
    viewport.update(STEP).unwrap();
    let mut seen = Vec::new();
    let mut held = false;
    let deadline = std::time::Instant::now() + WAIT;
    while viewport.state() != &ViewportState::Ready {
        if let Ok((subject, _)) = gate.started.try_recv() {
            assert!(matches!(subject, Subject::Dressed(_)));
            assert_eq!(
                viewport.waiting_on(),
                Some(LoadStep::Subject {
                    asset: character.clone()
                }),
                "a dressed load held before it ran did not report its character"
            );
            held = true;
            gate.release();
        } else if let Some(step) = steps.next(Duration::from_millis(20)) {
            assert_eq!(viewport.waiting_on().as_ref(), Some(&step));
            seen.push(step);
            steps.release();
        } else {
            assert!(
                std::time::Instant::now() < deadline,
                "the load never ended: {:?}",
                viewport.state()
            );
            let _ = viewport.update(STEP);
        }
    }
    steps.disarm();
    viewport.set_load_hook(None);
    assert!(held, "the dressed load was never held");
    let at = |asset: &str| {
        seen.iter()
            .position(|step| matches!(step, LoadStep::Subject { asset: id } if id.as_str() == asset))
            .unwrap_or_else(|| panic!("{asset} was never reported: {seen:?}"))
    };
    let first = at(CHARACTER);
    for piece in [
        WHOLE,
        HELM_PART,
        "characters/hero/sword.csplug",
        "characters/hero/cloak_simple.csplug",
    ] {
        assert!(first < at(piece), "{piece} came before the character: {seen:?}");
    }
    viewport.update(STEP).unwrap();
    assert_drawn(
        &draw(&mut viewport),
        "a dressed character loaded in the background",
    );

    let mut missing = Dressing::new(99);
    missing.equipment = equipment();
    viewport.set_subject(Subject::Dressed(missing));
    assert!(matches!(load(&mut viewport), Err(ViewportError::Missing(_))));
}

/// The dressing with only `item` in the right hand, in the rest pose.
fn holding(item: u32) -> Dressing {
    let mut dressing = Dressing::new(PLAYER);
    dressing.equipment = vec![(0, item)];
    dressing
}

// ENG-165 (FXR-080, FXR-085): a dressed character's effect plug and its variant's weapon glow are attached as
// `cs-client` attaches them, advance in `update` and draw: the glowing variant runs more effect instances than the
// plain item, which runs its effect plug, and the glow changes the picture.
#[test]
fn eng_165_a_dressed_character_runs_and_draws_its_glow_and_effect_plug() {
    let folder = folder(dressed);
    let mut viewport = viewport(folder.path());
    let plain = show(&mut viewport, Subject::Dressed(holding(GLAIVE)));
    let character = shown_character(&mut viewport);
    let plain_instances = character.live_effect_instances();
    assert!(plain_instances > 0, "the item's effect plug does not run");
    let clocks = character.effect_plug_clocks();
    assert!(!clocks.is_empty(), "the item's effect plug is not attached");
    viewport.update(STEP).unwrap();
    let later = shown_character(&mut viewport).effect_plug_clocks();
    assert!(
        later.iter().zip(&clocks).all(|(later, before)| later > before),
        "the effect plug did not advance in update: {clocks:?} then {later:?}"
    );

    let glowing = show(&mut viewport, Subject::Dressed(holding(GLOWING_GLAIVE)));
    assert_drawn(&glowing, "a character holding a glowing item");
    let instances = shown_character(&mut viewport).live_effect_instances();
    assert!(
        instances > plain_instances,
        "the variant's glow does not run: {instances} instances, {plain_instances} without it"
    );
    assert_ne!(glowing, plain, "the glow is not drawn");
}

// ENG-165, CHR-035: a dressed character whose left-hand item's look is a skeletal plug reaches Ready and draws it: the
// dressing result names the plug as skeletal, with its character and clip map (the other plugs are not); the shown
// character carries the plug character, its parts only, on its own clock, which runs in `update` from clip 0 looped
// and follows the clip map when the host picks the attack; and drawing it changes the picture.
#[test]
fn eng_165_a_dressed_character_draws_and_lists_its_skeletal_plug() {
    use cs_engine::scene::character::CharacterAction;

    use crate::dressing::SkeletalPlug;
    use crate::fixtures::{
        BOW, BOW_CHARACTER, BOW_ITEM, LEFT_HAND, bow_clip_map, equipment_with_bow, skeletal,
    };

    let folder = folder(skeletal);
    let mut viewport = viewport(folder.path());
    let mut dressing = dressing(None);
    dressing.equipment = equipment_with_bow();
    let pixels = show(&mut viewport, Subject::Dressed(dressing));
    assert_drawn(&pixels, "a character holding a skeletal plug");
    let result = viewport
        .dressing()
        .expect("a dressed subject has a dressing result")
        .clone();
    let left = result.plug("left").expect("the bow has no plug");
    assert_eq!(
        (left.asset.as_str(), left.origin, left.in_package),
        (
            BOW,
            Origin::Item {
                slot: LEFT_HAND,
                item: BOW_ITEM
            },
            true
        )
    );
    assert_eq!(
        left.skeletal,
        Some(SkeletalPlug {
            character: BOW_CHARACTER.parse().unwrap(),
            clip_map: bow_clip_map(),
        })
    );
    assert!(
        result
            .plugs
            .iter()
            .filter(|plug| plug.slot != "left")
            .all(|plug| plug.skeletal.is_none()),
        "{result:#?}"
    );

    // The plug character, its parts only, on its own clock: two updates of clip 0 looped.
    let carried = shown_character(&mut viewport).skeletal_plugs();
    assert_eq!(carried.len(), 1, "{carried:?}");
    let bow = &carried[0];
    assert_eq!(
        (bow.slot.as_str(), bow.character.as_str()),
        ("left", BOW_CHARACTER)
    );
    let parts: Vec<&str> = bow.parts.iter().map(AssetId::as_str).collect();
    assert_eq!(
        parts,
        [
            "characters/hero/head.part.glb",
            "characters/hero/lower.part.glb",
            "characters/hero/upper.part.glb"
        ]
    );
    assert_eq!((bow.clip, bow.once), (0, false));
    assert!(
        (bow.frame - 2.0 * STEP.as_secs_f32() * 30.0).abs() < 1e-3,
        "{bow:?}"
    );
    viewport.select_clip(Some("attack")).unwrap();
    viewport.update(STEP).unwrap();
    let bow = shown_character(&mut viewport).skeletal_plugs().remove(0);
    assert_eq!(
        (bow.clip, bow.once),
        (2, true),
        "the attack maps to the plug's attack, once"
    );

    // Drawing it changes the picture.
    let with_bow = draw(&mut viewport);
    let parts = viewport.parts().unwrap();
    let Some(Preview::Character(character)) = parts.object.map(|object| &mut object.preview) else {
        panic!("the dressed subject is not a character");
    };
    character
        .apply(
            parts.assets,
            CharacterAction::Plug {
                slot: "left".into(),
                enabled: false,
            },
        )
        .unwrap();
    assert_ne!(draw(&mut viewport), with_bow, "the skeletal plug is not drawn");
}

/// The dressed test package with the synthetic player's clip table emptied: a rigid character (ENT-056).
fn rigid_dressed(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    let player = descriptor::parse(&std::fs::read(path.join(CHARACTER))?)?;
    std::fs::write(path.join(&player.clips), "clip = []\n")?;
    Ok(())
}

// ENG-165, ENT-056: with no clip (none in the dressing, or the clip cleared) a dressed character shows the rest pose
// a character with an empty clip table draws (ENG-160), whose joints are those `cs-client`'s animation gives with no
// clip (`Controller::NO_CLIP`); the synthetic skeleton's bind scale (CHR-002) makes the bind pose differ from it.
#[test]
fn eng_165_no_clip_poses_the_rest_pose_of_a_character_without_clips() {
    // The rigid package's character has no clip: it draws its animation's pose, which is cs-world's NO_CLIP pose
    // joint by joint, and the rest pose request draws the same picture.
    let rigid_folder = folder(rigid_dressed);
    let mut rigid = viewport(rigid_folder.path());
    show(&mut rigid, Subject::Dressed(Dressing::new(PLAYER)));
    assert!(shown_character(&mut rigid).clips().clips().is_empty());
    shown_character(&mut rigid).cloaks = false;
    let requested = draw(&mut rigid);
    let Scene::Object(scene) = &mut rigid.scene else {
        panic!("the rigid character is not shown");
    };
    scene.object.pose = None;
    let rest = draw(&mut rigid);
    assert_same_pose(
        &drawn_pose(&mut rigid),
        &client_rest_pose(&rigid),
        "a character with an empty clip table",
    );
    assert_eq!(
        requested, rest,
        "the rest pose request is not the empty clip table's pose"
    );
    let Scene::Object(scene) = &mut rigid.scene else {
        panic!("the rigid character is not shown");
    };
    scene.object.pose = Some(PoseRequest::Bind);
    assert_ne!(draw(&mut rigid), rest, "the fixture's bind pose is its rest pose");

    // Its attached effects follow the rest pose as they follow the empty clip table's pose.
    show(&mut rigid, Subject::Dressed(holding(GLAIVE)));
    rigid.update(STEP).unwrap();
    let plug_at_rest = shown_character(&mut rigid).effect_plug_positions();
    assert!(!plug_at_rest.is_empty(), "the effect plug is not attached");
    let Scene::Object(scene) = &mut rigid.scene else {
        panic!("the rigid character is not shown");
    };
    scene.object.pose = None;
    rigid.update(STEP).unwrap();
    assert_eq!(
        shown_character(&mut rigid).effect_plug_positions(),
        plug_at_rest,
        "the effect plug does not follow the rest pose"
    );

    // A character with clips shows the same pose with none selected, and after one is cleared.
    let dressed_folder = folder(dressed);
    let mut shown = viewport(dressed_folder.path());
    show(&mut shown, Subject::Dressed(Dressing::new(PLAYER)));
    shown_character(&mut shown).cloaks = false;
    assert_eq!(draw(&mut shown), rest, "a dressing without a clip");
    shown.update(Duration::from_millis(200)).unwrap();
    assert_eq!(
        draw(&mut shown),
        rest,
        "a dressing without a clip after an update"
    );
    shown.select_clip(Some("walk")).unwrap();
    shown.update(Duration::from_millis(200)).unwrap();
    assert_ne!(draw(&mut shown), rest, "the walk clip shows the rest pose");
    shown.select_clip(None).unwrap();
    assert_eq!(draw(&mut shown), rest, "a cleared clip");

    // Its attached effects hold the rest pose too, not the pose of the clip it would play.
    show(&mut shown, Subject::Dressed(holding(GLAIVE)));
    shown.update(Duration::from_millis(200)).unwrap();
    assert_eq!(
        shown_character(&mut shown).effect_plug_positions(),
        plug_at_rest,
        "the effect plug does not hold the rest pose"
    );
}

// ENG-166: a viewport exports a dressed character from the package it shows, on a job off its frame thread, the same
// file the library's export of that package writes.
#[test]
fn eng_166_a_viewport_exports_the_package_it_shows() {
    let folder = folder(dressed);
    let mut viewport = viewport(folder.path());
    show(&mut viewport, Subject::Dressed(dressing(None)));
    let request = crate::export::ExportRequest {
        dressing: dressing(None),
        clips: vec!["walk".to_owned()],
    };
    let job = viewport.export(request.clone()).unwrap();
    let assets = viewport.assets().unwrap();
    let tables = crate::dressing::DressingTables::open(&assets.resolver, &assets.profile).unwrap();
    let direct = crate::export::export_glb(&assets.resolver, &assets.profile, &tables, &request).unwrap();
    let exported = job.wait().unwrap();
    assert!(
        exported == direct,
        "the viewport's export ({} bytes) differs from the library's ({} bytes)",
        exported.len(),
        direct.len()
    );
}

/// Names the test a child process of the test binary runs.
const CHILD: &str = "CS_VIEWER_WARNING_TEST_CHILD";
/// The profile warning [`dressed_with_a_stray_quest`] gives.
const QUEST_WARNING: &str = "tables/quests.cstbl row 7: quest has no step 1";

/// In the child process that runs `test` (given as `concat!(module_path!(), "::<test name>")`), `None`. In any other
/// process, runs that test alone in a child process, asserts that it ran and passed, and returns its output.
fn in_child(test: &str) -> Option<std::process::Output> {
    let name = test.split_once("::").map_or(test, |(_, path)| path);
    if std::env::var(CHILD).is_ok_and(|child| child == name) {
        return None;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{name} in its own process: {output:?}"
    );
    Some(output)
}

/// The dressed package with a quest 7 that has a step 2 and no step 1, which its profile load warns about.
fn dressed_with_a_stray_quest(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    std::fs::write(
        path.join("tables/quests.toml"),
        "[[row]]\nid = 7\ntitle = 'quest.seven'\n",
    )?;
    std::fs::write(
        path.join("tables/quest_steps.toml"),
        "[[row]]\nquest = 7\nstep = 2\nvariant = 0\n",
    )?;
    Ok(())
}

/// Records each warning it receives, and each start.
#[derive(Default)]
struct Warnings(Mutex<Vec<String>>);

impl ProgressSink for Warnings {
    fn start(&self) {
        self.0.lock().unwrap().push("start".to_owned());
    }

    fn diagnostic(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

/// Creates a viewport on the dressed package with a stray quest, reporting to `sink`, and shows the dressed
/// character, as a tool that dresses a character does.
fn dress_with(sink: Option<Arc<dyn ProgressSink>>) -> (TempDir, Viewport) {
    let folder = folder(dressed_with_a_stray_quest);
    let mut config = config_for(open_folder(folder.path(), Limits::default()).unwrap());
    config.sink = sink;
    let gpu = GpuDevice::headless().unwrap();
    let mut viewport = Viewport::new(&gpu, config).unwrap();
    viewport.wait_prepared(WAIT).unwrap();
    show(&mut viewport, Subject::Dressed(dressing(None)));
    (folder, viewport)
}

// ENG-164, ENG-160: a viewport given a sink reports the warnings of the runtime profile it loads on its preparation
// thread (a quest without a step 1) to the sink and none to standard error, while it shows a dressed character; a
// reload sends the reloaded folder's and profile's warnings there too.
#[test]
fn eng_164_a_viewport_with_a_sink_reports_profile_warnings_there() {
    let Some(output) = in_child(concat!(
        module_path!(),
        "::eng_164_a_viewport_with_a_sink_reports_profile_warnings_there"
    )) else {
        let sink = Arc::new(Warnings::default());
        let (folder, mut viewport) = dress_with(Some(sink.clone()));
        assert_eq!(
            *sink.0.lock().unwrap(),
            [format!("warning: {QUEST_WARNING}")],
            "the preparation's warnings"
        );
        sink.0.lock().unwrap().clear();
        std::fs::write(
            folder.path().join("tables/quests.toml"),
            "[[row]]\nid = 7\ntitle = 'quest.seven'\n\n[[row]]\nid = 8\ntitle = 'quest.eight'\n",
        )
        .unwrap();
        viewport
            .reload(&["tables/quests.cstbl".parse().unwrap()])
            .unwrap();
        viewport.wait_prepared(WAIT).unwrap();
        let reloaded = sink.0.lock().unwrap().clone();
        assert_eq!(
            reloaded.first().map(String::as_str),
            Some("start"),
            "{reloaded:#?}"
        );
        for line in [QUEST_WARNING, "tables/quests.cstbl row 8: quest has no step 1"] {
            assert!(
                reloaded.contains(&format!("warning: {line}")),
                "{line:?} not reported on the reload: {reloaded:#?}"
            );
        }
        return;
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("quest has no step 1"),
        "the viewport wrote a profile warning to standard error:\n{stderr}"
    );
}

// ENG-164, ENG-160: a viewport without a sink prints the profile's warnings to standard error, as before.
#[test]
fn eng_164_a_viewport_with_no_sink_prints_profile_warnings_to_stderr() {
    let Some(output) = in_child(concat!(
        module_path!(),
        "::eng_164_a_viewport_with_no_sink_prints_profile_warnings_to_stderr"
    )) else {
        dress_with(None);
        return;
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.lines().any(|line| line == QUEST_WARNING),
        "{QUEST_WARNING:?} not on standard error:\n{stderr}"
    );
}
