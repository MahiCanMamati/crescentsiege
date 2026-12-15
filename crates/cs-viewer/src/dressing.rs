//! A character dressed from a looks row, an appearance and an equipment list (ENG-165), as `cs-client` dresses a
//! player: ITM-070 to ITM-077 with the package's looks and item tables, variants included (ITM-020).
//!
//! [`dress`] is the one dresser of the viewer library. The viewport's loader calls it for a
//! [`Subject::Dressed`](crate::viewport::Subject::Dressed) and then loads the character from what it returns; an
//! exporter of the dressed character (ENG-166) calls it the same way, off the viewport, with only the package's
//! resolver and runtime profile. The outfit it returns is the one cs-world's dresser gives for a player with that
//! looks row, appearance and equipment (the same call `cs-client` makes for an entity), and its
//! [`DressingResult`] lists what that outfit chose and why, so a tool can show it.

use std::collections::{BTreeMap, BTreeSet};

use cs_engine::assets::{PrerequisiteMissing, ReleaseProfile, RuntimeProfile, read_kind};
use cs_engine::scene::character::{AnimationSource, GlowFailure, glow_bundles, read_glow_mesh};
use cs_formats::character::ClipTable;
use cs_formats::character::descriptor::{self, Character};
use cs_formats::character::plug::{self, ClipMapRow, JointRef};
use cs_pack_core::{AssetId, AssetKind, Resolver};
use cs_profile::Profile;
use cs_profile::engine::entities::{AnimationKind, ClipReference};
use cs_profile::engine::looks::{DEFAULT_FACE_SLOT, DEFAULT_HAIR_SLOT};
use cs_world::effects::table::{EffectAsset, EffectTable, read_asset};
use cs_world::items::outfit::{Outfit, OutfitEffectPlug, OutfitPlug};
use cs_world::items::{EquipmentSlot, ItemCatalog, ItemLookRow, ItemView, SlotRole};
use cs_world::looks::{
    Appearance, FACE_SLOT, HAIR_SLOT, LookSource, LooksRow, LooksTable, PLUG_SLOTS, parts_in_draw_order,
};

use crate::viewport::ViewportError;

/// The compiled looks table (ITM-050), which a package that dresses characters has.
pub(crate) const LOOKS_TABLE: &str = "tables/looks.cstbl";

/// What to dress (ENG-165): a looks row, an appearance and an equipment list, and the clip slot to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dressing {
    /// The looks row, by its key (the `id` column of `tables/looks`, ITM-050).
    pub looks: u32,
    /// The face number of the appearance (ITM-071); `None` keeps the descriptor's face.
    pub face: Option<u32>,
    /// The hair number of the appearance (ITM-073); `None` keeps the descriptor's hair.
    pub hair: Option<u32>,
    /// The worn items as (equipment slot, item number): the slot is the `id` of an `equipment_slots` row (ITM-030),
    /// the item number an `items` key with its variant (ITM-020). A slot named twice wears the later item.
    pub equipment: Vec<(u8, u32)>,
    /// The clip slot to show ([`ClipSlot::name`]); `None` shows the rest pose.
    pub clip: Option<String>,
}

impl Dressing {
    /// The looks row `looks` with no appearance, no equipment and no clip.
    pub fn new(looks: u32) -> Self {
        Self {
            looks,
            face: None,
            hair: None,
            equipment: Vec::new(),
            clip: None,
        }
    }
}

/// The package tables a dressing reads: the looks table (ITM-050) and the client's item catalog (ITM-020 to
/// ITM-030, the item looks of ITM-070). Open them once and dress any number of characters with them.
#[derive(Debug)]
pub struct DressingTables {
    looks: LooksTable,
    items: ItemCatalog,
}

impl DressingTables {
    /// Opens the package's looks and item tables against its profile.
    pub fn open(resolver: &Resolver, profile: &RuntimeProfile) -> Result<Self, ViewportError> {
        let source = ReleaseProfile(resolver);
        let looks = LooksTable::open_from(profile.profile.tables(), &source)
            .map_err(|error| ViewportError::Load(format!("the looks table: {error}")))?;
        let items = profile
            .client_items(&source)
            .map_err(|error| ViewportError::Load(format!("the item tables: {error}")))?;
        Ok(Self { looks, items })
    }

    /// The looks table.
    pub fn looks(&self) -> &LooksTable {
        &self.looks
    }

    /// The client's item catalog.
    pub fn items(&self) -> &ItemCatalog {
        &self.items
    }

    /// cs-world's dresser for a player (ITM-070 to ITM-077), as `cs-client` calls it for an entity without a form,
    /// a back override or a clan grade.
    pub(crate) fn outfit(
        &self,
        source: LookSource,
        worn: &[(u8, u32)],
        descriptor: &Character,
        animation: &AnimationSource,
    ) -> Option<Outfit> {
        self.looks.dress_with_social(
            &self.items,
            source,
            worn,
            descriptor,
            animation.skeleton(),
            None,
            None,
        )
    }
}

