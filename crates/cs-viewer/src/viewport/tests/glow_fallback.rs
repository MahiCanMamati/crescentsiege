//! FXR-085 (Q-1877) on the dressed viewport: a hand glow that cannot load drops only the glow. The character loads and
//! draws, its plug is attached without a glow, and the trail colour still applies.

use cs_engine::scene::character::glow_warned;
use cs_formats::character::plug as format_plug;

use super::*;
use crate::fixtures::{GLAIVE, GLOWING_GLAIVE, PLAYER, SWORD, VARIANT_TRAIL, dressed};

/// The glaive's own trail colour (its base row's), which the plain variant keeps.
const GLAIVE_TRAIL: [u8; 4] = [255, 224, 160, 255];
/// An effect mesh the package lacks.
const MISSING_MESH: &str = "meshes/missing_glow.glb";

fn holding(item: u32) -> Subject {
    let mut dressing = Dressing::new(PLAYER);
    dressing.equipment = vec![(0, item)];
    Subject::Dressed(dressing)
}

/// The sword plug's effect mesh, after `change` has rewritten it.
fn sword_effect_mesh(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let sword = format_plug::parse(&std::fs::read(path.join(SWORD))?)?;
    Ok(sword.effect_mesh.ok_or("the sword plug has no effect mesh")?)
}

/// [`dressed`] with the sword plug's effect mesh pointing at an asset the package lacks.
fn missing_mesh(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    let mut sword = format_plug::parse(&std::fs::read(path.join(SWORD))?)?;
    sword.effect_mesh = Some(MISSING_MESH.to_owned());
    std::fs::write(path.join(SWORD), sword.to_toml())?;
    Ok(())
}

/// [`dressed`] with the sword plug's effect mesh pointing at an asset that is not a mesh (the effect bundle), which
/// does not read as one.
fn corrupt_mesh(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    let mut sword = format_plug::parse(&std::fs::read(path.join(SWORD))?)?;
    sword.effect_mesh = Some(crate::fixtures::BOARDS.to_owned());
    std::fs::write(path.join(SWORD), sword.to_toml())?;
    Ok(())
}

/// [`dressed`] with the sword plug's effect mesh file a glTF that holds no mesh.
fn empty_mesh(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    let mesh = sword_effect_mesh(path)?;
    let mut json = br#"{"asset":{"version":"2.0"},"scenes":[{"nodes":[]}],"scene":0}"#.to_vec();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let length = u32::try_from(12 + 8 + json.len())?;
    let mut glb = Vec::new();
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&length.to_le_bytes());
    glb.extend_from_slice(&u32::try_from(json.len())?.to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&json);
    std::fs::write(path.join(mesh), glb)?;
    Ok(())
}

/// [`dressed`] without the glow descriptor its effect row names.
fn missing_glow(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    std::fs::remove_file(path.join("fx/blade.csglow"))?;
    Ok(())
}

/// [`dressed`] with a glow descriptor whose skin bundle the package lacks.
fn missing_skin(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    std::fs::write(
        path.join("fx/blade.csglow"),
        "effect = 'fx/missing_skin.cseffect'\njitter_steps = 1\n",
    )?;
    Ok(())
}

fn shown_character(viewport: &mut Viewport) -> &mut cs_engine::scene::character::Character {
    let Some(Preview::Character(character)) =
        viewport.parts().unwrap().object.map(|object| &mut object.preview)
    else {
        panic!("the dressed subject is not a character");
    };
    character
}

/// Shows `item` in the right hand: the right plug's asset, trail colour and whether a glow is attached.
fn right_plug(viewport: &mut Viewport, item: u32) -> (String, Option<[u8; 4]>, bool) {
    let pixels = show(viewport, holding(item));
    assert_drawn(&pixels, "a character holding the item");
    let character = shown_character(viewport);
    let asset = character
        .plug_slots()
        .find(|(slot, _)| *slot == "right")
        .and_then(|(_, plug)| plug)
        .map(|(asset, _)| asset.to_owned())
        .expect("the right hand has no plug");
    let (trail, glow) = character
        .plug_glow("right")
        .expect("the right plug is not attached");
    (asset, trail, glow)
}

// FXR-085 (Q-1877): a glowing hand whose effect mesh is missing, not a mesh, or holds no mesh loads and draws: its plug is attached
// without the glow, and the variant's trail colour still applies. The intact package attaches the glow.
#[test]
fn fxr_085_a_glow_whose_effect_mesh_cannot_load_drops_only_the_glow() {
    let intact = folder(dressed);
    let mut shown = viewport(intact.path());
    assert_eq!(
        right_plug(&mut shown, GLOWING_GLAIVE),
        (SWORD.to_owned(), Some(VARIANT_TRAIL), true),
        "the intact glow is not attached"
    );
    for (generate, what) in [
        (
            missing_mesh as fn(&Path) -> Result<(), Box<dyn std::error::Error>>,
            "missing",
        ),
        (corrupt_mesh, "unreadable"),
        (empty_mesh, "empty"),
    ] {
        let broken = folder(generate);
        let mesh = sword_effect_mesh(broken.path()).unwrap();
        let mut viewport = viewport(broken.path());
        assert_eq!(
            right_plug(&mut viewport, GLOWING_GLAIVE),
            (SWORD.to_owned(), Some(VARIANT_TRAIL), false),
            "a {what} effect mesh"
        );
        assert!(glow_warned(&mesh), "a {what} effect mesh is not logged");
        // FXR-085: logged once per asset; a second character with the same broken mesh loads as the first.
        assert_eq!(
            right_plug(&mut viewport, GLOWING_GLAIVE),
            (SWORD.to_owned(), Some(VARIANT_TRAIL), false),
            "a second character with a {what} effect mesh"
        );
    }
}

// FXR-085 (Q-1877): a glowing hand whose glow descriptor, or the glow's skin bundle, is missing loads and draws with
// its plug and without the glow; the variant's trail colour still applies.
#[test]
fn fxr_085_a_glow_whose_effect_cannot_load_drops_only_the_glow() {
    for (generate, asset) in [
        (
            missing_glow as fn(&Path) -> Result<(), Box<dyn std::error::Error>>,
            "fx/blade.csglow",
        ),
        (missing_skin, "fx/missing_skin.cseffect"),
    ] {
        let broken = folder(generate);
        let mut viewport = viewport(broken.path());
        assert_eq!(
            right_plug(&mut viewport, GLOWING_GLAIVE),
            (SWORD.to_owned(), Some(VARIANT_TRAIL), false),
            "{asset}"
        );
        assert!(glow_warned(asset), "{asset} is not logged");
    }
}

// FXR-085 (Q-1877): an item without a glow never reads its plug's effect mesh, so a broken one fails nothing.
#[test]
fn fxr_085_a_hand_without_a_glow_does_not_read_its_effect_mesh() {
    for generate in [
        missing_mesh as fn(&Path) -> Result<(), Box<dyn std::error::Error>>,
        corrupt_mesh,
        empty_mesh,
    ] {
        let broken = folder(generate);
        let mut viewport = viewport(broken.path());
        assert_eq!(
            right_plug(&mut viewport, GLAIVE),
            (SWORD.to_owned(), Some(GLAIVE_TRAIL), false)
        );
    }
}
