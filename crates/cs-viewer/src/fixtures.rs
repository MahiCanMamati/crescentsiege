//! T-ENG-18's synthetic package, shared by the dressed viewport subject's tests (ENG-165, on the GPU) and the export's
//! tests (ENG-166, without one).

use std::path::Path;

use cs_formats::character::plug::{ClipMapRow, Plug, PlugClip};
use cs_formats::character::{part, plug};
use cs_formats::effect;
use cs_formats::mesh::{BlendFactor, TextureSource};

use crate::dressing::Dressing;

/// The synthetic player's looks row and the character it names.
pub(crate) const PLAYER: u32 = 1;
pub(crate) const CHARACTER: &str = "looks/1.cschr";
/// The hand item, whose plain variant 0 and glowing variant 5 (FXR-085, with its own trail colour, FXR-086) both
/// carry its effect plug.
pub(crate) const GLAIVE: u32 = 1010;
pub(crate) const GLOWING_GLAIVE: u32 = GLAIVE + 5;
/// The variant's trail colour.
pub(crate) const VARIANT_TRAIL: [u8; 4] = [32, 64, 255, 255];
/// Two body items: a coat that hides the lower part slot, and a helm worn in the hair slot.
pub(crate) const COAT: u32 = 3000;
pub(crate) const HELM: u32 = 3010;
/// The base package's simple cloak, renumbered to a multiple of the variant divisor.
pub(crate) const SIMPLE_CLOAK: u32 = 2000;
pub(crate) const WHOLE: &str = "looks/parts/whole.part.glb";
pub(crate) const HELM_PART: &str = "looks/parts/hair07.part.glb";

fn append(path: &Path, file: &str, rows: &str) -> std::io::Result<()> {
    let path = path.join(file);
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(path, format!("{old}\n{rows}\n"))
}

/// T-ENG-18's synthetic package: the looks fixture with two body slots and their items (a coat whose look hides the
/// lower part slot, and a helm in the hair slot), a hand item with a glowing variant whose item carries an effect
/// plug, and the item profile's variant divisor (ITM-020).
pub(crate) fn dressed(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    cs_testdata::generate_with_looks(path)?;
    let effects = tempfile::tempdir()?;
    cs_testdata::generate_with_capture_assets(effects.path())?;
    std::fs::create_dir_all(path.join("fx"))?;
    let boards = BOARDS;
    std::fs::copy(effects.path().join(boards), path.join(boards))?;
    std::fs::write(
        path.join("fx/blade.csglow"),
        format!("effect = '{boards}'\njitter_steps = 1\n"),
    )?;
    std::fs::write(
        path.join("fx/socket.csfxplug"),
        format!("[[entry]]\neffect = '{boards}'\njoint = 1\noffset = [0.0, 0.75, 0.0]\n"),
    )?;
    append(
        path,
        "tables/effects.toml",
        "[[row]]\nid = 2\neffect = 'fx/blade.csglow'",
    )?;
    append(
        path,
        "tables/equipment_slots.toml",
        "[[row]]\nid = 3\nkey = 'torso'\nrole = 'body'\npart_slot = 'upper'\n\n\
         [[row]]\nid = 4\nkey = 'head'\nrole = 'body'\npart_slot = 'hair'",
    )?;
    // Every item key is a multiple of the variant divisor (ITM-020): the base package's items are renumbered.
    let items = path.join("tables/items.toml");
    let renumbered = std::fs::read_to_string(&items)?
        .replace("id = 1001", "id = 1000")
        .replace("id = 2001", &format!("id = {SIMPLE_CLOAK}"))
        .replace("id = 2002", "id = 2010");
    std::fs::write(items, renumbered)?;
    append(
        path,
        "tables/items.toml",
        &format!(
            "[[row]]\nid = {COAT}\nname = 'item.synthetic_coat'\ncategory = 'armour'\nmodel = 4\nslots = [3]\n\n\
             [[row]]\nid = {HELM}\nname = 'item.synthetic_helm'\ncategory = 'armour'\nmodel = 5\nslots = [4]\n\n\
             [[row]]\nid = {GLAIVE}\nname = 'item.synthetic_glaive'\ncategory = 'weapon'\nmodel = 1\nslots = [0]\n\
             variant_set = 1\ntrail_colour = [255, 224, 160, 255]\neffect_plug = 'fx/socket.csfxplug'"
        ),
    )?;
    append(
        path,
        "tables/item_looks.toml",
        &format!(
            "[[row]]\nid = 4\nmodel = 4\npart = '{WHOLE}'\nhides = ['lower']\n\n\
             [[row]]\nid = 5\nmodel = 5\npart = '{HELM_PART}'"
        ),
    )?;
    let [r, g, b, a] = VARIANT_TRAIL;
    std::fs::write(
        path.join("tables/item_variants.toml"),
        format!(
            "[[row]]\nid = 10\n\n\
             [[row]]\nid = 15\nupgrade = 5\nglow_effect = 2\ntrail_colour = [{r}, {g}, {b}, {a}]\n"
        ),
    )?;
    let manifest = path.join("profile/profile.toml");
    let profile = std::fs::read_to_string(&manifest)?
        .replace("values = [\"looks\"]", "values = [\"looks\", \"items\"]");
    assert!(
        profile.contains("\"items\""),
        "the synthetic profile's parts changed"
    );
    std::fs::write(manifest, profile)?;
    std::fs::write(path.join("profile/items.toml"), "variant_divisor = 10\n")?;
    // The looks fixture's face and hair slots, listed so that an equipment slot can dress them.
    let looks = path.join("profile/looks.toml");
    let slots = std::fs::read_to_string(&looks)?.replace("\"head\"]", "\"head\", \"face\", \"hair\"]");
    assert!(slots.contains("\"hair\""), "the synthetic part slots changed");
    std::fs::write(looks, slots)?;
    Ok(())
}