/// A dressed character: what a viewport loads and an exporter writes (ENG-165, ENG-166).
#[derive(Debug)]
pub struct Dressed {
    /// The character descriptor the looks row names.
    pub character: AssetId,
    /// That descriptor.
    pub descriptor: Character,
    /// Its skeleton, timeline and clips, for a player (CHR, ANI).
    pub animation: AnimationSource,
    /// What cs-world's dresser chose: the parts, plugs, effect plugs and hand visuals.
    pub outfit: Outfit,
    /// The outfit explained: each part, plug, effect and visual with where it came from, and each slot left empty
    /// with why.
    pub result: DressingResult,
    /// The clip slots the body has.
    pub clip_slots: Vec<ClipSlot>,
}

/// Dresses `dressing` with the package's tables (ENG-165): reads the looks row's character descriptor and its
/// animation, runs cs-world's dresser for a player (the call `cs-client` makes) and explains its outfit.
///
/// This is the shared entry point for the viewport's dressed subject and for exporting a dressed character
/// (ENG-166): it needs only the package's resolver, its runtime profile and the opened tables, and loads nothing on
/// the GPU. Unknown items and slots are skipped and listed in the result, never an error.
///
/// # Errors
/// [`ViewportError::Missing`] when the looks row or its character is not in the package; [`ViewportError::Load`]
/// when the descriptor or its animation does not read or does not fit the profile.
pub fn dress(
    resolver: &Resolver,
    profile: &RuntimeProfile,
    tables: &DressingTables,
    dressing: &Dressing,
) -> Result<Dressed, ViewportError> {
    let row = tables
        .looks
        .get(dressing.looks)
        .ok_or_else(|| ViewportError::Missing(format!("the looks table has no row {}", dressing.looks)))?;
    let character: AssetId = row
        .character
        .parse()
        .map_err(|error| ViewportError::Load(format!("looks row {}: {error}", dressing.looks)))?;
    let descriptor = read_descriptor(resolver, profile, &character)?;
    let animation = AnimationSource::load(resolver, profile, &descriptor).map_err(engine_error)?;
    let source = LookSource::Player {
        race_class_look: Some(row.id),
        appearance: Appearance {
            face: dressing.face,
            hair: dressing.hair,
        },
        form: None,
    };
    let outfit = tables
        .outfit(source, &dressing.equipment, &descriptor, &animation)
        .ok_or_else(|| ViewportError::Load(format!("looks row {} did not dress", dressing.looks)))?;
    let result = explain(
        tables,
        row,
        dressing,
        &descriptor,
        &outfit,
        &profile.profile,
        resolver,
    )?;
    let clip_slots = clip_slots(
        &profile.profile,
        Some(row.id),
        &read_clips(resolver, &descriptor)?,
    );
    Ok(Dressed {
        character,
        descriptor,
        animation,
        outfit,
        result,
        clip_slots,
    })
}

fn engine_error(error: Box<dyn std::error::Error + Send + Sync>) -> ViewportError {
    match error.downcast_ref::<PrerequisiteMissing>() {
        Some(_) => ViewportError::Missing(error.to_string()),
        None => ViewportError::Load(error.to_string()),
    }
}

/// Reads a character descriptor and checks its plug slots against the profile, as the engine's character loader
/// does.
fn read_descriptor(
    resolver: &Resolver,
    profile: &RuntimeProfile,
    id: &AssetId,
) -> Result<Character, ViewportError> {
    if resolver.get(id).is_none() {
        return Err(ViewportError::Missing(format!("{id} is not in the package")));
    }
    let bytes = read_kind(resolver, id, AssetKind::Character).map_err(engine_error)?;
    let descriptor =
        descriptor::parse(&bytes).map_err(|error| ViewportError::Load(format!("{id}: {error}")))?;
    let slots: Vec<&str> = profile
        .profile
        .list(PLUG_SLOTS)
        .unwrap_or_default()
        .iter()
        .filter_map(|slot| match slot {
            cs_profile::ProfileValue::Str(slot) => Some(slot.as_str()),
            _ => None,
        })
        .collect();
    if !slots.is_empty() {
        descriptor
            .check_plug_slots(&slots)
            .map_err(|error| ViewportError::Load(format!("{id}: {error}")))?;
    }
    Ok(descriptor)
}

