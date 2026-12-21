//! The release reads of a character's parts and plugs, apart from building them (ENG-041, ENG-042).
//!
//! A live entity's outfit is read and parsed whole in its pool task ([`PieceReads::outfit`]): every part and plug it
//! may draw, its slots' default pieces included (ENT-092), so that the frame thread builds it, and rebuilds it after a
//! fallback, from memory alone. Synchronous loads read the same way in place. A UI preview of a dressed character
//! reads its descriptor, animation and outfit the same way on a pool task ([`OutfitReader`]) and builds it from the
//! [`OutfitReads`] on the frame thread ([`super::Character::build_outfit`]).

use std::{collections::HashMap, sync::Arc};

use cs_formats::character::descriptor;
use cs_formats::character::part::{self, PartData};
use cs_formats::character::plug::{self as format_plug, Plug};
use cs_formats::mesh::MeshAsset;
use cs_pack_core::{AssetId, AssetKind, Resolver};
use cs_world::animation::SpeedLimits;
use cs_world::character_runtime::skeletal;
use cs_world::effects::glow::GlowMesh;
use cs_world::items::outfit::{Outfit, OutfitPlug};

use super::{AnimationSource, Character, GlowFailure, PartAsset, descriptor_plug, read_glow_mesh};
use crate::assets::{Assets, PartRead, ReleaseReader, Result, RuntimeProfile, read_kind};

/// What a dressed character is read through off the frame thread (ENG-041, ENG-042): made on the frame thread from
/// its [`Assets`], then moved to a pool task, which reads the character's descriptor, its animation and every part and
/// plug its outfit may draw. The frame thread then builds it from memory ([`Character::build_outfit`]).
#[derive(Debug, Clone)]
pub struct OutfitReader {
    reader: ReleaseReader,
    profile: RuntimeProfile,
}

impl OutfitReader {
    /// The release, its largest asset (PKG-073) and its parts still alive (ENG-062), and the profile, of `assets`.
    pub fn new(assets: &Assets) -> Self {
        Self {
            reader: assets.reader(),
            profile: assets.profile.clone(),
        }
    }

    /// The release it reads.
    pub fn resolver(&self) -> &Arc<Resolver> {
        self.reader.resolver()
    }

    /// The profile it reads with.
    pub fn profile(&self) -> &RuntimeProfile {
        &self.profile
    }

    /// The character descriptor `id`, its plug slots checked against the profile ([`Character::read_descriptor`]).
    pub fn descriptor(&self, id: &AssetId) -> Result<descriptor::Character> {
        Character::read_descriptor_from(self.resolver(), &self.profile, id)
    }

    /// The skeleton, timeline and clips of `descriptor` ([`AnimationSource::load`]).
    pub fn animation(&self, descriptor: &descriptor::Character) -> Result<AnimationSource> {
        AnimationSource::load(self.resolver(), &self.profile, descriptor)
    }

    /// Reads and parses every part and plug a character of `descriptor` wearing `outfit` may draw: the outfit's pieces
    /// and its slots' defaults (ENT-092), its collision part, and each plug's mesh, cloak grid, glow mesh and skeletal
    /// plug character ([`PieceReads::outfit`]). A piece that cannot be read keeps its failure for the build.
    pub fn outfit(&self, descriptor: &descriptor::Character, outfit: &Outfit) -> OutfitReads {
        OutfitReads(Arc::new(PieceReads::outfit(
            self.reader.clone(),
            self.profile.speed,
            descriptor,
            Some(outfit),
        )))
    }

    /// Reads and parses the parts `ids` alone, for a part changed on a built character ([`Character::set_part`]).
    pub fn parts<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> OutfitReads {
        let source = PieceReads::in_place(self.reader.clone(), self.profile.speed);
        let mut reads = PieceReads::default();
        for id in ids {
            reads.read_part(&source, id);
        }
        OutfitReads(Arc::new(reads))
    }
}

/// The parts and plugs of a dressed character as an [`OutfitReader`] read them, which the frame thread builds it from
/// without reading the release (ENG-041). A piece that was not read fails its build.
#[derive(Debug, Clone)]
pub struct OutfitReads(pub(super) Arc<PieceReads>);