/// [`scripted`]'s `weapon_visuals` rule (FXR-086): a glow, trail colour and hit effect computed from the item's
/// `upgrade` and number, not from its `glow_effect`, `trail_colour` and `hit_effect` columns; an item without an upgrade
/// has none.
pub(crate) const VISUALS_RULE: &str = "return { weapon_visuals = function(item)
    local upgrade = item.upgrade or 0
    if upgrade == 0 then
        return { glow_effect = 0, hit_effect = 0 }
    end
    return { glow_effect = 40 + upgrade, trail_colour = { 1, 2, 3, upgrade }, hit_effect = item.id - 1000 }
end }";

/// [`dressed`] whose profile binds [`VISUALS_RULE`] as its scripted `weapon_visuals` (ARCH-055), shipped to both sides.
pub(crate) fn scripted(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    let manifest = path.join("profile/profile.toml");
    let profile =
        std::fs::read_to_string(&manifest)?.replace("profile_api = \"1.0\"", "profile_api = \"1.1\"");
    assert!(
        profile.contains("profile_api = \"1.1\""),
        "the synthetic profile's API version changed"
    );
    std::fs::write(manifest, profile)?;
    std::fs::create_dir_all(path.join("profile/rules"))?;
    std::fs::write(path.join("profile/rules/visuals.luau"), VISUALS_RULE)?;
    // A client-side rule ships to both sides (ARCH-054); the package's `[roles]` table ends its descriptor.
    append(path, "package.toml", "both = [\"profile/rules/visuals.luau\"]")?;
    Ok(())
}

/// The effect bundle of [`dressed`]'s glow and effect plug, whose parts blend as the state's blend bit says.
pub(crate) const BOARDS: &str = "fx/boards.cseffect";

/// [`dressed`] with every part of its effect bundle (the glow's skin part and the effect plug's mesh part among them)
/// blending: the state's blend bit set, with `src` and `dst` as the blend factors.
pub(crate) fn reblended(
    path: &Path,
    src: BlendFactor,
    dst: BlendFactor,
) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    let file = path.join(BOARDS);
    let mut boards = effect::read(&std::fs::read(&file)?)?;
    for part in &mut boards.parts {
        part.common.state |= 1;
        part.common.src_factor = src;
        part.common.dst_factor = dst;
    }
    std::fs::write(&file, effect::write(&boards)?)?;
    Ok(())
}

/// [`dressed`] with its glow and effect mesh blending additively (source alpha, destination one).
pub(crate) fn additive(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    reblended(path, BlendFactor::SrcAlpha, BlendFactor::One)
}

/// The hand item's plug, the simple cloak's plug, and the texture sequences [`flipping`] gives them.
pub(crate) const SWORD: &str = "characters/hero/sword.csplug";
pub(crate) const CLOAK: &str = "characters/hero/cloak_simple.csplug";
pub(crate) const LOOPING: &str = "textures/anim_loop.cstexseq";
pub(crate) const PING_PONG: &str = "textures/anim_pingpong.cstexseq";
/// The inline frames of [`flipping`]'s hand plug, and their rate.
pub(crate) const PLUG_FRAMES: [&str; 3] = [
    "textures/seq_frame_0.ktx2",
    "textures/seq_frame_1.ktx2",
    "textures/seq_frame_2.ktx2",
];
pub(crate) const PLUG_FPS: f32 = 4.0;

/// [`dressed`] with flipbook materials (MESH-022, TEX-030): the hand item's plug flips [`PLUG_FRAMES`] at
/// [`PLUG_FPS`], the simple cloak draws the looping texture sequence, and the coat's whole part draws its first
/// material from the ping-pong one.
pub(crate) fn flipping(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    flip(path)
}

/// [`additive`] and [`flipping`] together.
pub(crate) fn additive_flipping(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    additive(path)?;
    flip(path)
}