/// The descriptor's clip table.
pub(crate) fn read_clips(resolver: &Resolver, descriptor: &Character) -> Result<ClipTable, ViewportError> {
    let id: AssetId = descriptor
        .clips
        .parse()
        .map_err(|error| ViewportError::Load(format!("{}: {error}", descriptor.clips)))?;
    let bytes = read_kind(resolver, &id, AssetKind::Animation).map_err(engine_error)?;
    cs_formats::character::clips::parse(&bytes).map_err(|error| ViewportError::Load(format!("{id}: {error}")))
}

/// What a dressing chose and why (ENG-165): each part, plug, effect plug and hand visual of the outfit, with its
/// asset ID and where it came from, and each slot left empty with the reason.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DressingResult {
    /// The looks row dressed.
    pub looks: u32,
    /// The character descriptor it names.
    pub character: Option<AssetId>,
    /// The parts drawn, in draw order (ITM-055).
    pub parts: Vec<ChosenPart>,
    /// The plugs attached, profile slots first (CHR-030).
    pub plugs: Vec<ChosenPlug>,
    /// The effect plugs started with the character (FXR-080): the looks row's, then the worn items'.
    pub effects: Vec<ChosenEffect>,
    /// The weapon visuals of each hand that holds a known item (FXR-085 glow, FXR-086 trail colour).
    pub visuals: Vec<ChosenVisual>,
    /// The hands of [`Self::visuals`] whose glow does not draw because an asset it needs cannot load, with why
    /// (FXR-085, Q-1877).
    pub unloadable_glows: Vec<UnloadableGlow>,
    /// The slots left empty, and the equipment entries that show nothing, with why.
    pub empty: Vec<EmptySlot>,
}

impl DressingResult {
    /// The part chosen for a part slot.
    pub fn part(&self, slot: &str) -> Option<&ChosenPart> {
        self.parts.iter().find(|part| part.slot == slot)
    }

    /// The plug chosen for a plug slot.
    pub fn plug(&self, slot: &str) -> Option<&ChosenPlug> {
        self.plugs.iter().find(|plug| plug.slot == slot)
    }
}

/// Where a chosen asset came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The character descriptor's own part or plug.
    Character,
    /// The looks row (its effect plug).
    Looks,
    /// The face pattern of the looks row with this face number (ITM-071).
    Face(u32),
    /// The hair pattern of the looks row with this hair number (ITM-073).
    Hair(u32),
    /// The item worn in an equipment slot.
    Item { slot: u8, item: u32 },
}

/// A part of the outfit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenPart {
    pub slot: String,
    pub asset: AssetId,
    pub origin: Origin,
    /// Whether the package has the asset; one it lacks draws the slot's default part instead, as `cs-client` does.
    pub in_package: bool,
}

/// A plug of the outfit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenPlug {
    pub slot: String,
    pub asset: AssetId,
    pub origin: Origin,
    /// The joint the looks row puts it on (ITM-075); `None` uses the plug's own joint.
    pub joint: Option<u32>,
    pub in_package: bool,
    /// The character it carries when it is a skeletal plug (CHR-035); `None` for any other plug, or one the package
    /// lacks or cannot read.
    pub skeletal: Option<SkeletalPlug>,
}

/// A skeletal plug's character and clip map (CHR-035): the whole animated character the plug carries on its joint,
/// and which of its clips each range of the wearer's clips plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkeletalPlug {
    /// The plug character (a character asset, CHR-001).
    pub character: AssetId,
    /// The plug's `clip_map`, in order.
    pub clip_map: Vec<ClipMapRow>,
}

impl SkeletalPlug {
    /// The skeletal plug `id` of the package, if it is one: `None` for a plug the package lacks, cannot read, or that
    /// draws a mesh or a cloak.
    pub fn read(resolver: &Resolver, id: &AssetId) -> Option<Self> {
        let bytes = read_kind(resolver, id, AssetKind::Plug).ok()?;
        let descriptor = plug::parse(&bytes).ok()?;
        Some(Self {
            character: descriptor.character?.parse().ok()?,
            clip_map: descriptor.clip_map,
        })
    }
}

/// An effect plug of the outfit (FXR-080).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenEffect {
    pub asset: AssetId,
    /// Whether the effect plug draws only while the character's weapon effects are on.
    pub gated: bool,
    pub origin: Origin,
}

/// A hand of the outfit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hand {
    Right,
    Left,
}

impl Hand {
    /// The plug slot the hand's item dresses.
    pub fn plug_slot(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Left => "left",
        }
    }
}

/// The weapon visuals a hand's item gives (FXR-085, FXR-086), from its item view, variant included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenVisual {
    pub hand: Hand,
    /// The plug the visuals apply to, when the hand has one.
    pub plug: Option<AssetId>,
    pub origin: Origin,
    /// The glow effect (FXR-085); it shows on a plug with an effect mesh.
    pub glow_effect: Option<u32>,
    /// The trail colour (FXR-086) as RGBA.
    pub trail_colour: Option<[u8; 4]>,
    /// The melee hit effect.
    pub hit_effect: Option<u32>,
}