impl OutfitReads {
    /// These reads and `more`'s together, `more`'s pieces taking the place of these ones' of the same ID: a built
    /// character's reads with those of a part changed since ([`Character::set_part`]).
    pub fn with(&self, more: &Self) -> Self {
        let mut reads = PieceReads::clone(&self.0);
        let more = &*more.0;
        reads
            .parts
            .extend(more.parts.iter().map(|(id, part)| (id.clone(), part.clone())));
        reads
            .plugs
            .extend(more.plugs.iter().map(|(id, plug)| (id.clone(), plug.clone())));
        reads
            .meshes
            .extend(more.meshes.iter().map(|(id, mesh)| (id.clone(), mesh.clone())));
        reads
            .glows
            .extend(more.glows.iter().map(|(id, glow)| (id.clone(), glow.clone())));
        reads.characters.extend(
            more.characters
                .iter()
                .map(|(id, character)| (id.clone(), character.clone())),
        );
        Self(Arc::new(reads))
    }
}

/// A read and parsed asset, or the reason it could not be read or parsed.
type Shared<T> = std::result::Result<Arc<T>, String>;

/// A part as read: alive already, or its parsed data.
pub(super) type ReadPart = PartRead<PartAsset, Arc<PartData>>;

/// A skeletal plug's character (CHR-035) as read: its descriptor and its skeleton, timeline and clips.
#[derive(Debug)]
pub(super) struct PlugCharacter {
    pub descriptor: descriptor::Character,
    pub source: Arc<AnimationSource>,
}

/// What reads the release when a piece was not read beforehand.
#[derive(Debug, Clone)]
struct Source {
    reader: ReleaseReader,
    speed: SpeedLimits,
}

/// The parts, plug descriptors, plug and cloak grid meshes, glow meshes and skeletal plug characters a character
/// build uses, read and parsed, by asset ID. Reads made beforehand ([`Self::outfit`]) are only looked up, and one
/// missing fails its piece; reads in place ([`Self::in_place`]) read each piece when the build asks for it.
#[derive(Debug, Default, Clone)]
pub(in crate::scene) struct PieceReads {
    source: Option<Source>,
    parts: HashMap<AssetId, ReadPart>,
    plugs: HashMap<String, Shared<Plug>>,
    meshes: HashMap<String, Shared<MeshAsset>>,
    glows: HashMap<String, std::result::Result<GlowMesh, GlowFailure>>,
    characters: HashMap<AssetId, Shared<PlugCharacter>>,
}

impl PieceReads {
    /// Reads that read each piece when the build asks for it, on the calling thread (loading contexts, tools).
    pub(in crate::scene) fn in_place(reader: ReleaseReader, speed: SpeedLimits) -> Self {
        Self {
            source: Some(Source { reader, speed }),
            ..Self::default()
        }
    }

    /// Reads every part and plug a character of `descriptor` wearing `outfit` may draw (ENG-042): the outfit's
    /// pieces and its slots' defaults (ENT-092), or the descriptor's own with no outfit, its collision part, and
    /// each plug's descriptor, mesh or cloak grid, glow mesh (FXR-085: a glowing hand's only) and skeletal plug
    /// character with its parts (CHR-035). A piece that cannot be read keeps its failure for the build.
    pub(in crate::scene) fn outfit(
        reader: ReleaseReader,
        speed: SpeedLimits,
        descriptor: &descriptor::Character,
        outfit: Option<&Outfit>,
    ) -> Self {
        let source = Self::in_place(reader, speed);
        let mut reads = Self::default();
        let parts: Vec<&String> = match outfit {
            Some(outfit) => outfit
                .parts
                .values()
                .chain(outfit.default_parts.values())
                .collect(),
            None => descriptor.parts.values().collect(),
        };
        for id in parts.into_iter().chain(&descriptor.collision) {
            reads.read_part(&source, id);
        }
        let plugs: Vec<OutfitPlug> = match outfit {
            Some(outfit) => outfit
                .plugs
                .values()
                .chain(outfit.default_plugs.values())
                .cloned()
                .collect(),
            None => descriptor.plugs.values().map(descriptor_plug).collect(),
        };
        for entry in &plugs {
            reads.read_plug(&source, entry);
        }
        reads
    }

    fn read_part(&mut self, source: &Self, id: &str) {
        // An ID that does not parse fails at the build, where it is parsed again.
        if let Ok(id) = id.parse::<AssetId>()
            && !self.parts.contains_key(&id)
            && let Ok(part) = source.part(&id)
        {
            self.parts.insert(id, part);
        }
    }

