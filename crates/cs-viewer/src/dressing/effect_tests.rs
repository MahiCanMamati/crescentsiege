//! The dresser's hand glows that cannot load (FXR-085, Q-1877) and its left-hand effect plugs (ITM-081, Q-1878), on
//! the synthetic package of [`crate::fixtures::dressed`], without a GPU.

use std::path::Path;

use cs_engine::assets::RuntimeProfile;
use cs_formats::character::plug as format_plug;
use cs_pack_core::Limits;

use super::*;
use crate::fixtures::{self, GLAIVE, GLOWING_GLAIVE, PLAYER, SWORD};

/// The synthetic package written by `build` and changed by `change`, dressed with `equipment`.
fn dress_changed(
    change: impl FnOnce(&Path),
    equipment: Vec<(u8, u32)>,
) -> Result<(Dressed, Vec<(String, bool)>), ViewportError> {
    let folder = tempfile::tempdir().unwrap();
    fixtures::dressed(folder.path()).unwrap();
    change(folder.path());
    let opened = crate::package::open_folder(folder.path(), Limits::default()).unwrap();
    let profile = RuntimeProfile::load(&opened.resolver, &[]).unwrap();
    let tables = DressingTables::open(&opened.resolver, &profile).unwrap();
    let mut dressing = Dressing::new(PLAYER);
    dressing.equipment = equipment;
    let dressed = dress(&opened.resolver, &profile, &tables, &dressing)?;
    let effects = dressed
        .outfit
        .effect_plugs
        .iter()
        .map(|plug| (plug.asset.clone(), plug.gated))
        .collect();
    Ok((dressed, effects))
}

/// Points the sword plug's effect mesh at `asset`.
fn set_effect_mesh(folder: &Path, asset: &str) {
    let mut sword = format_plug::parse(&std::fs::read(folder.join(SWORD)).unwrap()).unwrap();
    sword.effect_mesh = Some(asset.to_owned());
    std::fs::write(folder.join(SWORD), sword.to_toml()).unwrap();
}

// FXR-085 (Q-1877): the dresser lists a hand's glow that cannot load with the asset and why: a missing effect mesh,
// one that is not a mesh, a missing glow descriptor, or a glow whose skin bundle is missing. The hand's visuals are
// still listed with their glow and trail colour, and a hand whose glow loads lists nothing.
#[test]
fn fxr_085_the_dresser_lists_a_glow_that_cannot_load_with_why() {
    let glowing = vec![(0, GLOWING_GLAIVE)];
    let (dressed, _) = dress_changed(|_| {}, glowing.clone()).unwrap();
    assert_eq!(dressed.result.unloadable_glows, [], "a glow that loads is listed");

    let missing = "meshes/missing_glow.glb";
    for (change, asset, why) in [
        (
            Box::new(|folder: &Path| set_effect_mesh(folder, missing)) as Box<dyn FnOnce(&Path)>,
            missing.to_owned(),
            "missing",
        ),
        (
            Box::new(|folder: &Path| set_effect_mesh(folder, fixtures::BOARDS)),
            fixtures::BOARDS.to_owned(),
            "expected mesh",
        ),
        (
            Box::new(|folder: &Path| std::fs::remove_file(folder.join("fx/blade.csglow")).unwrap()),
            "fx/blade.csglow".to_owned(),
            "",
        ),
        (
            Box::new(|folder: &Path| {
                std::fs::write(
                    folder.join("fx/blade.csglow"),
                    "effect = 'fx/missing_skin.cseffect'\njitter_steps = 1\n",
                )
                .unwrap();
            }),
            "fx/missing_skin.cseffect".to_owned(),
            "",
        ),
    ] {
        let (dressed, _) = dress_changed(change, glowing.clone())
            .unwrap_or_else(|error| panic!("{asset}: the character does not dress: {error}"));
        let [glow] = dressed.result.unloadable_glows.as_slice() else {
            panic!("{asset}: {:#?}", dressed.result.unloadable_glows);
        };
        assert_eq!((glow.hand, glow.glow_effect), (Hand::Right, 2), "{asset}");
        assert_eq!(glow.asset, asset);
        assert!(glow.reason.contains(why), "{asset}: {}", glow.reason);
        let [visual] = dressed.result.visuals.as_slice() else {
            panic!("{asset}: {:#?}", dressed.result.visuals);
        };
        assert_eq!(
            (visual.glow_effect, visual.trail_colour),
            (Some(2), Some(fixtures::VARIANT_TRAIL)),
            "{asset}"
        );
    }

    // A hand without a glow does not read its effect mesh, so a broken one is not listed.
    let (dressed, _) = dress_changed(|folder| set_effect_mesh(folder, missing), vec![(0, GLAIVE)]).unwrap();
    assert_eq!(dressed.result.unloadable_glows, []);
}