/// A slot that shows nothing of what the dressing names, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptySlot {
    pub slot: SlotName,
    pub reason: EmptyReason,
}

/// An equipment slot (ITM-030) or a character part slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotName {
    Equipment(u8),
    Part(String),
}

/// Why a slot shows nothing of what the dressing names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmptyReason {
    /// The item number is not in the item tables (ITM-020): the item is skipped.
    UnknownItem { item: u32 },
    /// The equipment slot is not in `equipment_slots`: the item is skipped.
    UnknownSlot { item: u32 },
    /// The equipment list names the slot again later, and that item is worn.
    Superseded { item: u32 },
    /// The slot's role is not one the dressing draws (ITM-030).
    NotDrawn { item: u32 },
    /// The item has no model.
    NoModel { item: u32 },
    /// The package has no item look for the item's model on this body (ITM-070).
    NoLook { item: u32, model: u32, body: u16 },
    /// The item look gives no part (body and costume slots) or plug (hand and back slots) for the slot.
    NoAsset { item: u32 },
    /// A costume worn in another slot covers this slot (ITM-074).
    Covered { item: u32, by: Origin },
    /// A worn item's look hides the part slot (ITM-076); `item` is the item that gave the part, if one did.
    Hidden { item: Option<u32>, by: Origin },
    /// The part slot shows another part: the face or hair of the appearance, or a costume.
    Replaced { item: u32, by: Origin },
    /// The appearance number empties the part slot (ITM-071, ITM-073).
    Appearance { number: u32 },
}

/// A hand's glow that does not draw because an asset it needs is missing, unreadable or empty (FXR-085, Q-1877): the
/// plug draws without it, and the hand's trail colour and hit effect still apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnloadableGlow {
    pub hand: Hand,
    /// The glow effect ID, as [`ChosenVisual::glow_effect`] lists it.
    pub glow_effect: u32,
    /// The asset that cannot load: the plug's effect mesh, the glow descriptor or one of the glow's bundles.
    pub asset: String,
    /// Why it cannot load.
    pub reason: String,
}

/// One worn item as the dresser sees it.
struct Worn<'a> {
    slot: &'a EquipmentSlot,
    number: u32,
    item: ItemView<'a>,
    look: Option<ItemLookRow<'a>>,
}

impl Worn<'_> {
    fn origin(&self) -> Origin {
        Origin::Item {
            slot: self.slot.id,
            item: self.number,
        }
    }

    fn plug_slot(&self) -> Option<&'static str> {
        match self.slot.role {
            SlotRole::RightHand => Some("right"),
            SlotRole::LeftHand => Some("left"),
            SlotRole::Back => Some("back"),
            _ => None,
        }
    }
}