    fn read_plug(&mut self, source: &Self, entry: &OutfitPlug) {
        let plug = self
            .plugs
            .entry(entry.asset.clone())
            .or_insert_with(|| source.plug(&entry.asset).map_err(|error| error.to_string()))
            .clone();
        let Ok(plug) = plug else { return };
        if let Some(effect) = &plug.effect_mesh
            && entry.glow_effect(&plug).is_some()
        {
            self.glows
                .entry(effect.clone())
                .or_insert_with(|| source.glow(effect));
        }
        let mut mesh = |id: &str| {
            self.meshes
                .entry(id.to_owned())
                .or_insert_with(|| source.mesh(id).map_err(|error| error.to_string()));
        };
        if let Some(cloak) = &plug.cloak {
            mesh(&cloak.grid);
        } else if plug.is_skeletal() {
            let Some(Ok(id)) = plug.character.as_deref().map(str::parse::<AssetId>) else {
                return;
            };
            let character = self
                .characters
                .entry(id.clone())
                .or_insert_with(|| source.character(&id).map_err(|error| error.to_string()))
                .clone();
            if let Ok(character) = character {
                for (_, part) in skeletal::inner_parts(&character.descriptor) {
                    self.read_part(source, part);
                }
            }
        } else if let Some(id) = plug.mesh.as_deref() {
            mesh(id);
        }
    }

    fn source(&self, id: &dyn std::fmt::Display) -> Result<&Source> {
        self.source
            .as_ref()
            .ok_or_else(|| format!("internal: {id} was not read before the character was built").into())
    }

    fn looked_up<T>(found: Option<&Shared<T>>) -> Option<Result<Arc<T>>> {
        found.map(|found| found.clone().map_err(Into::into))
    }

    /// The part `id`: alive already, or its parsed data (CHR-020).
    pub(super) fn part(&self, id: &AssetId) -> Result<ReadPart> {
        if let Some(part) = self.parts.get(id) {
            return Ok(part.clone());
        }
        let source = self.source(id)?;
        Ok(source.reader.part(id, |bytes| Ok(Arc::new(part::read(&bytes)?))))
    }

    /// The plug descriptor `id` (CHR-030).
    pub(super) fn plug(&self, id: &str) -> Result<Arc<Plug>> {
        if let Some(plug) = Self::looked_up(self.plugs.get(id)) {
            return plug;
        }
        let bytes = self.source(&id)?.reader.read(id, AssetKind::Plug)?;
        Ok(Arc::new(format_plug::parse(&bytes)?))
    }

    /// The mesh `id` of a plug or cloak grid.
    pub(super) fn mesh(&self, id: &str) -> Result<Arc<MeshAsset>> {
        if let Some(mesh) = Self::looked_up(self.meshes.get(id)) {
            return mesh;
        }
        let bytes = self.source(&id)?.reader.read(id, AssetKind::Mesh)?;
        Ok(Arc::new(MeshAsset::from_slice(&bytes)?))
    }

    /// A glowing hand's effect mesh `effect` (FXR-085).
    pub(super) fn glow(&self, effect: &str) -> std::result::Result<GlowMesh, GlowFailure> {
        if let Some(glow) = self.glows.get(effect) {
            return glow.clone();
        }
        let source = self
            .source(&effect)
            .map_err(|error| GlowFailure::new(effect, error))?;
        read_glow_mesh(effect, |effect| source.reader.read(effect, AssetKind::Mesh))
    }

    /// The skeletal plug character `id` (CHR-035). Its own plugs are never drawn, so its plug slots are not checked
    /// against the profile.
    pub(super) fn character(&self, id: &AssetId) -> Result<Arc<PlugCharacter>> {
        if let Some(character) = Self::looked_up(self.characters.get(id)) {
            return character;
        }
        let source = self.source(id)?;
        let resolver = source.reader.resolver();
        let descriptor = descriptor::parse(&read_kind(resolver, id, AssetKind::Character)?)?;
        let animation = AnimationSource::load_plug_character(resolver, source.speed, &descriptor)?;
        Ok(Arc::new(PlugCharacter {
            descriptor,
            source: Arc::new(animation),
        }))
    }
}
