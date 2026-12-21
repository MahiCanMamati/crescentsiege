//! A UI preview's character read off the frame thread and built from memory (ENG-041, ENG-042).

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use cs_pack_core::{AssetId, Limits};
use cs_platform::config::{Player as SettingsPlayer, Registry};
use cs_render::{
    GpuDevice,
    settings::{RenderSettings, config_keys},
};
use cs_world::items::outfit::Outfit;
use cs_world::looks::{Appearance, LookSource, LooksTable};

use super::{AnimationSource, Character, OutfitReader, OutfitReads, Textures};
use crate::assets::{Assets, ReleaseProfile, RuntimeProfile, read_log, supported_formats};

const PLAYER: &str = "looks/1.cschr";

/// Synthetic assets with the looks fixture, on a headless device.
fn assets() -> (tempfile::TempDir, Assets) {
    let folder = tempfile::tempdir().unwrap();
    cs_testdata::generate_with_looks(folder.path()).unwrap();
    let resolver = Arc::new(
        cs_pack::load_folder(folder.path(), None, &Limits::default(), &supported_formats()).unwrap(),
    );
    let profile = RuntimeProfile::load(&resolver, &[]).unwrap();
    let config = Registry::<SettingsPlayer>::new(config_keys())
        .unwrap()
        .load_with_env(Default::default(), &Default::default(), &[])
        .unwrap();
    let settings = RenderSettings::from_config(&config).unwrap();
    let assets = Assets::new(GpuDevice::headless().unwrap(), resolver, profile, &settings).unwrap();
    (folder, assets)
}

/// What a preview's pool task reads for the synthetic player with face and hair 7: its descriptor, animation and
/// outfit, and every piece the outfit may draw.
struct Read {
    descriptor: cs_formats::character::descriptor::Character,
    animation: Arc<AnimationSource>,
    outfit: Outfit,
    reads: OutfitReads,
}

fn read(reader: &OutfitReader) -> Read {
    let id: AssetId = PLAYER.parse().unwrap();
    let descriptor = reader.descriptor(&id).unwrap();
    let animation = reader.animation(&descriptor).unwrap();
    let profile = reader.profile();
    let source = ReleaseProfile(reader.resolver());
    let looks = LooksTable::open_from(profile.profile.tables(), &source).unwrap();
    let items = profile.client_items(&source).unwrap();
    let player = LookSource::Player {
        race_class_look: Some(1),
        appearance: Appearance {
            face: Some(7),
            hair: Some(7),
        },
        form: None,
    };
    let outfit = looks
        .dress(&items, player, &[], &descriptor, animation.skeleton())
        .unwrap();
    let reads = reader.outfit(&descriptor, &outfit);
    Read {
        descriptor,
        animation: Arc::new(animation),
        outfit,
        reads,
    }
}

fn build(assets: &mut Assets, read: &Read, failed: &BTreeSet<String>) -> crate::assets::Result<Character> {
    Character::build_outfit(
        assets,
        &PLAYER.parse().unwrap(),
        read.descriptor.clone(),
        Arc::clone(&read.animation),
        read.outfit.clone(),
        &read.reads,
        failed,
    )
}

fn part(character: &Character, slot: &str) -> Option<String> {
    character
        .part_slots()
        .find(|(name, _)| *name == slot)
        .and_then(|(_, id)| Some(id?.as_str().to_owned()))
}

/// ENG-041, ENG-042: a preview's character is read on another thread (its descriptor, animation, parts and plugs) and
/// built on the calling thread from memory: the build reads nothing from the release and waits for no texture, which
/// is still loading when it returns. Once the textures are uploaded, every piece is ready and none failed.
#[test]
fn eng_041_a_preview_character_read_on_a_worker_is_built_without_reading_or_waiting() {
    let (_folder, mut assets) = assets();
    let reader = OutfitReader::new(&assets);
    let (read, worker_reads) = std::thread::spawn(move || read_log::record(|| read(&reader)))
        .join()
        .unwrap();
    for id in [
        PLAYER,
        "looks/parts/face07.part.glb",
        "looks/parts/hair07.part.glb",
    ] {
        assert!(
            worker_reads.iter().any(|read| read == id),
            "{id} not read: {worker_reads:?}"
        );
    }

    let (built, frame_reads) = read_log::record(|| build(&mut assets, &read, &BTreeSet::new()));
    assert!(frame_reads.is_empty(), "the build read {frame_reads:?}");
    let character = built.unwrap();
    assert_eq!(
        part(&character, "face").as_deref(),
        Some("looks/parts/face07.part.glb")
    );
    assert_eq!(
        part(&character, "hair").as_deref(),
        Some("looks/parts/hair07.part.glb")
    );
    assert_eq!(
        character.failed_pieces(),
        None,
        "the build waited for its textures"
    );
    let parts_loading = character
        .parts
        .list()
        .filter_map(|(_, part)| part)
        .any(|part| part.textures.iter().any(Textures::loading));
    assert!(parts_loading, "the build waited for its parts' textures");

    let deadline = Instant::now() + Duration::from_secs(30);
    let failed = loop {
        assets.upload_pending().unwrap();
        if let Some(failed) = character.failed_pieces() {
            break failed;
        }
        assert!(Instant::now() < deadline, "the textures did not finish");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(failed, BTreeSet::new());
    character.check().unwrap();
}

/// ENG-041 (ENT-092): built again with a worn piece listed as failed, the preview's character wears its slot's default
/// in its place, as a character loaded in place does when the piece fails; a piece that is its slot's own default
/// fails the build. Neither build reads anything.
#[test]
fn eng_041_a_failed_preview_piece_falls_back_to_its_default_from_memory() {
    let (_folder, mut assets) = assets();
    let reader = OutfitReader::new(&assets);
    let mut read = read(&reader);
    // A worn hair part other than the slot's default, as an equipped piece is.
    let worn = "looks/parts/hair00.part.glb".to_owned();
    read.outfit.parts.insert("hair".into(), worn.clone());
    read.reads = reader.outfit(&read.descriptor, &read.outfit);
    let default = read.outfit.default_parts.get("hair").cloned();
    let (built, reads) = read_log::record(|| build(&mut assets, &read, &BTreeSet::from([worn.clone()])));
    assert!(reads.is_empty(), "the build read {reads:?}");
    let character = built.unwrap();
    assert_ne!(default.as_deref(), Some(worn.as_str()));
    assert_eq!(part(&character, "hair"), default);

    let body = read.outfit.parts["upper"].clone();
    assert_eq!(read.outfit.default_parts.get("upper"), Some(&body));
    let (built, reads) = read_log::record(|| build(&mut assets, &read, &BTreeSet::from([body])));
    assert!(reads.is_empty(), "the build read {reads:?}");
    assert!(built.is_err());
}