/// Explains `outfit`, which cs-world's dresser gave for `dressing` (see [`DressingTables::outfit`]).
fn explain(
    tables: &DressingTables,
    row: LooksRow<'_>,
    dressing: &Dressing,
    descriptor: &Character,
    outfit: &Outfit,
    profile: &Profile,
    resolver: &Resolver,
) -> Result<DressingResult, ViewportError> {
    let items = &tables.items;
    let asset = |id: &str| -> Result<(AssetId, bool), ViewportError> {
        let parsed: AssetId = id
            .parse()
            .map_err(|error| ViewportError::Load(format!("{id}: {error}")))?;
        let present = resolver.get(&parsed).is_some();
        Ok((parsed, present))
    };
    let mut empty = Vec::new();

    // The equipment as the dresser reads it: one item per slot, the later one when a slot is named twice.
    let worn_numbers: BTreeMap<u8, u32> = dressing.equipment.iter().copied().collect();
    for (index, &(slot, item)) in dressing.equipment.iter().enumerate() {
        let reason = if items.slots().get(slot).is_none() {
            Some(EmptyReason::UnknownSlot { item })
        } else if dressing
            .equipment
            .iter()
            .skip(index + 1)
            .any(|&(later, _)| later == slot)
        {
            Some(EmptyReason::Superseded { item })
        } else if items.resolve(item).is_none() {
            Some(EmptyReason::UnknownItem { item })
        } else {
            None
        };
        if let Some(reason) = reason {
            empty.push(EmptySlot {
                slot: SlotName::Equipment(slot),
                reason,
            });
        }
    }
    let worn: Vec<Worn<'_>> = items
        .slots()
        .iter()
        .filter_map(|slot| {
            let number = *worn_numbers.get(&slot.id)?;
            let item = items.resolve(number)?;
            let look = item.model().and_then(|model| items.item_look(model, row.body));
            Some(Worn {
                slot,
                number,
                item,
                look,
            })
        })
        .collect();
    let costumes: Vec<&Worn<'_>> = worn
        .iter()
        .filter(|worn| worn.slot.role == SlotRole::Costume)
        .collect();
    let covering = |slot: u8| {
        costumes
            .iter()
            .find(|costume| costume.slot.covers.contains(&slot))
            .map(|costume| costume.origin())
    };
    let visible = || worn.iter().filter(|worn| covering(worn.slot.id).is_none());
    let hiding = |part_slot: &str| {
        visible()
            .rev()
            .find(|worn| {
                worn.look
                    .is_some_and(|look| look.hides.iter().any(|hidden| hidden == part_slot))
            })
            .map(Worn::origin)
    };
    let face_slot = profile.str(FACE_SLOT).unwrap_or(DEFAULT_FACE_SLOT);
    let hair_slot = profile.str(HAIR_SLOT).unwrap_or(DEFAULT_HAIR_SLOT);

    // Parts, in draw order, each from the item that gave it, the appearance or the descriptor.
    let mut parts = Vec::new();
    for (slot, id) in parts_in_draw_order(&outfit.parts, profile) {
        let costume = costumes.iter().rev().find(|costume| {
            covering(costume.slot.id).is_none()
                && costume.slot.part_slot.as_deref() == Some(slot)
                && costume.look.and_then(|look| look.part) == Some(id)
        });
        let own = descriptor.parts.get(slot).map(String::as_str);
        let appearance = outfit.default_parts.get(slot).map(String::as_str) == Some(id) && own != Some(id);
        let origin = if let Some(part) = outfit.worn_parts.get(slot) {
            Origin::Item {
                slot: part.slot,
                item: worn_numbers.get(&part.slot).copied().unwrap_or_default(),
            }
        } else if let Some(costume) = costume {
            costume.origin()
        } else if appearance
            && slot == face_slot
            && let Some(face) = dressing.face
        {
            Origin::Face(face)
        } else if appearance
            && slot == hair_slot
            && let Some(hair) = dressing.hair
        {
            Origin::Hair(hair)
        } else {
            Origin::Character
        };
        let (asset, in_package) = asset(id)?;
        parts.push(ChosenPart {
            slot: slot.to_owned(),
            asset,
            origin,
            in_package,
        });
    }
    // Part slots the descriptor or the appearance fill that the outfit leaves empty.
    let filled: BTreeSet<&str> = descriptor
        .parts
        .keys()
        .chain(outfit.default_parts.keys())
        .map(String::as_str)
        .collect();
    for slot in filled
        .into_iter()
        .filter(|slot| !outfit.parts.contains_key(*slot))
    {
        let number = if slot == face_slot {
            dressing.face
        } else {
            dressing.hair
        };
        let reason = match hiding(slot) {
            Some(by) => EmptyReason::Hidden {
                item: visible()
                    .find(|worn| worn.slot.part_slot.as_deref() == Some(slot) && worn.look.is_some())
                    .map(|worn| worn.number),
                by,
            },
            None => match number.filter(|_| slot == face_slot || slot == hair_slot) {
                Some(number) => EmptyReason::Appearance { number },
                None => continue,
            },
        };
        empty.push(EmptySlot {
            slot: SlotName::Part(slot.to_owned()),
            reason,
        });
    }

    // Plugs: the profile's slots first, then the others in name order, as the character attaches them.
    let profile_slots: Vec<&str> = profile
        .list(PLUG_SLOTS)
        .unwrap_or_default()
        .iter()
        .filter_map(|slot| match slot {
            cs_profile::ProfileValue::Str(slot) => Some(slot.as_str()),
            _ => None,
        })
        .collect();
    let mut plug_order: Vec<&str> = profile_slots
        .iter()
        .copied()
        .filter(|slot| outfit.plugs.contains_key(*slot))
        .collect();
    plug_order.extend(
        outfit
            .plugs
            .keys()
            .map(String::as_str)
            .filter(|slot| !profile_slots.contains(slot)),
    );
    let mut plugs = Vec::new();
    for slot in plug_order {
        let Some(plug) = outfit.plugs.get(slot) else {
            continue;
        };
        let origin = visible()
            .rev()
            .find(|worn| {
                worn.plug_slot() == Some(slot)
                    && worn.look.and_then(|look| look.plug) == Some(plug.asset.as_str())
            })
            .map_or(Origin::Character, Worn::origin);
        let (asset, in_package) = asset(&plug.asset)?;
        let skeletal = in_package.then(|| SkeletalPlug::read(resolver, &asset)).flatten();
        plugs.push(ChosenPlug {
            slot: slot.to_owned(),
            asset,
            origin,
            joint: plug.joint.as_ref().and_then(|joint| match joint {
                JointRef::Index(index) => Some(*index),
                JointRef::Name(_) => None,
            }),
            in_package,
            skeletal,
        });
    }

    // Effect plugs: the looks row's, then each worn item's in slot order, as the dresser lists them (the left-hand
    // plug in a slot that is or covers the left hand, ITM-081).
    let mut origins = row.effect_plug.map(|_| Origin::Looks).into_iter().chain(
        worn.iter()
            .filter(|worn| {
                OutfitEffectPlug::worn(worn.item, items.slots().holds_left_hand(worn.slot)).is_some()
            })
            .map(Worn::origin),
    );
    let mut effects = Vec::new();
    for effect in &outfit.effect_plugs {
        let (asset, _) = asset(&effect.asset)?;
        effects.push(ChosenEffect {
            asset,
            gated: effect.gated,
            origin: origins.next().unwrap_or(Origin::Looks),
        });
    }

    // Hand visuals: the last item worn in each hand's role, as the dresser takes it.
    let mut visuals = Vec::new();
    for (hand, outfit_hand, role) in [
        (Hand::Right, &outfit.right, SlotRole::RightHand),
        (Hand::Left, &outfit.left, SlotRole::LeftHand),
    ] {
        let Some(worn) = worn.iter().rev().find(|worn| worn.slot.role == role) else {
            continue;
        };
        let plug = match outfit.plugs.get(hand.plug_slot()) {
            Some(plug) => Some(asset(&plug.asset)?.0),
            None => None,
        };
        visuals.push(ChosenVisual {
            hand,
            plug,
            origin: worn.origin(),
            glow_effect: outfit_hand.visuals.glow_effect.map(u32::from),
            trail_colour: outfit_hand.visuals.trail_colour,
            hit_effect: outfit_hand.visuals.hit_effect.map(u32::from),
        });
    }

    // FXR-085 (Q-1877): the hand glows that cannot load, with why, found as the character's load finds them.
    let unloadable_glows = visuals
        .iter()
        .filter_map(|visual| {
            let plug = outfit.plugs.get(visual.hand.plug_slot())?;
            let (glow_effect, failure) = glow_failure(resolver, profile, plug)?;
            Some(UnloadableGlow {
                hand: visual.hand,
                glow_effect,
                asset: failure.asset,
                reason: failure.reason,
            })
        })
        .collect();

    // Worn items that show no part or plug, and why.
    for worn in &worn {
        let item = worn.number;
        let reason = if let Some(by) = covering(worn.slot.id) {
            Some(EmptyReason::Covered { item, by })
        } else if matches!(worn.slot.role, SlotRole::Other) {
            Some(EmptyReason::NotDrawn { item })
        } else if let Some(model) = worn.item.model() {
            match worn.look {
                None => Some(EmptyReason::NoLook {
                    item,
                    model,
                    body: row.body,
                }),
                Some(look) => match worn.slot.role {
                    SlotRole::Body | SlotRole::Costume => match (look.part, worn.slot.part_slot.as_deref()) {
                        (Some(part), Some(part_slot)) => match outfit.parts.get(part_slot) {
                            Some(shown) if shown == part => None,
                            Some(_) => {
                                let by = parts
                                    .iter()
                                    .find(|chosen| chosen.slot == part_slot)
                                    .map_or(Origin::Character, |chosen| chosen.origin);
                                Some(EmptyReason::Replaced { item, by })
                            }
                            None => Some(EmptyReason::Hidden {
                                item: Some(item),
                                by: hiding(part_slot).unwrap_or(Origin::Character),
                            }),
                        },
                        _ => Some(EmptyReason::NoAsset { item }),
                    },
                    _ => look.plug.is_none().then_some(EmptyReason::NoAsset { item }),
                },
            }
        } else {
            Some(EmptyReason::NoModel { item })
        };
        if let Some(reason) = reason {
            empty.push(EmptySlot {
                slot: SlotName::Equipment(worn.slot.id),
                reason,
            });
        }
    }

    Ok(DressingResult {
        looks: row.id,
        character: row.character.parse().ok(),
        parts,
        plugs,
        effects,
        visuals,
        unloadable_glows,
        empty,
    })
}