/// A left-hand slot (5) and a costume slot covering it (6), and three items: one with both effect plugs, one with only
/// `effect_plug` and one with only `effect_plug_left`.
fn left_hand(folder: &Path) {
    let append = |file: &str, rows: &str| {
        let path = folder.join(file);
        let old = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, format!("{old}\n{rows}\n")).unwrap();
    };
    append(
        "tables/equipment_slots.toml",
        "[[row]]\nid = 5\nkey = 'left_hand'\nrole = 'left_hand'\n\n\
         [[row]]\nid = 6\nkey = 'left_cover'\nrole = 'costume'\ncovers = [5]",
    );
    append(
        "tables/items.toml",
        "[[row]]\nid = 4000\nname = 'item.synthetic_pair'\neffect_plug = 'fx/socket.csfxplug'\n\
         effect_plug_left = 'fx/left.csfxplug'\n\n\
         [[row]]\nid = 4010\nname = 'item.synthetic_single'\neffect_plug = 'fx/socket.csfxplug'\n\n\
         [[row]]\nid = 4020\nname = 'item.synthetic_left_only'\neffect_plug_left = 'fx/left.csfxplug'",
    );
    let socket = std::fs::read(folder.join("fx/socket.csfxplug")).unwrap();
    std::fs::write(folder.join("fx/left.csfxplug"), socket).unwrap();
}

// ITM-081 (Q-1878): the dresser lists the effect plugs the outfit attaches, each with the item it came from: an item
// in the left hand, or in a slot covering it, gives its `effect_plug_left`, and one without falls back to its
// `effect_plug`; an item with only `effect_plug_left` gives nothing in the right hand.
#[test]
fn itm_081_the_dresser_lists_the_left_hand_effect_plug() {
    let item = |slot, item| Origin::Item { slot, item };
    for (equipment, expected) in [
        (vec![(0, 4000)], vec![("fx/socket.csfxplug", item(0, 4000))]),
        (vec![(5, 4000)], vec![("fx/left.csfxplug", item(5, 4000))]),
        (vec![(6, 4000)], vec![("fx/left.csfxplug", item(6, 4000))]),
        (vec![(5, 4010)], vec![("fx/socket.csfxplug", item(5, 4010))]),
        (vec![(0, 4020)], vec![]),
        (vec![(5, 4020)], vec![("fx/left.csfxplug", item(5, 4020))]),
        (
            vec![(0, 4010), (5, 4000)],
            vec![
                ("fx/socket.csfxplug", item(0, 4010)),
                ("fx/left.csfxplug", item(5, 4000)),
            ],
        ),
    ] {
        let (dressed, outfit) = dress_changed(left_hand, equipment.clone()).unwrap();
        let listed: Vec<(&str, Origin)> = dressed
            .result
            .effects
            .iter()
            .map(|effect| (effect.asset.as_str(), effect.origin))
            .collect();
        assert_eq!(listed, expected, "{equipment:?}");
        let listed: Vec<(String, bool)> = dressed
            .result
            .effects
            .iter()
            .map(|effect| (effect.asset.to_string(), effect.gated))
            .collect();
        assert_eq!(listed, outfit, "{equipment:?}: the listing is not the outfit's");
    }
}