fn flip(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    for (id, texture) in [
        (
            SWORD,
            TextureSource::Frames {
                fps: PLUG_FPS,
                frames: PLUG_FRAMES.map(|frame| Some(frame.to_owned())).to_vec(),
            },
        ),
        (CLOAK, TextureSource::Single(LOOPING.to_owned())),
    ] {
        let file = path.join(id);
        let mut descriptor = plug::parse(&std::fs::read(&file)?)?;
        descriptor.material.texture = texture;
        std::fs::write(&file, descriptor.to_toml())?;
    }
    let file = path.join(WHOLE);
    let mut whole = part::read(&std::fs::read(&file)?)?;
    whole.materials[0].texture = TextureSource::Single(PING_PONG.to_owned());
    std::fs::write(&file, whole.to_glb()?)?;
    Ok(())
}

/// The full T-ENG-18 outfit, an unknown item number in the costume slot and an item in a slot the package lacks.
pub(crate) fn equipment() -> Vec<(u8, u32)> {
    vec![
        (0, GLOWING_GLAIVE),
        (1, SIMPLE_CLOAK),
        (3, COAT),
        (4, HELM),
        (2, 9999),
        (77, GLAIVE),
    ]
}

/// T-ENG-18's dressing: the synthetic player with an appearance and [`equipment`], showing `clip`.
pub(crate) fn dressing(clip: Option<&str>) -> Dressing {
    Dressing {
        looks: PLAYER,
        face: Some(7),
        hair: Some(0),
        equipment: equipment(),
        clip: clip.map(str::to_owned),
    }
}

/// [`skeletal`]'s left-hand item and its equipment slot: a bow whose look is [`BOW`], with the glow of the glaive's
/// variant (FXR-085) on its effect mesh.
pub(crate) const BOW_ITEM: u32 = 1020;
pub(crate) const LEFT_HAND: u8 = 5;
/// The bow item's plug: a skeletal plug (CHR-035) carrying [`BOW_CHARACTER`] on the sword's joint.
pub(crate) const BOW: &str = "looks/bow.csplug";
/// The character [`BOW`] carries: the synthetic hero, whose collision part and plugs a plug character never draws.
pub(crate) const BOW_CHARACTER: &str = "characters/hero/hero.cschr";
/// [`BOW`]'s scale.
pub(crate) const BOW_SCALE: f32 = 0.3;

/// [`BOW`]'s clip map: the wearer's idle (clip 0) loops the hero's idle, its walk (1) loops the hero's shorter
/// `upper_wave`, its attack (2) plays the hero's attack once and holds it, and its two upper-body clips (3 and 4) loop
/// the hero's walk.
pub(crate) fn bow_clip_map() -> Vec<ClipMapRow> {
    let row = |from, to, slot, once| ClipMapRow { from, to, slot, once };
    vec![
        row(0, 0, PlugClip::Name("idle".to_owned()), false),
        row(1, 1, PlugClip::Name("upper_wave".to_owned()), false),
        row(2, 2, PlugClip::Name("attack".to_owned()), true),
        row(3, 4, PlugClip::Index(1), false),
    ]
}

/// [`dressed`] with [`bow`].
pub(crate) fn skeletal(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    dressed(path)?;
    bow(path)
}

/// Adds to a [`dressed`] package a left-hand slot ([`LEFT_HAND`]) and [`BOW_ITEM`], whose look is [`BOW`]: a
/// skeletal plug (CHR-035) with the sword's joint, offset, rotation, effect mesh and trail, scaled by [`BOW_SCALE`].
pub(crate) fn bow(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let sword = plug::parse(&std::fs::read(path.join(SWORD))?)?;
    let mut bow = Plug::skeletal(BOW_CHARACTER, sword.joint.clone(), bow_clip_map());
    bow.offset = sword.offset;
    bow.rotation = sword.rotation;
    bow.scale = [BOW_SCALE; 3];
    bow.effect_mesh = sword.effect_mesh.clone();
    bow.trail = sword.trail;
    std::fs::write(path.join(BOW), bow.to_toml())?;
    append(
        path,
        "tables/equipment_slots.toml",
        &format!("[[row]]\nid = {LEFT_HAND}\nkey = 'left_hand'\nrole = 'left_hand'"),
    )?;
    append(
        path,
        "tables/items.toml",
        &format!(
            "[[row]]\nid = {BOW_ITEM}\nname = 'item.synthetic_bow'\ncategory = 'weapon'\nmodel = 6\n\
             slots = [{LEFT_HAND}]\nglow_effect = 2"
        ),
    )?;
    append(
        path,
        "tables/item_looks.toml",
        &format!("[[row]]\nid = 6\nmodel = 6\nplug = '{BOW}'"),
    )?;
    Ok(())
}

/// [`equipment`] with [`BOW_ITEM`] in the left hand.
pub(crate) fn equipment_with_bow() -> Vec<(u8, u32)> {
    let mut equipment = equipment();
    equipment.push((LEFT_HAND, BOW_ITEM));
    equipment
}