/// The glow a hand plug draws (FXR-085: the plug's glow ID, on its effect mesh) and why it cannot load, when it cannot:
/// the effect mesh, the glow descriptor its effect row names, or the glow's skin or tail bundle is missing, unreadable
/// or empty (Q-1877). The same reads as the engine's character load and world effects, without the GPU. `None` for a
/// plug that draws no glow, or whose own descriptor does not read.
fn glow_failure(resolver: &Resolver, profile: &Profile, plug: &OutfitPlug) -> Option<(u32, GlowFailure)> {
    let id: AssetId = plug.asset.parse().ok()?;
    let descriptor = plug::parse(&read_kind(resolver, &id, AssetKind::Plug).ok()?).ok()?;
    let glow_effect = plug.glow_effect(&descriptor)?;
    let effect = descriptor.effect_mesh.as_deref()?;
    let failed = |failure| Some((glow_effect.get(), failure));
    if let Err(failure) = read_glow_mesh(effect, |effect| {
        read_kind(resolver, &effect.parse()?, AssetKind::Mesh)
    }) {
        return failed(failure);
    }
    let source = ReleaseProfile(resolver);
    let table = EffectTable::open_from(profile.tables(), &source).ok()?;
    let Some(asset) = table.get(glow_effect.get()).and_then(|row| row.effect) else {
        let row = format!("effect row {glow_effect}");
        return failed(GlowFailure::new(row, "the effect table names no asset for it"));
    };
    let glow = match read_asset(&source, asset) {
        Ok(EffectAsset::Glow(glow)) => glow,
        Ok(EffectAsset::Bundle(_)) => return failed(GlowFailure::new(asset, "not a glow descriptor")),
        Err(error) => return failed(GlowFailure::new(asset, error)),
    };
    glow_bundles(asset, &glow, |name| match read_asset(&source, name)? {
        EffectAsset::Bundle(bundle) => Ok(bundle),
        EffectAsset::Glow(_) => Err(format!("{name} is a glow descriptor, not an effect bundle").into()),
    })
    .err()
    .and_then(failed)
}

#[cfg(test)]
mod effect_tests;

/// A clip slot of a body (ENG-165): a clip `cs-client` can ask the character for, by the name the host picks it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSlot {
    /// The name the host picks the slot by: `{action}_{weapon}_{n}` for the n-th clip of a player animation
    /// binding (ENT-050), else the clip's own name in the clip table.
    pub name: String,
    /// The clip-table index the slot plays.
    pub clip: usize,
    /// The binding's action, weapon and position, for a slot from the profile's animation bindings.
    pub binding: Option<(String, String, usize)>,
}

/// The clip slots of a player body whose clip table is `clips` (ENG-165): first the clips the profile's player
/// animation bindings name for it (the rows for its looks row `looks`, then the rows for every body, as `cs-client`
/// looks them up, ENT-050 to ENT-056), named `{action}_{weapon}_{n}`; then every clip of the table by its own name,
/// which `cs-client` finds by name when no binding names one. A clip a binding names that the table lacks is left
/// out; a name already listed is listed once.
pub fn clip_slots(profile: &Profile, looks: Option<u32>, clips: &ClipTable) -> Vec<ClipSlot> {
    let rows = profile.animation_bindings();
    let player = rows
        .iter()
        .filter(|row| row.kind.contains(&AnimationKind::Player));
    let specific = player.clone().filter(|row| {
        row.looks
            .as_ref()
            .is_some_and(|ids| looks.is_some_and(|id| ids.contains(&id)))
    });
    let general = player.filter(|row| row.looks.is_none());
    let mut names = BTreeSet::new();
    let mut slots = Vec::new();
    for row in specific.chain(general) {
        for (position, reference) in row.clips.iter().enumerate() {
            let clip = match reference {
                ClipReference::Index(index) => {
                    Some(usize::from(*index)).filter(|&index| clips.get(index).is_some())
                }
                ClipReference::Name(name) => clips.index_of(name),
            };
            let name = format!("{}_{}_{position}", row.action, row.weapon);
            if let Some(clip) = clip
                && names.insert(name.clone())
            {
                slots.push(ClipSlot {
                    name,
                    clip,
                    binding: Some((row.action.clone(), row.weapon.clone(), position)),
                });
            }
        }
    }
    for (index, clip) in clips.clips().iter().enumerate() {
        if names.insert(clip.name.clone()) {
            slots.push(ClipSlot {
                name: clip.name.clone(),
                clip: index,
                binding: None,
            });
        }
    }
    slots
}

#[cfg(test)]
mod tests {
    use cs_formats::character::Clip;
    use cs_profile::MemorySource;
    use cs_profile::engine::{engine_tables, entities::BINDINGS_FILE, profile_schema};

    use super::*;

    const BINDINGS: &str = r#"
[[binding]]
kind = ['player']
action = 'attack'
weapon = 'dagger'
clips = [1, 'swing_b', 'no_such_clip']

[[binding]]
kind = ['player']
looks = [7]
action = 'idle'
clips = ['stand_b']

[[binding]]
kind = ['player', 'npc']
action = 'idle'
clips = [0]

[[binding]]
kind = ['monster']
action = 'talk'
clips = [0]

[[binding]]
kind = ['player']
looks = [8]
action = 'emote'
clips = [2]
"#;

    fn profile() -> Profile {
        let source = MemorySource::new()
            .with(
                cs_profile::MANIFEST_ID,
                "name = 'clip-slots'\nversion = '0.1.0'\nprofile_api = '1.0'\n[parts]\nvalues = ['entities']\n",
            )
            .with(
                cs_profile::value_file("entities"),
                "weapon_kinds = [{ name = 'dagger', right = [1] }]\n",
            )
            .with(BINDINGS_FILE, BINDINGS)
            .with_deferred_references();
        Profile::load(&source, &profile_schema().unwrap(), &engine_tables().unwrap()).unwrap()
    }

    /// [`crate::fixtures::dressed`] built by `build`, opened, and dressed with its T-ENG-18 dressing.
    fn dress_package(build: fn(&std::path::Path) -> Result<(), Box<dyn std::error::Error>>) -> Dressed {
        let folder = tempfile::tempdir().unwrap();
        build(folder.path()).unwrap();
        let opened = crate::package::open_folder(folder.path(), cs_pack_core::Limits::default()).unwrap();
        let profile = RuntimeProfile::load(&opened.resolver, &[]).unwrap();
        let tables = DressingTables::open(&opened.resolver, &profile).unwrap();
        dress(
            &opened.resolver,
            &profile,
            &tables,
            &crate::fixtures::dressing(None),
        )
        .unwrap()
    }

    fn listed(dressed: &Dressed) -> (Option<u32>, Option<[u8; 4]>, Option<u32>) {
        let [visual] = dressed.result.visuals.as_slice() else {
            panic!("one hand holds an item: {:#?}", dressed.result.visuals);
        };
        assert_eq!(visual.hand, Hand::Right);
        (visual.glow_effect, visual.trail_colour, visual.hit_effect)
    }

    // ITM-080, FXR-086, ENG-165: a package whose profile scripts `weapon_visuals` dresses the hand with the rule's
    // result, and the dresser lists it: the glaive's variant has upgrade 5, so its glow is 45, its trail colour
    // [1, 2, 3, 5] and its hit effect its number less 1000, where its columns give glow 2, the variant's trail colour
    // and no hit effect. Without the rule the columns are listed, as before.
    #[test]
    fn itm_080_the_dresser_lists_the_scripted_weapon_visuals() {
        use crate::fixtures::{GLOWING_GLAIVE, VARIANT_TRAIL, dressed, scripted};
        let plain = dress_package(dressed);
        assert_eq!(listed(&plain), (Some(2), Some(VARIANT_TRAIL), None));

        let dressed = dress_package(scripted);
        let rule = (Some(45), Some([1, 2, 3, 5]), Some(GLOWING_GLAIVE - 1000));
        assert_eq!(
            listed(&dressed),
            rule,
            "the dresser does not list the rule's visuals"
        );
        let hand = dressed.outfit.right.visuals;
        assert_eq!(
            (
                hand.glow_effect.map(u32::from),
                hand.trail_colour,
                hand.hit_effect.map(u32::from)
            ),
            rule,
            "the outfit's hand does not carry the rule's visuals"
        );
        assert_eq!(dressed.outfit.plugs["right"].visuals, hand);
    }

    fn names(slots: &[ClipSlot]) -> Vec<(&str, usize)> {
        slots.iter().map(|slot| (slot.name.as_str(), slot.clip)).collect()
    }

    // ENG-165: a body's clip slots are the clips the player animation bindings name for it, its looks row's rows
    // before the rows for every body (as `cs-client` looks them up), named by action, weapon and position, then every
    // clip of its table by its own name. A clip the table lacks, another kind's row and another looks row's are left
    // out; a name is listed once.
    #[test]
    fn eng_165_clip_slots_are_the_player_bindings_then_the_clip_names() {
        let clips = ClipTable::new(vec![
            Clip::new("idle", 0.0, 30.0),
            Clip::new("swing", 30.0, 60.0),
            Clip::new("swing_b", 60.0, 90.0),
            Clip::new("stand_b", 90.0, 120.0),
        ])
        .unwrap();
        let profile = profile();
        assert_eq!(
            names(&clip_slots(&profile, Some(7), &clips)),
            [
                ("idle_none_0", 3),
                ("attack_dagger_0", 1),
                ("attack_dagger_1", 2),
                ("idle", 0),
                ("swing", 1),
                ("swing_b", 2),
                ("stand_b", 3),
            ]
        );
        let slots = clip_slots(&profile, None, &clips);
        assert_eq!(
            names(&slots),
            [
                ("attack_dagger_0", 1),
                ("attack_dagger_1", 2),
                ("idle_none_0", 0),
                ("idle", 0),
                ("swing", 1),
                ("swing_b", 2),
                ("stand_b", 3),
            ]
        );
        assert_eq!(
            slots[1].binding,
            Some(("attack".to_owned(), "dagger".to_owned(), 1))
        );
        assert_eq!(slots[3].binding, None);
    }
}
