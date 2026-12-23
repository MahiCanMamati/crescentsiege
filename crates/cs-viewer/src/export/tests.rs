//! ENG-166 and T-ENG-18's export half, on the synthetic package of [`crate::fixtures::dressed`], without a GPU. The
//! Khronos validator is not run here: [`checker::Gltf::check`] checks the rules it reports as errors for this
//! content.

mod checker;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use cs_engine::assets::{RuntimeProfile, read_kind};
use cs_formats::character::descriptor;
use cs_formats::character::plug as format_plug;
use cs_formats::character::timeline::ChannelKeys;
use cs_formats::character::{ChannelPath, Skeleton, Timeline, clips};
use cs_formats::effect::{self, PartKind};
use cs_formats::texture::{
    self, ColorSpace, Metadata, Payload, PixelFormat, Supercompression, TextureInfo, TextureShape,
    UastcChannels, WriteTexture,
};
use cs_pack_core::{AssetKind, Limits, Resolver};
use cs_world::animation::{
    Animation, CharacterKind, Playback, SpeedLimits, StartOptions, layers_from_profile,
};
use glam::{Mat4, Quat, Vec3};
use serde_json::Value;
use tempfile::TempDir;

use self::checker::Gltf;
use super::scene::clip_length;
use super::*;
use crate::dressing::DressingTables;
use crate::fixtures::{self, CHARACTER};

/// The clip slots T-ENG-18's export lists.
const CLIPS: [&str; 2] = ["walk", "attack"];

/// The synthetic package, opened.
struct Package {
    _folder: TempDir,
    resolver: Arc<Resolver>,
    profile: RuntimeProfile,
    tables: DressingTables,
}

/// A synthetic package writer, as [`fixtures::dressed`].
type Build = fn(&std::path::Path) -> Result<(), Box<dyn std::error::Error>>;

fn package() -> Package {
    package_from(fixtures::dressed)
}

fn package_from(build: Build) -> Package {
    let folder = tempfile::tempdir().unwrap();
    build(folder.path()).unwrap();
    let opened = crate::package::open_folder(folder.path(), Limits::default()).unwrap();
    let profile = RuntimeProfile::load(&opened.resolver, &[]).unwrap();
    let tables = DressingTables::open(&opened.resolver, &profile).unwrap();
    Package {
        _folder: folder,
        resolver: opened.resolver,
        profile,
        tables,
    }
}

fn request(clips: &[&str]) -> ExportRequest {
    ExportRequest {
        dressing: fixtures::dressing(None),
        clips: clips.iter().map(|clip| (*clip).to_owned()).collect(),
    }
}

impl Package {
    fn export(&self, request: &ExportRequest) -> Result<Vec<u8>, ExportError> {
        export_glb(&self.resolver, &self.profile, &self.tables, request)
    }

    fn shared(&self) -> ExportPackage {
        ExportPackage {
            resolver: Arc::clone(&self.resolver),
            profile: Arc::new(self.profile.clone()),
            tables: None,
        }
    }

    fn skeleton(&self) -> Skeleton {
        let read = |id: &str, kind| read_kind(&self.resolver, &id.parse().unwrap(), kind).unwrap();
        let descriptor = descriptor::parse(&read(CHARACTER, AssetKind::Character)).unwrap();
        Skeleton::from_slice(&read(&descriptor.skeleton, AssetKind::Skeleton)).unwrap()
    }
}

fn list<'a>(json: &'a Value, key: &str) -> &'a [Value] {
    json.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn index(value: &Value) -> usize {
    value.as_u64().unwrap() as usize
}

fn node_named(json: &Value, name: &str) -> usize {
    list(json, "nodes")
        .iter()
        .position(|node| node["name"] == name)
        .unwrap_or_else(|| panic!("no node {name}"))
}

/// The material of the first primitive of node `node`'s mesh.
fn material_of(json: &Value, node: usize) -> &Value {
    let mesh = index(&json["nodes"][node]["mesh"]);
    let material = index(&json["meshes"][mesh]["primitives"][0]["material"]);
    &json["materials"][material]
}

/// The child of flipbook node `node` that is shown at rest (its scale 1, the others' 0).
fn shown_at_rest(gltf: &Gltf, node: usize) -> usize {
    let json = &gltf.json;
    let shown: Vec<usize> = gltf
        .parents()
        .iter()
        .filter(|&(_, &parent)| parent == node)
        .map(|(&child, _)| child)
        .filter(|&child| json["nodes"][child].get("scale").is_none())
        .collect();
    let [shown] = shown[..] else {
        panic!("not one frame of node {node} is shown at rest: {shown:?}");
    };
    shown
}

// ENG-166, T-ENG-18: the export of the dressed synthetic player passes the structural check of the glTF validator's
// rules, and holds one armature named as the skeleton, every part of the dressing skinned to it, each plug and the
// cloak on the joint the dressing gives it with the plug's transform, the glow as an emissive blended mesh on the
// weapon plug, an `fx:` node per part of the effect plug's bundle on its joint, and one animation per listed clip with
// that clip's length.
#[test]
fn eng_166_an_export_holds_the_armature_parts_plugs_glow_effects_and_clips() {
    let package = package();
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let parents = gltf.parents();
    let dressed = dress(
        &package.resolver,
        &package.profile,
        &package.tables,
        &fixtures::dressing(None),
    )
    .unwrap();
    let skeleton = package.skeleton();

    // One armature: one skin whose joints are the skeleton's joints, by name and in order.
    let [skin] = list(json, "skins") else {
        panic!("not one skin: {:#}", json["skins"]);
    };
    let joints: Vec<usize> = list(skin, "joints").iter().map(index).collect();
    let names: Vec<&str> = joints
        .iter()
        .take(skeleton.len())
        .map(|&joint| json["nodes"][joint]["name"].as_str().unwrap())
        .collect();
    let expected: Vec<&str> = skeleton
        .joints()
        .iter()
        .map(|joint| joint.name.as_deref().unwrap())
        .collect();
    assert_eq!(names, expected, "the armature's joints are not the skeleton's");

    // Every part skinned to it, and nothing else skinned.
    let skinned: Vec<&str> = list(json, "nodes")
        .iter()
        .filter(|node| node.get("skin").is_some())
        .map(|node| node["name"].as_str().unwrap())
        .collect();
    let parts: Vec<String> = dressed
        .result
        .parts
        .iter()
        .map(|part| format!("part:{}:{}", part.slot, part.asset))
        .collect();
    assert_eq!(skinned, parts, "the skinned meshes are not the dressing's parts");
    for name in &parts {
        let node = &json["nodes"][node_named(json, name)];
        assert_eq!(node["skin"], 0, "{name} is not skinned to the armature");
        let mesh = &json["meshes"][index(&node["mesh"])];
        assert!(
            list(mesh, "primitives")
                .iter()
                .all(|primitive| primitive["attributes"].get("JOINTS_0").is_some()),
            "{name} has a primitive without joints"
        );
    }

    // The plugs (the cloak among them) on their joints, with their transforms.
    assert!(dressed.result.plugs.len() >= 3, "{:?}", dressed.result.plugs);
    for chosen in &dressed.result.plugs {
        let entry = &dressed.outfit.plugs[&chosen.slot];
        let bytes = read_kind(&package.resolver, &chosen.asset, AssetKind::Plug).unwrap();
        let (joint, plug) = entry
            .resolve(&format_plug::parse(&bytes).unwrap(), &skeleton)
            .unwrap();
        let kind = if plug.cloak.is_some() { "cloak" } else { "plug" };
        let name = format!("{kind}:{}:{}", chosen.slot, chosen.asset);
        let node = node_named(json, &name);
        assert_eq!(
            parents.get(&node),
            Some(&joints[joint]),
            "{name} is not on joint {joint}"
        );
        let translation: Vec<f32> = plug.offset.iter().zip(plug.scale).map(|(o, s)| o * s).collect();
        let stored: Vec<f32> = list(&json["nodes"][node], "translation")
            .iter()
            .map(|value| value.as_f64().unwrap() as f32)
            .collect();
        if translation.iter().any(|&value| value != 0.0) {
            assert_eq!(stored, translation, "{name} is not at its offset");
        }
        assert!(json["nodes"][node].get("mesh").is_some(), "{name} has no mesh");
    }
    assert!(
        dressed.result.plugs.iter().any(|plug| plug.slot == "back")
            && list(json, "nodes").iter().any(|node| node["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("cloak:back:"))),
        "the cloak is not exported as a cloak"
    );

    // The glow: an emissive, blended, two-sided mesh on the weapon plug, one per frame of its two-frame flipbook.
    let right = dressed.result.plug("right").unwrap();
    let weapon = node_named(json, &format!("plug:right:{}", right.asset));
    let glow = node_named(json, "glow:right:0");
    assert_eq!(
        parents.get(&glow),
        Some(&weapon),
        "the glow is not on the weapon plug"
    );
    let frame = node_named(json, "glow:right:0:frame:0");
    assert_eq!(parents.get(&frame), Some(&glow));
    let material = material_of(json, frame);
    assert_eq!(material["emissiveFactor"], serde_json::json!([1.0, 1.0, 1.0]));
    assert!(
        material
            .pointer("/extensions/KHR_materials_emissive_strength/emissiveStrength")
            .is_some(),
        "{material:#}"
    );
    assert_eq!(material["alphaMode"], "BLEND");
    assert_eq!(material["doubleSided"], true);
    assert!(
        material.get("emissiveTexture").is_some(),
        "the glow has no texture: {material:#}"
    );
    assert!(
        list(json, "extensionsUsed")
            .iter()
            .any(|used| used == "KHR_materials_emissive_strength")
    );

    // An `fx:` node per part of the effect plug's bundle, on the plug entry's joint with its type in its extras.
    let boards = effect::read(
        &package
            .resolver
            .read(&"fx/boards.cseffect".parse().unwrap())
            .unwrap(),
    )
    .unwrap();
    let mut fx: Vec<&Value> = list(json, "nodes")
        .iter()
        .filter(|node| node["extras"].get("cs_part").is_some())
        .collect();
    fx.sort_by_key(|node| node["extras"]["cs_part"].as_u64());
    assert_eq!(fx.len(), boards.parts.len(), "not one fx node per effect part");
    for (index, (node, part)) in fx.iter().zip(&boards.parts).enumerate() {
        assert_eq!(node["name"], format!("fx:fx/boards.cseffect:{index}"));
        let kind = match part.kind {
            PartKind::Particle(_) => "particle",
            PartKind::Billboard(_) => "billboard",
            PartKind::Mesh(_) => "mesh",
            PartKind::Ground(_) => "ground",
        };
        assert_eq!(node["extras"]["cs_type"], kind);
        assert_eq!(node["extras"]["cs_effect"], "fx/boards.cseffect");
        let at = node_named(json, node["name"].as_str().unwrap());
        assert_eq!(
            parents.get(&at),
            Some(&joints[1]),
            "the fx node is not on the entry's joint 1"
        );
        assert_eq!(node["translation"], serde_json::json!([0.0, 0.75, 0.0]));
    }

    // One animation per listed clip, named after its slot, lasting the clip's length.
    let table = crate::dressing::read_clips(&package.resolver, &dressed.descriptor).unwrap();
    let animations = list(json, "animations");
    let names: Vec<&str> = animations.iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, CLIPS);
    for (animation, name) in animations.iter().zip(CLIPS) {
        let length = clip_length(table.get(table.index_of(name).unwrap()).unwrap());
        assert!(length > 0.0);
        let ends: Vec<f32> = list(animation, "samplers")
            .iter()
            .map(|sampler| {
                json["accessors"][index(&sampler["input"])]["max"][0]
                    .as_f64()
                    .unwrap() as f32
            })
            .collect();
        assert!(
            ends.iter().all(|&end| end <= length) && ends.contains(&length),
            "{name} does not last its {length} s: {ends:?}"
        );
    }

    // Every texture is decoded from the package's KTX2 (native, BC, ETC1S or UASTC), none is a placeholder.
    let images = list(json, "images");
    assert!(images.len() >= 4, "{images:#?}");
    for image in images {
        assert_eq!(image["extras"]["cs_decoded"], true, "not decoded: {image:#}");
    }
}

/// The joint matrices the export's animation `name` gives at `time`, each times its inverse bind matrix, in the
/// character's space (the root's scale undone), for the skeleton's joints.
fn exported_pose(gltf: &Gltf, name: &str, time: f32) -> Vec<Mat4> {
    let json = &gltf.json;
    let nodes = list(json, "nodes");
    let mut trs: Vec<(Vec3, Quat, Vec3)> = nodes
        .iter()
        .map(|node| {
            let get =
                |key: &str, default: &[f32]| -> Vec<f32> { node.get(key).map_or(default.to_vec(), list_f32) };
            let t = get("translation", &[0.0; 3]);
            let r = get("rotation", &[0.0, 0.0, 0.0, 1.0]);
            let s = get("scale", &[1.0; 3]);
            (Vec3::from_slice(&t), Quat::from_slice(&r), Vec3::from_slice(&s))
        })
        .collect();
    let animation = list(json, "animations")
        .iter()
        .find(|animation| animation["name"] == name)
        .unwrap();
    for channel in list(animation, "channels") {
        let Some(node) = channel["target"]["node"].as_u64() else {
            continue;
        };
        let sampler = &animation["samplers"][index(&channel["sampler"])];
        let times: Vec<f32> = gltf
            .read(index(&sampler["input"]))
            .iter()
            .map(|t| t[0] as f32)
            .collect();
        let values: Vec<Vec<f32>> = gltf
            .read(index(&sampler["output"]))
            .iter()
            .map(|value| value.iter().map(|&v| v as f32).collect())
            .collect();
        let next = times.partition_point(|&t| t <= time).min(times.len() - 1);
        let previous = next.saturating_sub(1);
        let span = times[next] - times[previous];
        let u = if span > 0.0 {
            ((time - times[previous]) / span).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let entry = &mut trs[node as usize];
        match channel["target"]["path"].as_str().unwrap() {
            "translation" => {
                entry.0 = Vec3::from_slice(&values[previous]).lerp(Vec3::from_slice(&values[next]), u);
            }
            "rotation" => {
                entry.1 = Quat::from_slice(&values[previous]).slerp(Quat::from_slice(&values[next]), u);
            }
            "scale" => entry.2 = Vec3::from_slice(&values[previous]).lerp(Vec3::from_slice(&values[next]), u),
            _ => {}
        }
    }
    let parents = gltf.parents();
    let world = |node: usize| {
        let mut matrix = Mat4::IDENTITY;
        let mut at = Some(node);
        while let Some(node) = at {
            let (t, r, s) = trs[node];
            matrix = Mat4::from_scale_rotation_translation(s, r, t) * matrix;
            at = parents.get(&node).copied();
        }
        matrix
    };
    let skin = &json["skins"][0];
    let matrices = gltf.read(index(&skin["inverseBindMatrices"]));
    let root = world(index(&json["scenes"][0]["nodes"][0])).inverse();
    list(skin, "joints")
        .iter()
        .zip(matrices)
        .map(|(joint, inverse_bind)| {
            let inverse_bind: Vec<f32> = inverse_bind.iter().map(|&v| v as f32).collect();
            root * world(index(joint)) * Mat4::from_cols_slice(&inverse_bind)
        })
        .collect()
}

fn list_f32(values: &Value) -> Vec<f32> {
    values
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_f64().unwrap() as f32)
        .collect()
}

/// The skinning matrices `cs-client`'s animation (cs-world's) gives the synthetic player `seconds` after it started
/// the clip `name` at speed 1, as the ENG-165 seek test poses it.
fn client_pose(package: &Package, name: &str, seconds: f32) -> Vec<Mat4> {
    let read = |id: &str, kind| read_kind(&package.resolver, &id.parse().unwrap(), kind).unwrap();
    let descriptor = descriptor::parse(&read(CHARACTER, AssetKind::Character)).unwrap();
    let skeleton = Skeleton::from_slice(&read(&descriptor.skeleton, AssetKind::Skeleton)).unwrap();
    let timeline = Timeline::from_slice(&read(&descriptor.timeline, AssetKind::Animation)).unwrap();
    let table = clips::parse(&read(&descriptor.clips, AssetKind::Animation)).unwrap();
    let profile = &package.profile.profile;
    let layers = layers_from_profile(profile, CharacterKind::Player, &descriptor.layers).unwrap();
    let mut animation = Animation::new(
        &skeleton,
        &timeline,
        &table,
        0,
        &layers,
        SpeedLimits::from_profile(profile).unwrap(),
    )
    .unwrap();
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
}

/// The synthetic package with its `spine` (which scales in its parent's space and is not keyed for rotation) turned at
/// rest, so that T × S × R and T × R × S differ for it.
fn turned_spine(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::dressed(path)?;
    let file = path.join("characters/hero/hero.skel.glb");
    let mut joints = Skeleton::from_slice(&std::fs::read(&file)?)?.joints().to_vec();
    let spine = joints
        .iter_mut()
        .find(|joint| joint.name.as_deref() == Some("spine"))
        .ok_or("the synthetic skeleton has no spine")?;
    assert!(
        spine.scale_in_parent_space,
        "the synthetic spine no longer scales in its parent's space"
    );
    spine.rest.rotation = Quat::from_euler(glam::EulerRot::XYZ, 0.3, 0.5, 0.4).to_array();
    std::fs::write(&file, Skeleton::new(joints)?.to_glb()?)?;
    Ok(())
}

/// The timeline the synthetic character plays.
const TIMELINE: &str = "characters/hero/hero.timeline.glb";
/// The first key of [`late_keys`]'s pelvis translation and of its spine scale and head rotation, in seconds.
const LATE_PELVIS: f32 = 1.4;
const LATE_SPARSE: f32 = 1.5;

/// The synthetic package with the pelvis translation, spine scale and head rotation keyed only from 1.4 s, 1.5 s and
/// 1.5 s on: after the start of the `walk` clip (frames 30 to 60, 1 s to 2 s) and before that of `attack` (2 s). The
/// spine's first key takes its next key's value, away from its rest scale.
fn late_keys(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::dressed(path)?;
    let skeleton = Skeleton::from_slice(&std::fs::read(path.join("characters/hero/hero.skel.glb"))?)?;
    let timeline = Timeline::from_slice(&std::fs::read(path.join(TIMELINE))?)?;
    let name = |node: u32| skeleton.joints()[node as usize].name.clone().unwrap_or_default();
    let mut moved = 0;
    let channels = timeline
        .channels()
        .iter()
        .map(|channel| {
            let from = match (name(channel.node).as_str(), channel.path()) {
                ("pelvis", ChannelPath::Translation) => LATE_PELVIS,
                ("spine", ChannelPath::Scale) | ("head", ChannelPath::Rotation) => LATE_SPARSE,
                _ => return channel.clone(),
            };
            moved += 1;
            let keep: Vec<usize> = (0..channel.times.len())
                .filter(|&key| channel.times[key] >= from - 1e-6)
                .collect();
            let mut late = channel.clone();
            late.times = keep.iter().map(|&key| channel.times[key]).collect();
            late.keys_per_second = None;
            late.keys = match &channel.keys {
                ChannelKeys::Translation(keys) => {
                    ChannelKeys::Translation(keep.iter().map(|&k| keys[k]).collect())
                }
                ChannelKeys::Rotation(keys) => ChannelKeys::Rotation(keep.iter().map(|&k| keys[k]).collect()),
                // The spine's scale at 1.5 s is its rest scale: its first key takes the next one's value instead.
                ChannelKeys::Scale(keys) => ChannelKeys::Scale(
                    keep.iter()
                        .enumerate()
                        .map(|(at, &k)| keys[if at == 0 { k + 1 } else { k }])
                        .collect(),
                ),
            };
            late
        })
        .collect();
    assert_eq!(moved, 3, "the synthetic timeline's channels changed");
    let late = Timeline::for_skeleton(&skeleton, timeline.frame_rate(), channels)?;
    std::fs::write(path.join(TIMELINE), late.to_glb()?)?;
    Ok(())
}

// ENG-166, T-ENG-18: each exported clip, sampled at a time as a glTF reader samples it (linear, rotations by slerp),
// poses the armature as `cs-client`'s animation poses the character that long after it started the clip, a joint that
// scales in its parent's space included.
//
// Q-1860: with channels whose first key is after the walk clip's start, the pose before that key is the engine's,
// which holds the rest value there.
#[test]
fn eng_166_an_exported_clip_poses_as_the_client_does_at_a_time() {
    for build in [fixtures::dressed as Build, turned_spine, late_keys] {
        poses_as_the_client(&package_from(build));
    }
}

fn poses_as_the_client(package: &Package) {
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    for name in CLIPS {
        // 0.25, 0.39 and 0.45 s are before the late keys' first key in `walk` (0.4 s and 0.5 s).
        for seconds in [0.0, 0.25, 0.37, 0.39, 0.45, 0.81] {
            let client = client_pose(package, name, seconds);
            let exported = exported_pose(&gltf, name, seconds);
            assert!(exported.len() >= client.len());
            for (joint, (exported, client)) in exported.iter().zip(&client).enumerate() {
                assert!(
                    exported.abs_diff_eq(*client, 1e-4),
                    "{name} at {seconds} s: joint {joint} is posed {exported:?}, the client poses it {client:?}"
                );
            }
        }
    }
}

// ENG-166, T-ENG-18: the same package, dressing and clips give byte-identical files: written twice, from a second copy
// of the package in another folder, and on an export job's thread.
#[test]
fn eng_166_an_export_is_byte_identical_when_written_twice() {
    let package = package();
    let first = package.export(&request(&CLIPS)).unwrap();
    let same = |bytes: &[u8], what: &str| {
        let at = bytes.iter().zip(&first).position(|(a, b)| a != b);
        assert!(
            bytes == first.as_slice(),
            "{what}: {} bytes against {}, first difference at {at:?}",
            bytes.len(),
            first.len()
        );
    };
    same(
        &package.export(&request(&CLIPS)).unwrap(),
        "a second export differs",
    );
    let other = self::package();
    same(
        &other.export(&request(&CLIPS)).unwrap(),
        "another copy of the package exports differently",
    );
    let job = spawn_export(other.shared(), request(&CLIPS)).unwrap();
    same(&job.wait().unwrap(), "the export job's file differs");
}

// ENG-166: an unknown clip slot, or a looks row the package lacks, is an error value, on the calling thread and from a
// job, not a panic.
#[test]
fn eng_166_an_unknown_clip_slot_is_an_error_value() {
    let package = package();
    assert_eq!(
        package.export(&request(&["walk", "no such slot"])),
        Err(ExportError::UnknownClip("no such slot".to_owned()))
    );
    let job = spawn_export(package.shared(), request(&["no such slot"])).unwrap();
    assert_eq!(
        job.wait(),
        Err(ExportError::UnknownClip("no such slot".to_owned()))
    );
    let mut missing = request(&[]);
    missing.dressing.looks = 99;
    assert!(matches!(
        package.export(&missing),
        Err(ExportError::Dress(ViewportError::Missing(_)))
    ));
}

// ENG-166: a cancelled export ends with `Cancelled` at its next piece: a job cancelled before it runs ends cleanly (its
// result read once, its thread ended), and an export cancelled part-way stops there.
#[test]
fn eng_166_a_cancelled_export_ends_cleanly() {
    let package = package();
    let (release, gate) = mpsc::channel::<()>();
    let mut job = spawn_with(package.shared(), request(&CLIPS), move || {
        let _ = gate.recv();
    })
    .unwrap();
    assert_eq!(job.poll(), None, "a held job has a result");
    job.cancel();
    release.send(()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let result = loop {
        if let Some(result) = job.poll() {
            break result;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the cancelled job never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(result, Err(ExportError::Cancelled));
    assert!(job.is_finished(), "the cancelled job's thread did not end");
    assert_eq!(job.poll(), None, "a result was returned twice");

    // Part-way: the export checks between pieces and stops at the first check after the cancel.
    let checks = AtomicUsize::new(0);
    let counting = || {
        checks.fetch_add(1, Ordering::Relaxed);
        false
    };
    export_with(
        &package.resolver,
        &package.profile,
        &package.tables,
        &request(&CLIPS),
        &counting,
    )
    .unwrap();
    let total = checks.load(Ordering::Relaxed);
    assert!(total > 3, "the export checks for a cancel only {total} times");
    let after = AtomicUsize::new(0);
    let cancel_at_third = || after.fetch_add(1, Ordering::Relaxed) >= 2;
    assert_eq!(
        export_with(
            &package.resolver,
            &package.profile,
            &package.tables,
            &request(&CLIPS),
            &cancel_at_third
        ),
        Err(ExportError::Cancelled)
    );
    assert_eq!(
        after.load(Ordering::Relaxed),
        3,
        "the export went on after the cancel"
    );
}

/// Where [`eng_166_write_the_fixture_export`] writes the file.
const OUT: &str = "CS_VIEWER_EXPORT_GLB";

/// [`fixtures::additive_flipping`] with the skeletal bow of [`fixtures::bow`].
fn additive_flipping_bow(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::additive_flipping(path)?;
    fixtures::bow(path)
}

// ENG-166: writes the export of the synthetic package with its glow and effect mesh blending additively, its part,
// plug and cloak flipping textures ([`fixtures::additive_flipping`]) and a skeletal plug in the left hand
// ([`fixtures::bow`], CHR-035) to the path in `CS_VIEWER_EXPORT_GLB`, for the Khronos validator to be run on it where
// it is installed and for an importer to see `"cs_blend": "add"` and the plug character's own armature. Run by name
// with `--ignored`.
#[test]
#[ignore = "writes a file for an external validator; set CS_VIEWER_EXPORT_GLB"]
fn eng_166_write_the_fixture_export() {
    let path = std::env::var_os(OUT).unwrap_or_else(|| panic!("set {OUT} to the file to write"));
    let package = package_from(additive_flipping_bow);
    let bytes = package.export(&skeletal_request(&CLIPS)).unwrap();
    let gltf = Gltf::check(&bytes);
    assert_eq!(
        list(&gltf.json, "skins").len(),
        2,
        "the fixture has no skeletal plug"
    );
    let (glow, _) = effect_materials(&gltf.json);
    assert!(
        glow.iter()
            .all(|material| material["extras"]["cs_blend"] == "add"),
        "the fixture's glow is not additive"
    );
    assert!(
        list(&gltf.json, "materials")
            .iter()
            .any(|material| material["name"].as_str().unwrap().starts_with("part:")
                && material["extras"].get("cs_texture_sequence").is_some()),
        "the fixture has no part flipbook"
    );
    std::fs::write(path, bytes).unwrap();
}

/// The synthetic package with a glow of two pushed layers (the second a frame later and turned) on an effect mesh
/// with normals, and `items.emissive`
/// rows (ITM-087): armour pulses, weapons glow steadily.
fn glowing(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::dressed(path)?;
    // An effect mesh with normals, so that the layers' pushes move (a mesh without them pushes by 0, FXR-085).
    let sword = path.join("characters/hero/sword.csplug");
    let plug = std::fs::read_to_string(&sword)?;
    assert!(
        plug.contains("meshes/plug_blade_glow.glb"),
        "the synthetic sword's effect mesh changed"
    );
    std::fs::write(
        &sword,
        plug.replace("meshes/plug_blade_glow.glb", "meshes/cloak_grid.glb"),
    )?;
    std::fs::write(
        path.join("fx/blade.csglow"),
        "effect = 'fx/boards.cseffect'\njitter_steps = 1\n\n[[layer]]\npush = 1\n\n\
         [[layer]]\nyaw = 0.5\npush = -1\nframe_offset = 1\n",
    )?;
    std::fs::write(
        path.join("profile/items.toml"),
        "variant_divisor = 10\nemissive = [\n    { when = \"category = armour\", mode = \"pulse\" },\n    \
         { when = \"category = weapon\", mode = \"steady\", brighten = true },\n]\n",
    )?;
    Ok(())
}

// ENG-166 (FXR-085, ITM-087): each glow layer is its own emissive mesh on the weapon plug, turned by its yaw, with its
// frame's texture, and its push pulses in every clip's animation; a worn armour part's emissive pulse is a
// `KHR_animation_pointer` channel on its material's emissive factor in every clip, over the clip's length, and the
// steady weapon's plug is emissive without one.
#[test]
fn eng_166_glow_layers_and_emissive_items_animate_in_every_clip() {
    let folder = tempfile::tempdir().unwrap();
    glowing(folder.path()).unwrap();
    let opened = crate::package::open_folder(folder.path(), Limits::default()).unwrap();
    let profile = RuntimeProfile::load(&opened.resolver, &[]).unwrap();
    let tables = DressingTables::open(&opened.resolver, &profile).unwrap();
    let gltf = Gltf::check(&export_glb(&opened.resolver, &profile, &tables, &request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let dressed = dress(&opened.resolver, &profile, &tables, &fixtures::dressing(None)).unwrap();

    // Two layers, the second turned by its yaw and a frame later.
    let first = node_named(json, "glow:right:0");
    let second = node_named(json, "glow:right:1");
    let half = 0.25f32;
    assert_eq!(
        list_f32(&json["nodes"][second]["rotation"]),
        [0.0, half.sin(), 0.0, half.cos()]
    );
    let texture = |node| {
        let material = material_of(json, node);
        let texture = index(&material["emissiveTexture"]["index"]);
        let image = index(&json["textures"][texture]["source"]);
        json["images"][image]["name"].clone()
    };
    assert_eq!(texture(shown_at_rest(&gltf, first)), "textures/seq_frame_0.ktx2");
    assert_eq!(
        texture(shown_at_rest(&gltf, second)),
        "textures/seq_frame_1.ktx2",
        "the layer's frame offset is not used"
    );

    // The armour parts' emissive materials and the glow pushes animate in every clip, over its length.
    let pulsing: Vec<usize> = list(json, "materials")
        .iter()
        .enumerate()
        .filter(|(_, material)| material["extras"]["cs_emissive"]["mode"] == "pulse")
        .map(|(material, _)| material)
        .collect();
    let coat = format!("part:upper:{}", crate::fixtures::WHOLE);
    assert!(
        pulsing.iter().any(|&material| json["materials"][material]["name"]
            .as_str()
            .unwrap()
            .starts_with(&coat)),
        "the coat's part does not pulse: {pulsing:?}"
    );
    let table = crate::dressing::read_clips(&opened.resolver, &dressed.descriptor).unwrap();
    for animation in list(json, "animations") {
        let name = animation["name"].as_str().unwrap();
        let length = clip_length(table.get(table.index_of(name).unwrap()).unwrap()) as f64;
        let end = |channel: &Value| {
            let sampler = &animation["samplers"][index(&channel["sampler"])];
            json["accessors"][index(&sampler["input"])]["max"][0]
                .as_f64()
                .unwrap()
        };
        for &material in &pulsing {
            let pointer = format!("/materials/{material}/emissiveFactor");
            let channel = list(animation, "channels")
                .iter()
                .find(|channel| {
                    channel["target"]["extensions"]["KHR_animation_pointer"]["pointer"] == pointer
                })
                .unwrap_or_else(|| panic!("{name} does not animate {pointer}"));
            assert_eq!(end(channel) as f32, length as f32);
        }
        for node in [first, second] {
            let channel = list(animation, "channels")
                .iter()
                .find(|channel| {
                    channel["target"]["node"] == node && channel["target"]["path"] == "translation"
                })
                .unwrap_or_else(|| panic!("{name} does not push glow layer {node}"));
            assert_eq!(end(channel) as f32, length as f32);
        }
    }
    assert!(
        list(json, "extensionsUsed")
            .iter()
            .any(|used| used == "KHR_animation_pointer"),
        "KHR_animation_pointer is used but not listed"
    );
    let weapon = node_named(
        json,
        &format!("plug:right:{}", dressed.result.plug("right").unwrap().asset),
    );
    let steady = material_of(json, weapon);
    assert_eq!(steady["emissiveFactor"], serde_json::json!([1.0, 1.0, 1.0]));
    assert_eq!(steady["extras"]["cs_emissive"]["brighten"], true);
}

#[test]
fn eng_166_the_glow_push_and_emissive_pulse_keys_follow_their_curves() {
    let push = super::effects::Pulse::Push {
        node: 3,
        direction: [0.0, 2.0, 0.0],
        amplitude: 0.5,
        offset: 0.1,
        rate: 2.0,
    };
    let (times, values, target) = push.keys(1.2);
    assert_eq!(target["path"], "translation");
    assert_eq!(times.first(), Some(&0.0));
    assert_eq!(times.last(), Some(&1.2));
    assert!(times.windows(2).all(|w| w[1] > w[0]), "{times:?}");
    // o(t) = 0.5 × frac(2t) − 0.1, along (0, 2, 0).
    let at = |t: f32| {
        let i = times.iter().position(|&time| (time - t).abs() < 1e-6).unwrap();
        values[i][1]
    };
    assert!((at(0.0) - -0.2).abs() < 1e-6);
    assert!(
        (at(0.5) - -0.2).abs() < 1e-6,
        "the push does not fall back at the period's end"
    );
    assert!((at(1.2) - 2.0 * (0.5 * 0.4 - 0.1)).abs() < 1e-5);
    let emissive = super::effects::Pulse::Emissive {
        material: 1,
        timing: cs_profile::engine::items::EmissiveTiming::default(),
    };
    let (times, values, target) = emissive.keys(7.0);
    assert_eq!(
        target["extensions"]["KHR_animation_pointer"]["pointer"],
        "/materials/1/emissiveFactor"
    );
    let curve: BTreeMap<String, f32> = times
        .iter()
        .zip(&values)
        .map(|(time, value)| (format!("{time}"), value[0]))
        .collect();
    // ITM-087's defaults: rise 1, hold 3, fall 5, cycle 5.5.
    for (time, value) in [
        ("0", 0.0),
        ("1", 1.0),
        ("3", 1.0),
        ("5", 0.0),
        ("5.5", 0.0),
        ("6.5", 1.0),
        ("7", 1.0),
    ] {
        assert_eq!(curve.get(time), Some(&value), "at {time} s: {curve:?}");
    }
}

/// A one-level 2D KTX2 of `payload` holding `level`.
fn ktx2(width: u32, height: u32, payload: Payload, level: &[u8], premultiplied_alpha: bool) -> Vec<u8> {
    texture::write(&WriteTexture {
        info: TextureInfo {
            width,
            height,
            shape: TextureShape::D2,
            payload,
            color_space: ColorSpace::Srgb,
            color_primaries: 1,
            premultiplied_alpha,
            metadata: Metadata::default(),
        },
        supercompression: Supercompression::None,
        levels: &[level],
        global_data: &[],
    })
    .unwrap()
}

/// A UASTC solid-colour block (mode 8): the 5-bit mode code 0x17, then R, G, B and A, least significant bit first.
fn uastc_solid(rgba: [u8; 4]) -> [u8; 16] {
    let bits = 0x17u64 | u64::from(u32::from_le_bytes(rgba)) << 5;
    let mut block = [0; 16];
    block[..8].copy_from_slice(&bits.to_le_bytes());
    block
}

/// The PNG's size and RGBA8 texels.
fn png_texels(bytes: &[u8]) -> (u32, u32, Vec<[u8; 4]>) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(
        (frame.color_type, frame.bit_depth),
        (png::ColorType::Rgba, png::BitDepth::Eight)
    );
    pixels.truncate(frame.buffer_size());
    (frame.width, frame.height, pixels.as_chunks::<4>().0.to_vec())
}

fn near(texel: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
    texel
        .iter()
        .zip(expected)
        .all(|(&a, b)| a.abs_diff(b) <= tolerance)
}

/// Textures of each kind of payload whose texels are known, written into the synthetic package.
fn textured(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::dressed(path)?;
    // BC1, 6 × 3 (two blocks, cropped): rows of colour 0 (red), colour 1 (blue) and ⅔ red + ⅓ blue; then green.
    let mut bc1 = vec![0x00, 0xF8, 0x1F, 0x00, 0x00, 0x55, 0xAA, 0xFF];
    bc1.extend([0xE0, 0x07, 0x00, 0x00, 0, 0, 0, 0]);
    // BC4, 4 × 4: rows of index 0 (200), 1 (40), 2 (6/7 × 200 + 1/7 × 40) and 7 (1/7 × 200 + 6/7 × 40).
    let indices = [0u64, 1, 2, 7]
        .iter()
        .enumerate()
        .fold(0u64, |bits, (row, &index)| {
            (0..4).fold(bits, |bits, x| bits | index << (3 * (row * 4 + x)))
        });
    let mut bc4 = vec![200, 40];
    bc4.extend(&indices.to_le_bytes()[..6]);
    // UASTC, 8 × 4: two solid blocks, the second translucent.
    let mut uastc = uastc_solid([10, 200, 90, 255]).to_vec();
    uastc.extend(uastc_solid([250, 30, 160, 128]));
    for (name, bytes) in [
        (
            "bc1",
            ktx2(6, 3, Payload::Native(PixelFormat::Bc1Rgba), &bc1, false),
        ),
        (
            "bc4",
            ktx2(4, 4, Payload::Native(PixelFormat::Bc4Unorm), &bc4, false),
        ),
        // Premultiplied BGRA8: (60, 40, 20) at alpha 128 is (119.5, 79.7, 39.8) straight.
        (
            "bgra8",
            ktx2(
                2,
                1,
                Payload::Native(PixelFormat::Bgra8),
                &[20, 40, 60, 128, 0, 0, 0, 0],
                true,
            ),
        ),
        (
            "uastc",
            ktx2(8, 4, Payload::Uastc(UastcChannels::Rgba), &uastc, false),
        ),
    ] {
        std::fs::write(path.join(format!("textures/export_{name}.ktx2")), bytes)?;
    }
    Ok(())
}

// ENG-166: every texture of the package becomes a PNG of its level 0 texels as the engine prepares them for the GPU,
// whatever its payload: native colour and packed formats, BC1 to BC7 (cropped to the texture's size), one-channel
// formats as red, premultiplied texels made straight, ETC1S transcoded to BC1 and UASTC to BC7 (and zstd-compressed
// ones), a sequence's first frame, a cube's or an array's first image.
#[test]
fn eng_166_every_texture_payload_is_a_png_of_its_texels() {
    let package = package_from(textured);
    let png = |id: &str| super::texture::png(&package.resolver, id).unwrap();
    let check = |id: &str, size: (u32, u32), expected: &[[u8; 4]], tolerance: u8| {
        let image = png(id);
        assert_eq!(image.extras["cs_decoded"], true, "{id}: {:#}", image.extras);
        let (width, height, texels) = png_texels(&image.bytes);
        assert_eq!((width, height), size, "{id}'s size");
        for (at, (&texel, &expected)) in texels.iter().zip(expected).enumerate() {
            assert!(
                near(texel, expected, tolerance),
                "{id} at ({}, {}) is {texel:?}, not {expected:?}",
                at as u32 % width,
                at as u32 / width
            );
        }
    };

    let (red, blue, mix, green) = (
        [255, 0, 0, 255],
        [0, 0, 255, 255],
        [170, 0, 85, 255],
        [0, 255, 0, 255],
    );
    let row = |colour| [colour, colour, colour, colour, green, green];
    check(
        "textures/export_bc1.ktx2",
        (6, 3),
        &[row(red), row(blue), row(mix)].concat(),
        1,
    );
    let bc4: Vec<[u8; 4]> = [200, 40, 177, 63]
        .iter()
        .flat_map(|&r| [[r, 0, 0, 255]; 4])
        .collect();
    check("textures/export_bc4.ktx2", (4, 4), &bc4, 1);
    check(
        "textures/export_bgra8.ktx2",
        (2, 1),
        &[[120, 80, 40, 128], [0, 0, 0, 0]],
        1,
    );
    let uastc: Vec<[u8; 4]> = (0..32)
        .map(|at| {
            if at % 8 < 4 {
                [10, 200, 90, 255]
            } else {
                [250, 30, 160, 128]
            }
        })
        .collect();
    check("textures/export_uastc.ktx2", (8, 4), &uastc, 2);

    // ETC1S (8 × 8 BasisLZ): block (x, y) uses endpoint (x + 2y) mod 4 of the synthetic texture's four, so each texel
    // is that endpoint's colour (5 bits widened to 8) plus one of its ETC1 intensity modifiers, within what BC1 keeps.
    const ENDPOINTS: [([i32; 3], usize); 4] = [
        ([28, 10, 8], 2),
        ([6, 22, 24], 2),
        ([26, 24, 6], 1),
        ([12, 10, 26], 3),
    ];
    const INTENSITY: [[i32; 4]; 4] = [
        [-8, -2, 2, 8],
        [-17, -5, 5, 17],
        [-29, -9, 9, 29],
        [-42, -13, 13, 42],
    ];
    let etc1s = png("textures/etc1s_rgb_mips.ktx2");
    assert_eq!(etc1s.extras["cs_decoded"], true, "{:#}", etc1s.extras);
    let (width, height, texels) = png_texels(&etc1s.bytes);
    assert_eq!((width, height), (8, 8));
    let mut colours = std::collections::BTreeSet::new();
    for (at, &texel) in texels.iter().enumerate() {
        let (x, y) = (at % 8, at / 8);
        let (colour, intensity) = ENDPOINTS[(x / 4 + 2 * (y / 4)) % 4];
        let candidates = INTENSITY[intensity].map(|modifier| {
            let channel = |c: i32| ((c << 3 | c >> 2) + modifier).clamp(0, 255) as u8;
            [channel(colour[0]), channel(colour[1]), channel(colour[2]), 255]
        });
        assert!(
            candidates.iter().any(|&candidate| near(texel, candidate, 10)),
            "etc1s at ({x}, {y}) is {texel:?}, none of {candidates:?}"
        );
        colours.insert(texel);
    }
    assert!(colours.len() >= 4, "the ETC1S texture decoded to {colours:?}");

    // Every texture the synthetic package holds, each payload among them, decodes at its level 0 size.
    let folder = package._folder.path().join("textures");
    let mut ids: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".ktx2"))
        .map(|name| format!("textures/{name}"))
        .collect();
    ids.sort();
    let mut payloads = std::collections::BTreeSet::new();
    for id in &ids {
        let bytes = std::fs::read(package._folder.path().join(id)).unwrap();
        let source = texture::read(&bytes).unwrap();
        payloads.insert(format!("{:?}", source.info().payload));
        let image = png(id);
        assert_eq!(image.extras["cs_decoded"], true, "{id}: {:#}", image.extras);
        let level = source.levels()[0];
        assert_eq!(png_texels(&image.bytes).0, level.width, "{id}'s width");
    }
    for payload in [
        "Bc1Rgb",
        "Bc2",
        "Bc3",
        "Bc4Snorm",
        "Bc5Unorm",
        "Bc7",
        "Etc1s(Rgba)",
        "Uastc(Rgb)",
        "R8",
        "A4R4G4B4",
    ] {
        assert!(
            payloads.iter().any(|seen| seen.contains(payload)),
            "the package holds no {payload} texture: {payloads:?}"
        );
    }
}

/// The value at `time` of animation `animation`'s channel `target` (linear between keys, or held with `STEP`).
fn channel_at(gltf: &Gltf, animation: &Value, target: &Value, time: f32) -> Vec<f32> {
    let channel = list(animation, "channels")
        .iter()
        .find(|channel| &channel["target"] == target)
        .unwrap_or_else(|| panic!("{} animates no {target}", animation["name"]));
    let sampler = &animation["samplers"][index(&channel["sampler"])];
    let times: Vec<f32> = gltf
        .read(index(&sampler["input"]))
        .iter()
        .map(|t| t[0] as f32)
        .collect();
    let values = gltf.read(index(&sampler["output"]));
    if sampler["interpolation"] == "STEP" {
        let at = times.partition_point(|&t| t <= time).saturating_sub(1);
        return values[at].iter().map(|&value| value as f32).collect();
    }
    let next = times.partition_point(|&t| t <= time).min(times.len() - 1);
    let previous = next.saturating_sub(1);
    let span = times[next] - times[previous];
    let u = if span > 0.0 {
        ((time - times[previous]) / span).clamp(0.0, 1.0)
    } else {
        0.0
    };
    values[previous]
        .iter()
        .zip(&values[next])
        .map(|(&a, &b)| (a + (b - a) * f64::from(u)) as f32)
        .collect()
}

/// The synthetic package with its effect plug's mesh part scrolling its texture and looping its shape quickly.
fn scrolling(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::dressed(path)?;
    let file = path.join("fx/boards.cseffect");
    let mut boards = effect::read(&std::fs::read(&file)?)?;
    let mesh = boards
        .parts
        .iter_mut()
        .find_map(|part| match &mut part.kind {
            PartKind::Mesh(mesh) => Some(mesh),
            _ => None,
        })
        .ok_or("the synthetic effect plug has no mesh part")?;
    mesh.uv_scroll = [0.5, -0.25];
    // Fast enough that a one-second clip loops the shape's root animation and a half.
    let shape = cs_formats::shape::ShapeAsset::from_slice(&std::fs::read(path.join(&mesh.shape))?)?;
    let count = shape
        .animation()
        .ok_or("the synthetic shape's root is not animated")?
        .effect_frame_count();
    mesh.shape_rate = 1.7 * count;
    std::fs::write(&file, effect::write(&boards)?)?;
    Ok(())
}

// ENG-166 (FXR-050, FXR-051): an effect mesh part is its shape under its `fx:` node, scaled by the part's base scale:
// each shape part at its pivot with its full-detail mesh, emissive, blended and two-sided; the shape's root animation
// at the frames the part's clock reaches in each clip (`shape_rate` a second, looping), the part's offset its
// translation; and its UV scroll moving the texture offsets (`KHR_texture_transform`) over each clip's length.
#[test]
fn eng_166_an_effect_mesh_part_is_its_shape_with_its_root_motion_and_uv_scroll() {
    let package = package_from(scrolling);
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let parents = gltf.parents();
    let boards = effect::read(
        &package
            .resolver
            .read(&"fx/boards.cseffect".parse().unwrap())
            .unwrap(),
    )
    .unwrap();
    let (index_of_mesh, part) = boards
        .parts
        .iter()
        .enumerate()
        .find(|(_, part)| matches!(part.kind, PartKind::Mesh(_)))
        .unwrap();
    let PartKind::Mesh(mesh_part) = &part.kind else {
        unreachable!()
    };
    let shape_bytes = read_kind(
        &package.resolver,
        &mesh_part.shape.parse().unwrap(),
        AssetKind::Mesh,
    )
    .unwrap();
    let shape = cs_formats::shape::ShapeAsset::from_slice(&shape_bytes).unwrap();
    let name = format!("fx:fx/boards.cseffect:{index_of_mesh}");
    let fx = node_named(json, &name);
    let scale = node_named(json, &format!("{name}:scale"));
    let root = node_named(json, &format!("{name}:root"));
    assert_eq!(
        (parents.get(&scale), parents.get(&root)),
        (Some(&fx), Some(&scale))
    );
    assert_eq!(list_f32(&json["nodes"][scale]["scale"]), mesh_part.base_scale);

    // Each shape part at its pivot, its mesh at full detail, its material emissive, blended as the part, with a
    // texture transform.
    assert!(shape.parts().len() >= 2);
    let mut materials = Vec::new();
    for (k, shape_part) in shape.parts().iter().enumerate() {
        let node = node_named(json, &format!("{name}:shape:{k}"));
        assert_eq!(parents.get(&node), Some(&root));
        let pivot = json["nodes"][node]
            .get("translation")
            .map_or(vec![0.0; 3], list_f32);
        assert_eq!(pivot, shape_part.pivot);
        // The shape part's mesh, or one per frame of its flipbook on child nodes.
        let mut meshes: Vec<usize> = json["nodes"][node].get("mesh").map(index).into_iter().collect();
        meshes.extend(
            parents
                .iter()
                .filter(|&(_, &parent)| parent == node)
                .map(|(&child, _)| index(&json["nodes"][child]["mesh"])),
        );
        assert!(!meshes.is_empty(), "shape part {k} draws no mesh");
        let source = &shape.mesh_asset().meshes()[shape_part.mesh];
        for (primitive, stored) in meshes
            .iter()
            .flat_map(|&mesh| list(&json["meshes"][mesh], "primitives"))
            .zip(source.primitives.iter().cycle())
        {
            let count =
                |accessor: &Value| json["accessors"][index(accessor)]["count"].as_u64().unwrap() as usize;
            assert_eq!(
                count(&primitive["attributes"]["POSITION"]),
                stored.positions.len()
            );
            if let Some(progressive) = &stored.progressive {
                let lowest = progressive.lowest().active_indices().len();
                assert!(
                    count(&primitive["indices"]) > lowest,
                    "part {k} is not at full detail"
                );
            }
            materials.push(index(&primitive["material"]));
        }
    }
    for &material in &materials {
        let material = &json["materials"][material];
        assert_eq!(
            material["emissiveFactor"],
            serde_json::json!([1.0, 1.0, 1.0]),
            "{material:#}"
        );
        assert_eq!(material["doubleSided"], true);
        let blends = part.common.state & 1 != 0;
        assert_eq!(material["alphaMode"], "BLEND", "blending {blends}");
        assert_eq!(
            material["emissiveTexture"]["extensions"]["KHR_texture_transform"]["offset"],
            serde_json::json!([0.0, 0.0]),
            "{material:#}"
        );
    }
    let used: Vec<&str> = list(json, "extensionsUsed")
        .iter()
        .map(|used| used.as_str().unwrap())
        .collect();
    assert!(
        used.contains(&"KHR_texture_transform") && used.contains(&"KHR_animation_pointer"),
        "{used:?}"
    );

    // In each clip: the scroll over its length, and the root at the shape frame the part's clock reaches.
    let table = crate::dressing::read_clips(&package.resolver, &fixtures_descriptor(&package)).unwrap();
    let animation = shape.animation().expect("the synthetic shape's root is animated");
    let count = animation.effect_frame_count();
    let bind = cs_formats::shape::Transform {
        translation: part.common.offset,
        ..shape.bind_transform()
    };
    let looping = mesh_part.flags & 1 != 0;
    for clip in list(json, "animations") {
        let slot = clip["name"].as_str().unwrap();
        let length = clip_length(table.get(table.index_of(slot).unwrap()).unwrap());
        for &material in &materials {
            let pointer =
                format!("/materials/{material}/emissiveTexture/extensions/KHR_texture_transform/offset");
            let target = serde_json::json!({
                "path": "pointer",
                "extensions": { "KHR_animation_pointer": { "pointer": pointer } },
            });
            for time in [0.0, 0.4, length] {
                let offset = channel_at(&gltf, clip, &target, time);
                let expected = mesh_part.uv_scroll.map(|speed| speed * time);
                assert!(
                    (offset[0] - expected[0]).abs() < 1e-5 && (offset[1] - expected[1]).abs() < 1e-5,
                    "{slot} at {time} s scrolls {offset:?}, not {expected:?}"
                );
            }
        }
        for time in [0.0, 0.37, 0.7, 0.93].map(|time| time * length) {
            // The part's shape frame: rate × clock, wrapping to −1 after the last frame (FXR-051).
            let mut frame = mesh_part.shape_rate * time;
            if frame > count - 1.0 {
                assert!(looping);
                frame -= ((frame + 1.0) / count).floor() * count;
            }
            let expected = animation.sample_effect_frame(bind, frame);
            let at = |path: &str| {
                channel_at(
                    &gltf,
                    clip,
                    &serde_json::json!({ "node": root, "path": path }),
                    time,
                )
            };
            let close = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 2e-3);
            let rotation = Quat::from_slice(&at("rotation")).normalize();
            let expected_rotation = Quat::from_array(expected.rotation).normalize();
            assert!(
                close(&at("translation"), &expected.translation)
                    && close(&at("scale"), &expected.scale)
                    && rotation.dot(expected_rotation).abs() > 1.0 - 1e-5,
                "{slot} at {time} s (frame {frame} of {count}): the root is {:?} {rotation:?} {:?}, not {expected:?}",
                at("translation"),
                at("scale")
            );
        }
    }
    assert!(
        mesh_part.shape_rate * 0.7 > count,
        "the times do not reach the shape's loop"
    );
}

fn fixtures_descriptor(package: &Package) -> cs_formats::character::descriptor::Character {
    let bytes = read_kind(
        &package.resolver,
        &CHARACTER.parse().unwrap(),
        AssetKind::Character,
    )
    .unwrap();
    descriptor::parse(&bytes).unwrap()
}

// ENG-166 (Q-1860, Q-1861): an alpha test `greater` than r exports as MASK with the cut-off (r + 0.5) ÷ 255, so that
// under glTF's `alpha >= cutoff` an 8-bit alpha passes exactly when the engine's `alpha > reference` passes: alpha r
// fails and r + 1 passes. `greater_equal` r is MASK with the cut-off (r − 0.5) ÷ 255, agreeing with the engine's
// `alpha >= reference` for every alpha, and plain OPAQUE for r = 0, which every alpha passes. Another comparison is
// OPAQUE with the test in `extras`; `always` and a disabled test are plain OPAQUE.
#[test]
fn eng_166_an_alpha_test_greater_is_a_mask_cut_off_half_a_step_above_its_reference() {
    use cs_formats::mesh::{AlphaTest, Comparison, Material};
    let package = package();
    let never = || false;
    let mut exporter = super::scene::Exporter::new(&package.resolver, &package.profile, &never);
    let tested = |exporter: &mut super::scene::Exporter<'_>, test: AlphaTest| {
        let mut material = Material::default();
        material.alpha_test = Some(test);
        let index = exporter.material("tested", &material, None).unwrap();
        exporter.glb.materials[index].clone()
    };
    // References of 8-bit alphas 0, 100 and 127, and one between two of them.
    for (reference, r) in [
        (0.0f32, 0u8),
        (100.0 / 255.0, 100),
        (127.0 / 255.0, 127),
        (0.5, 127),
    ] {
        let material = tested(&mut exporter, AlphaTest::Compare(Comparison::Greater, reference));
        assert_eq!(material["alphaMode"], "MASK", "{material:#}");
        let cutoff = material["alphaCutoff"].as_f64().unwrap();
        assert!(
            (cutoff - (f64::from(r) + 0.5) / 255.0).abs() < 1e-12,
            "greater {reference}: the cut-off is {cutoff}, not ({r} + 0.5) ÷ 255"
        );
        let passes_in_file = |alpha: u8| f64::from(alpha) / 255.0 >= cutoff;
        assert!(
            !passes_in_file(r) && passes_in_file(r + 1),
            "greater {reference}: alpha {r} must fail and {} pass under cut-off {cutoff}",
            r + 1
        );
        for alpha in 0..=255u8 {
            let passes_in_engine = f32::from(alpha) / 255.0 > reference;
            assert_eq!(
                passes_in_file(alpha),
                passes_in_engine,
                "greater {reference}: alpha {alpha} under cut-off {cutoff}"
            );
        }
    }
    // greater_equal: the lowest passing 8-bit alpha r of references at, between and at the ends of the steps.
    for (reference, r) in [
        (1.0f32 / 255.0, 1u8),
        (100.0 / 255.0, 100),
        (127.0 / 255.0, 127),
        (0.5, 128),
        (1.0, 255),
    ] {
        let material = tested(
            &mut exporter,
            AlphaTest::Compare(Comparison::GreaterEqual, reference),
        );
        assert_eq!(material["alphaMode"], "MASK", "{material:#}");
        assert!(
            material.pointer("/extras/cs_alpha_test").is_none(),
            "{material:#}"
        );
        let cutoff = material["alphaCutoff"].as_f64().unwrap();
        assert!(
            (cutoff - (f64::from(r) - 0.5) / 255.0).abs() < 1e-12,
            "greater_equal {reference}: the cut-off is {cutoff}, not ({r} − 0.5) ÷ 255"
        );
        for alpha in 0..=255u8 {
            let passes_in_engine = f32::from(alpha) / 255.0 >= reference;
            assert_eq!(
                f64::from(alpha) / 255.0 >= cutoff,
                passes_in_engine,
                "greater_equal {reference}: alpha {alpha} under cut-off {cutoff}"
            );
        }
    }
    let plain = |material: &Value| {
        assert_eq!(material["alphaMode"], "OPAQUE", "{material:#}");
        assert!(material.get("alphaCutoff").is_none(), "{material:#}");
        assert!(
            material.pointer("/extras/cs_alpha_test").is_none(),
            "{material:#}"
        );
    };
    plain(&tested(
        &mut exporter,
        AlphaTest::Compare(Comparison::GreaterEqual, 0.0),
    ));
    plain(&tested(
        &mut exporter,
        AlphaTest::Compare(Comparison::Always, 0.5),
    ));
    plain(&tested(&mut exporter, AlphaTest::Disabled));
    for (comparison, name) in [
        (Comparison::Less, "less"),
        (Comparison::Equal, "equal"),
        (Comparison::NotEqual, "not_equal"),
    ] {
        let other = tested(&mut exporter, AlphaTest::Compare(comparison, 0.5));
        assert_eq!(other["alphaMode"], "OPAQUE", "{other:#}");
        assert!(other.get("alphaCutoff").is_none());
        assert_eq!(other["extras"]["cs_alpha_test"], format!("{name} 0.5"));
    }
}

/// The texels of a 10 × 10 texture whose alphas are `translucent` texels alternating 16 and 239 (the ends of Q-2203's
/// truly translucent range), then alternating 0 and 255 for the rest.
fn tenths(translucent: usize) -> Vec<u8> {
    (0..100)
        .map(|at| match (at < translucent, at % 2 == 0) {
            (true, true) => 16,
            (true, false) => 239,
            (false, true) => 0,
            (false, false) => 255,
        })
        .flat_map(|alpha| [200, 120, 40, alpha])
        .collect()
}

/// The 10 × 10 RGBA8 textures of [`alpha_textured`]: their name and texels.
fn alpha_textures() -> [(&'static str, Vec<u8>); 6] {
    let all = |alpha: u8| [200, 120, 40, alpha].repeat(100);
    // 90 texels at 15 or 240, just outside the translucent range, and 10 at 255.
    let ends: Vec<u8> = (0..100)
        .map(|at| match at % 10 {
            0 => 255,
            odd if odd % 2 == 1 => 15,
            _ => 240,
        })
        .flat_map(|alpha| [200, 120, 40, alpha])
        .collect();
    [
        ("solid", all(255)),
        ("soft", all(128)),
        ("hard", tenths(0)),
        ("tenth", tenths(10)),
        ("over_tenth", tenths(11)),
        ("ends", ends),
    ]
}

/// The texture asset of [`alpha_textured`]'s texture `name`.
fn alpha_texture(name: &str) -> String {
    format!("textures/export_alpha_{name}.ktx2")
}

/// The synthetic package with [`alpha_textures`] beside it.
fn alpha_textured(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::dressed(path)?;
    for (name, texels) in alpha_textures() {
        std::fs::write(
            path.join(alpha_texture(name)),
            ktx2(10, 10, Payload::Native(PixelFormat::Rgba8), &texels, false),
        )?;
    }
    Ok(())
}

/// The glTF material that `exporter` writes for a material drawing texture `texture` (none for `None`) with `blend`,
/// alpha test `test` and `two_sided`, glowing as `glowing`.
fn blended_material(
    exporter: &mut super::scene::Exporter<'_>,
    texture: Option<&str>,
    blend: cs_formats::mesh::Blend,
    test: Option<cs_formats::mesh::AlphaTest>,
    two_sided: bool,
    glowing: Option<super::material::Glowing>,
) -> Value {
    use cs_formats::mesh::{Material, TextureSource};
    let mut material = Material::default();
    material.texture = texture.map_or(TextureSource::None, |name| {
        TextureSource::Single(alpha_texture(name))
    });
    material.blend = blend;
    material.alpha_test = test;
    material.two_sided = two_sided;
    let index = exporter.material("blended", &material, glowing).unwrap();
    exporter.glb.materials[index].clone()
}

/// Source-alpha, inverse-source-alpha blending: `cs_blend` `"alpha"`.
const ALPHA_BLEND: cs_formats::mesh::Blend = cs_formats::mesh::Blend::Factors {
    src: cs_formats::mesh::BlendFactor::SrcAlpha,
    dst: cs_formats::mesh::BlendFactor::InvSrcAlpha,
};

/// The glTF material of an `alpha`-blended part drawing [`alpha_textured`]'s texture `name`, one-sided or two-sided,
/// checked to say `cs_blend` `"alpha"` with its factors and to be two-sided exactly when the part is.
fn alpha_blended_part(package: &Package, name: &str, two_sided: bool) -> Value {
    let never = || false;
    let mut exporter = super::scene::Exporter::new(&package.resolver, &package.profile, &never);
    let material = blended_material(&mut exporter, Some(name), ALPHA_BLEND, None, two_sided, None);
    assert_eq!(material["extras"]["cs_blend"], "alpha", "{name}: {material:#}");
    assert_eq!(
        material["extras"]["cs_blend_factors"],
        serde_json::json!(["src_alpha", "inv_src_alpha"]),
        "{name}: {material:#}"
    );
    assert!(
        material
            .pointer("/pbrMetallicRoughness/baseColorTexture")
            .is_some(),
        "{name}'s texture does not read: {material:#}"
    );
    assert_eq!(
        material.get("doubleSided").is_some_and(|sided| sided == true),
        two_sided,
        "{name}: {material:#}"
    );
    material
}

// ENG-166 (Q-2203): an `alpha`-blended part whose base texture's alpha is 255 at every texel exports as OPAQUE, with no
// cut-off, `cs_blend` `"alpha"` still in its `extras` and two-sided only when the part is; texels all 254, or all just
// outside the translucent range, are not opaque.
#[test]
fn eng_166_an_alpha_blended_part_with_an_opaque_texture_is_opaque() {
    let package = package_from(alpha_textured);
    for two_sided in [false, true] {
        let material = alpha_blended_part(&package, "solid", two_sided);
        assert_eq!(material["alphaMode"], "OPAQUE", "{material:#}");
        assert!(material.get("alphaCutoff").is_none(), "{material:#}");
    }
    let ends = alpha_blended_part(&package, "ends", false);
    assert_ne!(ends["alphaMode"], "OPAQUE", "{ends:#}");
}

// ENG-166 (Q-2203): an `alpha`-blended part with more than 10% of its texels at an alpha from 16 to 239 (all of them,
// or 11 of 100 at the range's ends) exports as BLEND with `cs_blend` `"alpha"` and no cut-off.
#[test]
fn eng_166_an_alpha_blended_part_with_over_a_tenth_translucent_texels_is_blend() {
    let package = package_from(alpha_textured);
    for name in ["soft", "over_tenth"] {
        for two_sided in [false, true] {
            let material = alpha_blended_part(&package, name, two_sided);
            assert_eq!(material["alphaMode"], "BLEND", "{name}: {material:#}");
            assert!(material.get("alphaCutoff").is_none(), "{material:#}");
        }
    }
}

// ENG-166 (Q-2203): an `alpha`-blended part with texels mostly at alpha 0 or 255 and at most 10% from 16 to 239 (none,
// exactly 10 of 100, or 90 of 100 at 15 and 240, just outside the range) exports as MASK with cut-off 0.5 and
// `cs_blend` `"alpha"`.
#[test]
fn eng_166_an_alpha_blended_part_with_at_most_a_tenth_translucent_texels_is_a_mask_at_half() {
    let package = package_from(alpha_textured);
    for name in ["hard", "tenth", "ends"] {
        for two_sided in [false, true] {
            let material = alpha_blended_part(&package, name, two_sided);
            assert_eq!(material["alphaMode"], "MASK", "{name}: {material:#}");
            assert_eq!(material["alphaCutoff"], 0.5, "{name}: {material:#}");
        }
    }
}

// ENG-166 (Q-2203): an `alpha`-blended part whose diffuse alpha is below 1 exports as BLEND whatever its texture's
// alpha (opaque, cut-out or translucent), keeping its diffuse alpha in `baseColorFactor`; at exactly 1 the texture
// decides; an alpha test still decides first.
#[test]
fn eng_166_an_alpha_blended_part_with_a_diffuse_alpha_below_one_is_blend() {
    use cs_formats::mesh::{AlphaTest, Comparison, Material, TextureSource};
    let package = package_from(alpha_textured);
    let never = || false;
    let part = |name: &str, alpha: f32, test: Option<AlphaTest>| {
        let mut exporter = super::scene::Exporter::new(&package.resolver, &package.profile, &never);
        let mut material = Material::default();
        material.texture = TextureSource::Single(alpha_texture(name));
        material.blend = ALPHA_BLEND;
        material.alpha_test = test;
        material.diffuse[3] = alpha;
        let index = exporter.material("blended", &material, None).unwrap();
        exporter.glb.materials[index].clone()
    };
    for name in ["solid", "hard", "soft"] {
        let material = part(name, 0.5, None);
        assert_eq!(material["alphaMode"], "BLEND", "{name}: {material:#}");
        assert!(material.get("alphaCutoff").is_none(), "{name}: {material:#}");
        assert_eq!(material["extras"]["cs_blend"], "alpha", "{name}: {material:#}");
        assert_eq!(
            material["pbrMetallicRoughness"]["baseColorFactor"][3], 0.5,
            "{name}: {material:#}"
        );
    }
    let almost = part("solid", 0.99, None);
    assert_eq!(almost["alphaMode"], "BLEND", "{almost:#}");
    let whole = part("solid", 1.0, None);
    assert_eq!(whole["alphaMode"], "OPAQUE", "{whole:#}");
    let tested = part("soft", 0.5, Some(AlphaTest::Compare(Comparison::Greater, 0.5)));
    assert_eq!(tested["alphaMode"], "MASK", "{tested:#}");
}

// ENG-166 (Q-1860, Q-2203): the texture's alpha decides only for an `alpha`-blended part with a texture that reads and
// no alpha test: a glow or effect material is BLEND and two-sided even with an opaque texture; an additive part is
// BLEND; an alpha test `greater` decides as it does on an unblended part, whatever the texture; an `alpha`-blended
// part with no texture is BLEND. Each keeps `cs_blend`.
#[test]
fn eng_166_a_glow_an_additive_part_and_an_alpha_tested_part_keep_their_alpha_mode() {
    use super::material::Glowing;
    use cs_formats::mesh::{AlphaTest, Blend, BlendFactor, Comparison};
    let package = package_from(alpha_textured);
    let never = || false;
    let mut exporter = super::scene::Exporter::new(&package.resolver, &package.profile, &never);
    let mut material =
        |texture, blend, test, glowing| blended_material(&mut exporter, texture, blend, test, false, glowing);
    for name in ["solid", "hard"] {
        let glow = material(Some(name), ALPHA_BLEND, None, Some(Glowing::Effect));
        assert_eq!(glow["alphaMode"], "BLEND", "{name}: {glow:#}");
        assert_eq!(glow["doubleSided"], true, "{name}: {glow:#}");
        assert_eq!(glow["extras"]["cs_blend"], "alpha", "{name}: {glow:#}");
        let additive = Blend::Factors {
            src: BlendFactor::SrcAlpha,
            dst: BlendFactor::One,
        };
        let added = material(Some(name), additive, None, None);
        assert_eq!(added["alphaMode"], "BLEND", "{name}: {added:#}");
        assert_eq!(added["extras"]["cs_blend"], "add", "{name}: {added:#}");
    }
    for name in ["solid", "soft", "hard"] {
        let tested = material(
            Some(name),
            ALPHA_BLEND,
            Some(AlphaTest::Compare(Comparison::Greater, 0.5)),
            None,
        );
        assert_eq!(tested["alphaMode"], "MASK", "{name}: {tested:#}");
        let cutoff = tested["alphaCutoff"].as_f64().unwrap();
        assert!(
            (cutoff - 127.5 / 255.0).abs() < 1e-12,
            "{name}: the cut-off is {cutoff}, not (127 + 0.5) ÷ 255"
        );
        assert_eq!(tested["extras"]["cs_blend"], "alpha", "{name}: {tested:#}");
    }
    let untextured = material(None, ALPHA_BLEND, None, None);
    assert_eq!(untextured["alphaMode"], "BLEND", "{untextured:#}");
    assert_eq!(untextured["extras"]["cs_blend"], "alpha", "{untextured:#}");
}

// ENG-166 (Q-1860): a channel whose first key is after the clip's start has the rest value at 0 and again 1 ms before
// that key, then the key; one whose first key is before the clip's start has no such hold.
#[test]
fn eng_166_a_channel_keyed_after_the_clip_start_holds_its_rest_value_until_1_ms_before_its_first_key() {
    let package = package_from(late_keys);
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let skeleton = package.skeleton();
    let keys = |clip: &str, joint: &str, path: &str| {
        let animation = list(json, "animations")
            .iter()
            .find(|animation| animation["name"] == clip)
            .unwrap();
        let node = node_named(json, joint);
        let channel = list(animation, "channels")
            .iter()
            .find(|channel| channel["target"]["node"] == node && channel["target"]["path"] == path)
            .unwrap_or_else(|| panic!("{clip} does not animate {joint}'s {path}"));
        let sampler = &animation["samplers"][index(&channel["sampler"])];
        let times: Vec<f32> = gltf
            .read(index(&sampler["input"]))
            .iter()
            .map(|t| t[0] as f32)
            .collect();
        let values: Vec<Vec<f32>> = gltf
            .read(index(&sampler["output"]))
            .iter()
            .map(|value| value.iter().map(|&v| v as f32).collect())
            .collect();
        (times, values)
    };
    let joint = |name: &str| {
        skeleton
            .joints()
            .iter()
            .find(|joint| joint.name.as_deref() == Some(name))
            .unwrap()
            .rest
    };
    let walk_start = 1.0f32;
    for (name, path, first, rest) in [
        (
            "pelvis",
            "translation",
            LATE_PELVIS,
            joint("pelvis").translation.to_vec(),
        ),
        ("spine:scale", "scale", LATE_SPARSE, joint("spine").scale.to_vec()),
        (
            "head",
            "rotation",
            LATE_SPARSE,
            Quat::from_array(joint("head").rotation)
                .normalize()
                .to_array()
                .to_vec(),
        ),
    ] {
        let (times, values) = keys("walk", name, path);
        let key = first - walk_start;
        assert!(times.len() >= 4, "{name}'s {path}: {times:?} {values:?}");
        assert_eq!(times[0], 0.0);
        assert!(
            (times[1] - (key - 0.001)).abs() < 1e-6 && (times[2] - key).abs() < 1e-6,
            "{name}'s {path} in walk: keys at {:?}, not 0, {} and {key}",
            &times[..3],
            key - 0.001
        );
        let close = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6);
        assert!(
            close(&values[0], &rest) && close(&values[1], &rest),
            "{name}'s {path} does not hold its rest value {rest:?}: {:?}",
            &values[..2]
        );
        assert!(
            !close(&values[2], &rest),
            "{name}'s {path} is at rest at its first key"
        );
        // `attack` starts after the first key: no hold.
        let (times, _) = keys("attack", name, path);
        assert!(
            times.get(1).is_none_or(|&second| second > 0.01),
            "{name}'s {path} in attack holds: {times:?}"
        );
    }
}

/// A one-level 2 × 1 RGBA8 KTX2 of `texels` in `colour_space`.
fn rgba8_in(colour_space: ColorSpace, texels: &[u8; 8]) -> Vec<u8> {
    texture::write(&WriteTexture {
        info: TextureInfo {
            width: 2,
            height: 1,
            shape: TextureShape::D2,
            payload: Payload::Native(PixelFormat::Rgba8),
            color_space: colour_space,
            color_primaries: 1,
            premultiplied_alpha: false,
            metadata: Metadata::default(),
        },
        supercompression: Supercompression::None,
        levels: &[texels],
        global_data: &[],
    })
    .unwrap()
}

/// The texels of [`coloured`]'s two textures: linear 0, 64, 128 and 255 with alpha 77 and 200.
const COLOURED: [u8; 8] = [0, 64, 128, 77, 255, 128, 64, 200];

/// The synthetic package with the same texels in a linear texture and in an sRGB one.
fn coloured(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::dressed(path)?;
    std::fs::write(
        path.join("textures/export_linear.ktx2"),
        rgba8_in(ColorSpace::Linear, &COLOURED),
    )?;
    std::fs::write(
        path.join("textures/export_srgb.ktx2"),
        rgba8_in(ColorSpace::Srgb, &COLOURED),
    )?;
    Ok(())
}

// ENG-166 (Q-1860): a texture the package marks linear is written as the sRGB encoding of its texels (red, green and
// blue; alpha untouched), as glTF reads base-colour and emissive textures; an sRGB texture is written as it is; the
// image's `extras` record the package's colour space.
#[test]
fn eng_166_a_linear_texture_is_written_in_srgb() {
    let package = package_from(coloured);
    let encode = |byte: u8| {
        let linear = f64::from(byte) / 255.0;
        let srgb = if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        (srgb * 255.0).round() as u8
    };
    assert_eq!(encode(128), 188, "linear 0.5 is sRGB 188");
    let linear = super::texture::png(&package.resolver, "textures/export_linear.ktx2").unwrap();
    assert_eq!(linear.extras["cs_colour_space"], "linear");
    let (_, _, texels) = png_texels(&linear.bytes);
    let expected: Vec<[u8; 4]> = COLOURED
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[r, g, b, a]| [encode(r), encode(g), encode(b), a])
        .collect();
    assert_eq!(expected[0], [0, 137, 188, 77]);
    for (texel, expected) in texels.iter().zip(&expected) {
        assert!(
            near(*texel, *expected, 1),
            "the linear texture's texel is {texel:?}, not the sRGB encoding {expected:?}"
        );
    }
    let srgb = super::texture::png(&package.resolver, "textures/export_srgb.ktx2").unwrap();
    assert_eq!(srgb.extras["cs_colour_space"], "srgb");
    let (_, _, texels) = png_texels(&srgb.bytes);
    assert_eq!(texels, COLOURED.as_chunks::<4>().0, "the sRGB texture changed");
}

/// The value of node `node`'s scale in animation `animation` at `time`, and whether its sampler is `STEP`.
fn scale_at(gltf: &Gltf, animation: &Value, node: usize, time: f32) -> (f32, bool) {
    let target = serde_json::json!({ "node": node, "path": "scale" });
    let channel = list(animation, "channels")
        .iter()
        .find(|channel| channel["target"] == target)
        .unwrap_or_else(|| panic!("{} does not scale node {node}", animation["name"]));
    let step = animation["samplers"][index(&channel["sampler"])]["interpolation"] == "STEP";
    let value = channel_at(gltf, animation, &target, time);
    assert!(
        value.iter().all(|&v| v == value[0]),
        "node {node}'s scale {value:?} is not uniform"
    );
    (value[0], step)
}

/// Times through each clip, none on a frame boundary of a 30 frames a second flipbook.
fn flipbook_times(length: f32) -> Vec<f32> {
    (0..(length * 30.0) as u32)
        .map(|frame| (frame as f32 + 0.4) / 30.0)
        .collect()
}

// ENG-166 (Q-1860, FXR-040, FXR-085): the two-frame glow flipbook is one mesh per frame, each with its frame's texture,
// under every layer; STEP scale keys show exactly one frame of each layer at a time, the frame the engine draws then
// (the skin part's frame index plus the layer's frame offset), over each clip's length.
#[test]
fn eng_166_a_glow_flipbook_is_a_mesh_per_frame_shown_in_turn_by_step_scale_keys() {
    let package = package_from(glowing);
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let parents = gltf.parents();
    let boards = effect::read(
        &package
            .resolver
            .read(&"fx/boards.cseffect".parse().unwrap())
            .unwrap(),
    )
    .unwrap();
    let common = &boards.parts[0].common;
    assert_eq!(common.frames.len(), 2, "the synthetic glow's flipbook changed");
    assert!(common.frame_rate > 0.0);

    let mut meshes = std::collections::BTreeSet::new();
    let mut layers = Vec::new();
    for (layer, offset) in [(0, 0usize), (1, 1)] {
        let node = node_named(json, &format!("glow:right:{layer}"));
        assert!(json["nodes"][node].get("mesh").is_none());
        let frames: Vec<usize> = (0..2)
            .map(|frame| {
                let shown = node_named(json, &format!("glow:right:{layer}:frame:{frame}"));
                assert_eq!(parents.get(&shown), Some(&node));
                meshes.insert(index(&json["nodes"][shown]["mesh"]));
                let material = material_of(json, shown);
                let texture = index(&material["emissiveTexture"]["index"]);
                let image = index(&json["textures"][texture]["source"]);
                assert_eq!(
                    json["images"][image]["name"],
                    format!("textures/seq_frame_{frame}.ktx2"),
                    "layer {layer}'s frame {frame} has another frame's texture"
                );
                shown
            })
            .collect();
        layers.push((frames, offset));
    }
    assert_eq!(meshes.len(), 2, "not one mesh per frame: {meshes:?}");

    let table = crate::dressing::read_clips(&package.resolver, &fixtures_descriptor(&package)).unwrap();
    for animation in list(json, "animations") {
        let name = animation["name"].as_str().unwrap();
        let length = clip_length(table.get(table.index_of(name).unwrap()).unwrap());
        let times = flipbook_times(length);
        assert!(times.len() > 20, "{name} is too short to flip: {length} s");
        for (frames, offset) in &layers {
            for &time in &times {
                let engine = cs_world::effects::part::board_frame(common, time)
                    .map(|frame| (frame + offset) % common.frames.len());
                let shown: Vec<usize> = frames
                    .iter()
                    .enumerate()
                    .filter(|&(_, &node)| {
                        let (scale, step) = scale_at(&gltf, animation, node, time);
                        assert!(step, "{name}: node {node}'s scale is not STEP");
                        assert!(scale == 0.0 || scale == 1.0, "{name} at {time} s: scale {scale}");
                        scale == 1.0
                    })
                    .map(|(frame, _)| frame)
                    .collect();
                assert_eq!(
                    shown,
                    engine.into_iter().collect::<Vec<_>>(),
                    "{name} at {time} s (offset {offset}): the file shows {shown:?}, the engine {engine:?}"
                );
            }
        }
    }
}

/// The synthetic package with a 33-frame glow flipbook.
fn long_flipbook(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::dressed(path)?;
    let file = path.join("fx/boards.cseffect");
    let mut boards = effect::read(&std::fs::read(&file)?)?;
    let skin = &mut boards.parts[0].common;
    skin.frames = (0..33)
        .map(|frame| Some(format!("textures/seq_frame_{}.ktx2", frame % 3)))
        .collect();
    std::fs::write(&file, effect::write(&boards)?)?;
    Ok(())
}

// ENG-166 (Q-1860): a glow flipbook of 33 frames, more than 32, draws its first frame on the layer's own mesh, with no
// frame nodes or STEP channels, and its frame list in the layer's `extras`.
#[test]
fn eng_166_a_glow_flipbook_over_32_frames_shows_its_first_frame() {
    let package = package_from(long_flipbook);
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let glow = node_named(json, "glow:right:0");
    let material = material_of(json, glow);
    let texture = index(&material["emissiveTexture"]["index"]);
    let image = index(&json["textures"][texture]["source"]);
    assert_eq!(json["images"][image]["name"], "textures/seq_frame_0.ktx2");
    let extras = &json["nodes"][glow]["extras"];
    assert_eq!(list(extras, "cs_frames").len(), 33);
    assert_eq!(extras["cs_frames_shown"], "first");
    assert!(
        !list(json, "nodes")
            .iter()
            .any(|node| node["name"].as_str().unwrap().starts_with("glow:right:0:frame:")),
        "a 33-frame flipbook has frame nodes"
    );
    for animation in list(json, "animations") {
        for channel in list(animation, "channels") {
            let target = channel["target"]["node"]
                .as_u64()
                .map(|node| &json["nodes"][node as usize]["name"]);
            assert!(
                target.is_none_or(|name| !name.as_str().unwrap().starts_with("glow:")
                    || channel["target"]["path"] != "scale"),
                "a 33-frame flipbook is animated: {channel}"
            );
        }
    }
}

// ENG-166 (Q-1860, FXR-050, FXR-052): an effect mesh shape part whose material has a flipbook of up to 32 frame
// textures is one mesh per frame under the shape part's node, shown in turn by STEP scale keys on the effect part's
// clock (floor(t × frame_rate), looping with `loop_frames`).
#[test]
fn eng_166_an_effect_mesh_flipbook_is_a_mesh_per_frame_shown_in_turn() {
    let package = package();
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let parents = gltf.parents();
    let boards = effect::read(
        &package
            .resolver
            .read(&"fx/boards.cseffect".parse().unwrap())
            .unwrap(),
    )
    .unwrap();
    let (part, common) = boards
        .parts
        .iter()
        .enumerate()
        .find_map(|(index, part)| matches!(part.kind, PartKind::Mesh(_)).then_some((index, &part.common)))
        .unwrap();
    // The synthetic shape's third part flips three frame textures.
    let shape = format!("fx:fx/boards.cseffect:{part}:shape:2");
    let node = node_named(json, &shape);
    assert!(json["nodes"][node].get("mesh").is_none());
    let count = 3;
    let frames: Vec<usize> = (0..count)
        .map(|frame| {
            let shown = node_named(json, &format!("{shape}:frame:{frame}"));
            assert_eq!(parents.get(&shown), Some(&node));
            let material = material_of(json, shown);
            let texture = index(&material["emissiveTexture"]["index"]);
            let image = index(&json["textures"][texture]["source"]);
            assert_eq!(
                json["images"][image]["name"],
                format!("textures/seq_frame_{frame}.ktx2")
            );
            shown
        })
        .collect();
    assert!(common.frame_rate > 0.0 && common.frame_flags & 1 != 0);
    let table = crate::dressing::read_clips(&package.resolver, &fixtures_descriptor(&package)).unwrap();
    for animation in list(json, "animations") {
        let name = animation["name"].as_str().unwrap();
        let length = clip_length(table.get(table.index_of(name).unwrap()).unwrap());
        for time in flipbook_times(length) {
            // FXR-050: the flip-book index j = t × frame_rate, the frame floor(j) mod N with `loop_frames`.
            let engine = (time * common.frame_rate).floor().rem_euclid(count as f32) as usize;
            let shown: Vec<usize> = frames
                .iter()
                .enumerate()
                .filter(|&(_, &node)| {
                    let (scale, step) = scale_at(&gltf, animation, node, time);
                    assert!(step, "{name}: node {node}'s scale is not STEP");
                    scale == 1.0
                })
                .map(|(frame, _)| frame)
                .collect();
            assert_eq!(shown, [engine], "{name} at {time} s");
        }
    }
}

/// The materials of the glow's layers (`glow:right:…`, one per frame of its flipbook) and of the effect plug's mesh
/// part's shape parts (`fx:…:shape:…`, every frame's), by name.
fn effect_materials(json: &Value) -> (Vec<&Value>, Vec<&Value>) {
    let named = |prefix: &str| -> Vec<&Value> {
        list(json, "materials")
            .iter()
            .filter(|material| material["name"].as_str().unwrap().starts_with(prefix))
            .collect()
    };
    let glow = named("glow:right:");
    let mesh = named(&format!("fx:{}:", fixtures::BOARDS));
    let names = |materials: &[&Value]| -> Vec<String> {
        materials
            .iter()
            .map(|material| material["name"].as_str().unwrap().to_owned())
            .collect()
    };
    // The glow's two-frame flipbook, and the synthetic shape's parts, its third flipping three frames.
    assert_eq!(
        names(&glow),
        ["glow:right:frame:0", "glow:right:frame:1"],
        "the glow's materials changed"
    );
    let mesh_names = names(&mesh);
    assert!(
        mesh_names.iter().any(|name| name.ends_with(":shape:0"))
            && mesh_names.iter().any(|name| name.ends_with(":shape:2:frame:2")),
        "the effect mesh's materials changed: {mesh_names:?}"
    );
    (glow, mesh)
}

/// Asserts that every one of `materials` is BLEND with `cs_blend` `kind` and the blend factors `factors`.
fn assert_blend(materials: &[&Value], kind: &str, factors: Option<[&str; 2]>) {
    for material in materials {
        assert_eq!(material["alphaMode"], "BLEND", "{material:#}");
        let extras = &material["extras"];
        assert_eq!(extras["cs_blend"], kind, "{material:#}");
        assert_eq!(
            extras.get("cs_blend_factors"),
            factors.map(|factors| serde_json::json!(factors)).as_ref(),
            "{material:#}"
        );
    }
}

// ENG-166 (Q-1860, FXR-085): a glow and an effect mesh that blend additively (the state's blend bit set, destination
// factor one) carry `"cs_blend": "add"` and their factors on the material of every frame of the glow's flipbook and
// of every shape part of the effect mesh, frames included.
#[test]
fn eng_166_an_additive_glow_and_effect_mesh_carry_cs_blend_add() {
    let package = package_from(fixtures::additive);
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let (glow, mesh) = effect_materials(&gltf.json);
    assert_blend(&glow, "add", Some(["src_alpha", "one"]));
    assert_blend(&mesh, "add", Some(["src_alpha", "one"]));
}

/// [`fixtures::dressed`] with its glow and effect mesh alpha-blended (source alpha, destination inverse source alpha).
fn alpha_blended(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    fixtures::reblended(
        path,
        cs_formats::mesh::BlendFactor::SrcAlpha,
        cs_formats::mesh::BlendFactor::InvSrcAlpha,
    )
}

// ENG-166 (Q-1860): every glow and effect material is BLEND with `cs_blend`: `"none"` and no factors when the effect
// part's blend bit is clear (the synthetic package's effect, which the engine draws unblended), `"alpha"` and its
// factors when it is set with a destination factor other than one. A material that is neither a glow nor an effect
// says `cs_blend` only when it blends, never `"none"`; it is BLEND when it blends additively, and when it is not
// BLEND it blends `"alpha"` (Q-2203: by its texture's alpha) or not at all.
#[test]
fn eng_166_every_glow_and_effect_material_carries_cs_blend() {
    for (build, kind, factors) in [
        (fixtures::dressed as Build, "none", None),
        (alpha_blended, "alpha", Some(["src_alpha", "inv_src_alpha"])),
    ] {
        let package = package_from(build);
        let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
        let json = &gltf.json;
        let (glow, mesh) = effect_materials(json);
        assert_blend(&glow, kind, factors);
        assert_blend(&mesh, kind, factors);
        let effect = |material: &Value| {
            glow.iter()
                .chain(&mesh)
                .any(|other| std::ptr::eq(*other, material))
        };
        let others: Vec<&Value> = list(json, "materials")
            .iter()
            .filter(|material| !effect(material))
            .collect();
        assert!(!others.is_empty(), "the package has only effect materials");
        for material in others {
            let extras = &material["extras"];
            match extras.get("cs_blend") {
                None => assert_ne!(material["alphaMode"], "BLEND", "{material:#}"),
                Some(blend) => assert!(
                    (blend == "add" && material["alphaMode"] == "BLEND" || blend == "alpha")
                        && extras.get("cs_blend_factors").is_some(),
                    "{material:#}"
                ),
            }
        }
    }
}

// ENG-166 (Q-1861, MESH-022, TEX-030): a plug's or cloak's flipbook shows the frame the engine draws at each time: inline
// frames at the material's fps, looping as the engine's material clock does (which starts again at frame 0 after the
// last, checked mid-frame), and each texture sequence at its frame rate with its loop mode (`loop`, `once` holding the
// last frame, `ping-pong`), as the engine's `frame_at`.
#[test]
fn eng_166_a_material_flipbook_shows_the_frame_the_engine_draws_in_every_loop_mode() {
    use cs_formats::mesh::{FrameClock, Material, TextureSource};
    use cs_formats::texture::sequence;
    let package = package();
    let never = || false;
    let mut exporter = super::scene::Exporter::new(&package.resolver, &package.profile, &never);
    let mut material = Material::default();
    for id in [
        fixtures::LOOPING,
        "textures/anim_once.cstexseq",
        fixtures::PING_PONG,
    ] {
        material.texture = TextureSource::Single(id.to_owned());
        let (frames, flipbook) = exporter.flipbook_of(&material).unwrap();
        let read = read_kind(&package.resolver, &id.parse().unwrap(), AssetKind::Texture).unwrap();
        let engine = sequence::parse(&read).unwrap();
        let listed: Vec<Option<String>> = engine.frames().iter().cloned().map(Some).collect();
        assert_eq!(frames, listed);
        // Over several periods, none on a frame boundary.
        for step in 0..2000 {
            let time = step as f32 * 0.0049 + 0.001;
            assert_eq!(
                flipbook.shown(time),
                Some(sequence::frame_at(&engine, f64::from(time))),
                "{id} at {time} s"
            );
        }
    }
    let fps = 7.5;
    material.texture = TextureSource::Frames {
        fps,
        frames: fixtures::PLUG_FRAMES.map(|frame| Some(frame.to_owned())).to_vec(),
    };
    let (_, flipbook) = exporter.flipbook_of(&material).unwrap();
    let mut clock = FrameClock::default();
    let dt = 1.0 / 600.0;
    let mut now = 0.0f32;
    for frame in 0..40 {
        let time = (frame as f32 + 0.5) / fps;
        while now + dt <= time {
            clock.advance(dt, fps, 3);
            now += dt;
        }
        assert_eq!(flipbook.shown(time), Some(clock.frame()), "frames at {time} s");
    }
}

// ENG-166 (Q-1861): a plug's or cloak's material flipping 2 to 32 frames is one material per frame, each with its
// frame's texture; one flipping more than 32 draws its first frame as one material, with the frame list in its `extras`.
#[test]
fn eng_166_a_plug_or_cloak_flipbook_over_32_frames_shows_its_first_frame() {
    use cs_formats::mesh::{Material, TextureSource};
    let package = package();
    let never = || false;
    let mut exporter = super::scene::Exporter::new(&package.resolver, &package.profile, &never);
    let frames = |count: usize| {
        let mut material = Material::default();
        material.texture = TextureSource::Frames {
            fps: 4.0,
            frames: (0..count)
                .map(|frame| Some(format!("textures/seq_frame_{}.ktx2", frame % 3)))
                .collect(),
        };
        material
    };
    let (_, materials) = exporter
        .frame_materials("short", &frames(32), None)
        .unwrap()
        .expect("32 frames are not a mesh per frame");
    assert_eq!(materials.len(), 32);
    assert_eq!(exporter.glb.materials[materials[4]]["name"], "short:frame:4");
    let long = frames(33);
    assert!(exporter.frame_materials("long", &long, None).unwrap().is_none());
    let index_of_long = exporter.material("long", &long, None).unwrap();
    let material = exporter.glb.materials[index_of_long].clone();
    assert_eq!(
        list(&material["extras"]["cs_texture_frames"], "frames").len(),
        33,
        "{material:#}"
    );
    let texture = base_texture(&material);
    let image = index(&exporter.glb.textures[texture]["source"]);
    assert_eq!(exporter.glb.images[image]["name"], "textures/seq_frame_0.ktx2");
}

/// The base colour texture of `material`.
fn base_texture(material: &Value) -> usize {
    index(&material["pbrMetallicRoughness"]["baseColorTexture"]["index"])
}

/// The base colour image name of the material of node `node`'s mesh.
fn image_of(json: &Value, node: usize) -> &Value {
    let texture = base_texture(material_of(json, node));
    &json["images"][index(&json["textures"][texture]["source"])]["name"]
}

// ENG-166 (Q-1861, Q-1865): plug and cloak flipbooks are one mesh per frame with the frame's texture, children of the
// plug's node shown in turn by STEP scale keys, each showing the frame the engine draws at every time of every clip:
// the plug's inline frames at their fps, looping, and the cloak's texture sequence as `frame_at`. A skinned part's
// flipbook (glTF ignores a skinned mesh node's scale) is no frame nodes: the part's one node and mesh draw its first
// frame's texture, the frame list and its timing in the material's `extras`: a texture sequence's frames, frame rate
// and loop mode in `cs_texture_sequence`, inline frames and their fps in `cs_texture_frames`. Nothing in the file
// names `KHR_node_visibility`.
#[test]
fn eng_166_a_skinned_part_flipbook_is_its_first_frame_and_plug_and_cloak_frames_flip_by_scale() {
    use cs_formats::texture::sequence;
    let package = package_from(fixtures::flipping);
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let parents = gltf.parents();
    let table = crate::dressing::read_clips(&package.resolver, &fixtures_descriptor(&package)).unwrap();
    let engine_sequence = |id: &str| {
        sequence::parse(&read_kind(&package.resolver, &id.parse().unwrap(), AssetKind::Texture).unwrap())
            .unwrap()
    };
    let looping = engine_sequence(fixtures::LOOPING);
    let named = |prefix: &str| {
        list(json, "nodes")
            .iter()
            .position(|node| node["name"].as_str().unwrap().starts_with(prefix))
            .unwrap_or_else(|| panic!("no node {prefix}…"))
    };
    let clips: Vec<(&Value, f32)> = list(json, "animations")
        .iter()
        .map(|animation| {
            let slot = animation["name"].as_str().unwrap();
            (
                animation,
                clip_length(table.get(table.index_of(slot).unwrap()).unwrap()),
            )
        })
        .collect();
    assert_eq!(clips.len(), CLIPS.len());

    // The plug and the cloak: frame children shown by their scale.
    let plug_frame = |time: f32| ((time * fixtures::PLUG_FPS).floor() as usize) % 3;
    let cloak_frame = |time: f32| sequence::frame_at(&looping, f64::from(time));
    let rigid: [(&str, &dyn Fn(f32) -> usize); 2] =
        [("plug:right:", &plug_frame), ("cloak:back:", &cloak_frame)];
    for (prefix, engine) in rigid {
        let node = named(prefix);
        let name = json["nodes"][node]["name"].as_str().unwrap().to_owned();
        assert!(
            json["nodes"][node].get("mesh").is_none(),
            "{name} draws its own mesh"
        );
        let frames: Vec<usize> = (0..3)
            .map(|frame| {
                let shown = node_named(json, &format!("{name}:frame:{frame}"));
                assert_eq!(parents.get(&shown), Some(&node));
                assert_eq!(image_of(json, shown), fixtures::PLUG_FRAMES[frame]);
                shown
            })
            .collect();
        // At rest (the plug also holds the glow's layers): the frame shown at 0, the others scaled to 0.
        let at_rest: Vec<usize> = (0..3)
            .filter(|&frame| json["nodes"][frames[frame]].get("scale").is_none())
            .collect();
        assert_eq!(at_rest, [engine(0.0)], "{name} at rest");
        for &(animation, length) in &clips {
            for time in flipbook_times(length) {
                let shown: Vec<usize> = frames
                    .iter()
                    .enumerate()
                    .filter(|&(_, &frame)| {
                        let (scale, step) = scale_at(&gltf, animation, frame, time);
                        assert!(step, "{name}: frame node {frame}'s scale is not STEP");
                        scale == 1.0
                    })
                    .map(|(frame, _)| frame)
                    .collect();
                assert_eq!(
                    shown,
                    [engine(time)],
                    "{name} in {} at {time} s",
                    animation["name"]
                );
            }
        }
    }

    // The part: one skinned node and mesh, every primitive on it, the flipping one drawing the sequence's first frame.
    let ping_pong = engine_sequence(fixtures::PING_PONG);
    let first = &ping_pong.frames()[0];
    let part = skinned_part_flipbook(&package, json, 0);
    assert_eq!(
        part["extras"]["cs_texture_sequence"],
        serde_json::json!({
            "frames": ping_pong.frames(),
            "frame_rate": ping_pong.frame_rate(),
            "loop_mode": "ping-pong",
        }),
        "the part's frame list and timing: {part:#}"
    );
    let image = &json["images"][index(&json["textures"][base_texture(part)]["source"])];
    assert_eq!(image["extras"]["cs_frame"], first.as_str(), "{image:#}");
    let png = super::texture::png(&package.resolver, first).unwrap();
    assert_eq!(
        gltf_image(&gltf, image),
        png.bytes,
        "the part's image is not {first}'s"
    );

    // The same with inline frames, the first not frame file 0.
    let package = package_from(inline_part_frames);
    let gltf = Gltf::check(&package.export(&request(&CLIPS)).unwrap());
    let part = skinned_part_flipbook(&package, &gltf.json, 0);
    let frames = inline_frames();
    assert_eq!(
        part["extras"]["cs_texture_frames"],
        serde_json::json!({ "fps": fixtures::PLUG_FPS, "frames": frames }),
        "the part's frame list and timing: {part:#}"
    );
    let image = &gltf.json["images"][index(&gltf.json["textures"][base_texture(part)]["source"])];
    assert_eq!(image["name"], frames[0], "{image:#}");
    let png = super::texture::png(&package.resolver, frames[0]).unwrap();
    assert_eq!(
        gltf_image(&gltf, image),
        png.bytes,
        "the part's image is not {}'s",
        frames[0]
    );
}

/// The inline frames [`inline_part_frames`] gives the whole part's first material: the plug's, starting at the last.
fn inline_frames() -> [&'static str; 3] {
    let [a, b, c] = fixtures::PLUG_FRAMES;
    [c, a, b]
}

/// [`fixtures::flipping`] with the whole part's first material flipping [`inline_frames`] at the plug's fps.
fn inline_part_frames(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    use cs_formats::mesh::TextureSource;
    fixtures::flipping(path)?;
    let file = path.join(fixtures::WHOLE);
    let mut whole = cs_formats::character::part::read(&std::fs::read(&file)?)?;
    whole.materials[0].texture = TextureSource::Frames {
        fps: fixtures::PLUG_FPS,
        frames: inline_frames().map(|frame| Some(frame.to_owned())).to_vec(),
    };
    std::fs::write(&file, whole.to_glb()?)?;
    Ok(())
}

/// The bytes of `image`, embedded in `gltf`'s buffer.
fn gltf_image(gltf: &Gltf, image: &Value) -> Vec<u8> {
    let view = &gltf.json["bufferViews"][index(&image["bufferView"])];
    let offset = view.get("byteOffset").map_or(0, index);
    gltf.bin[offset..offset + index(&view["byteLength"])].to_vec()
}

/// Checks that the coat's whole part is one skinned node and mesh holding every primitive of its first LOD, each
/// primitive's material named after it, with no frame node and no `KHR_node_visibility` anywhere in `json`; returns
/// the material of the primitives drawing material `flipping`, which must be some but not all of them.
fn skinned_part_flipbook<'a>(package: &Package, json: &'a Value, flipping: usize) -> &'a Value {
    let name = format!("part:upper:{}", fixtures::WHOLE);
    let node = node_named(json, &name);
    let data = cs_formats::character::part::read(
        &read_kind(
            &package.resolver,
            &fixtures::WHOLE.parse().unwrap(),
            AssetKind::Part,
        )
        .unwrap(),
    )
    .unwrap();
    let primitives: Vec<_> = cs_world::character_runtime::lod::part_primitives(&data, 0).collect();
    let flipped: Vec<usize> = (0..primitives.len())
        .filter(|&index| primitives[index].material == flipping)
        .collect();
    assert!(!flipped.is_empty() && flipped.len() < primitives.len());
    assert_eq!(json["nodes"][node]["skin"], 0);
    let mesh = &json["meshes"][index(&json["nodes"][node]["mesh"])];
    let drawn = list(mesh, "primitives");
    assert_eq!(drawn.len(), primitives.len(), "{name}'s mesh: {mesh:#}");
    let parts: Vec<&str> = list(json, "nodes")
        .iter()
        .filter_map(|node| node["name"].as_str())
        .filter(|node| node.starts_with("part:"))
        .collect();
    assert!(
        parts.iter().all(|node| !node.contains(":frame:")),
        "a part has frame nodes: {parts:?}"
    );
    let text = json.to_string();
    assert!(
        !text.contains("KHR_node_visibility"),
        "the file names KHR_node_visibility"
    );
    let materials: Vec<&Value> = flipped
        .iter()
        .map(|&primitive| {
            let material = &json["materials"][index(&drawn[primitive]["material"])];
            assert_eq!(material["name"], format!("{name}:{primitive}"));
            material
        })
        .collect();
    for material in &materials {
        for key in ["extras", "pbrMetallicRoughness"] {
            assert_eq!(
                material[key], materials[0][key],
                "{name}'s flipping materials differ"
            );
        }
    }
    materials[0]
}

/// The skeletal plug's package ([`fixtures::skeletal`]) and a request for the full outfit with the bow in the left hand.
fn skeletal_request(clips: &[&str]) -> ExportRequest {
    let mut request = request(clips);
    request.dressing.equipment = fixtures::equipment_with_bow();
    request
}

/// The clip slots the skeletal plug's tests export: the walk (whose plug clip wraps inside it), the attack (whose
/// plug clip plays once) and the rest pose clip, which no row maps and which lasts no time.
const SKELETAL_CLIPS: [&str; 3] = ["walk", "attack", "pose_rest"];

/// Every node under `node` in `gltf`, `node` excluded.
fn descendants(gltf: &Gltf, node: usize) -> Vec<usize> {
    let parents = gltf.parents();
    let mut found = Vec::new();
    for &child in parents.keys() {
        let mut at = parents.get(&child).copied();
        while let Some(parent) = at {
            if parent == node {
                found.push(child);
                break;
            }
            at = parents.get(&parent).copied();
        }
    }
    found.sort_unstable();
    found
}

// ENG-166, CHR-035: a skeletal plug exports its character as its own armature (a second skin over its own joint
// nodes) under the plug's node, which hangs from the wearer's joint node with the plug's transform; the character's
// parts only (no collision part, no plug of its own) are skinned to that skin; the plug's node keeps its character and
// clip map in `extras`, and its glow (FXR-085) hangs from it as for any plug. The file passes the structural check.
#[test]
fn eng_166_a_skeletal_plug_exports_its_own_armature_on_the_wearer_joint() {
    let package = package_from(fixtures::skeletal);
    let bytes = package.export(&skeletal_request(&SKELETAL_CLIPS)).unwrap();
    let gltf = Gltf::check(&bytes);
    let json = &gltf.json;
    let parents = gltf.parents();
    let skins = list(json, "skins");
    assert_eq!(skins.len(), 2, "{skins:?}");
    assert_eq!(skins[1]["name"], "armature:left");

    // The plug on the wearer's joint, with the plug's transform.
    let dressed = dress(
        &package.resolver,
        &package.profile,
        &package.tables,
        &skeletal_request(&[]).dressing,
    )
    .unwrap();
    let entry = &dressed.outfit.plugs["left"];
    assert_eq!(entry.asset, fixtures::BOW);
    let bytes = read_kind(
        &package.resolver,
        &fixtures::BOW.parse().unwrap(),
        AssetKind::Plug,
    )
    .unwrap();
    let (joint, plug) = entry
        .resolve(&format_plug::parse(&bytes).unwrap(), &package.skeleton())
        .unwrap();
    let plug_node = node_named(json, &format!("plug:left:{}", fixtures::BOW));
    let wearer_joints: Vec<usize> = list(&skins[0], "joints").iter().map(index).collect();
    assert_eq!(parents.get(&plug_node), Some(&wearer_joints[joint]));
    let translation: Vec<f32> = plug.offset.iter().zip(plug.scale).map(|(o, s)| o * s).collect();
    assert_eq!(list_f32(&json["nodes"][plug_node]["translation"]), translation);
    assert_eq!(list_f32(&json["nodes"][plug_node]["scale"]), plug.scale);

    // Its character's root, with the character's scale, and its armature under it.
    let root = node_named(json, &format!("skeletal:left:{}", fixtures::BOW_CHARACTER));
    assert_eq!(parents.get(&root), Some(&plug_node));
    assert_eq!(index(&skins[1]["skeleton"]), root);
    let character = descriptor::parse(
        &read_kind(
            &package.resolver,
            &fixtures::BOW_CHARACTER.parse().unwrap(),
            AssetKind::Character,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(list_f32(&json["nodes"][root]["scale"]), character.scale);
    let inner_joints: Vec<usize> = list(&skins[1], "joints").iter().map(index).collect();
    let under = descendants(&gltf, root);
    let skeleton = Skeleton::from_slice(
        &read_kind(
            &package.resolver,
            &character.skeleton.parse().unwrap(),
            AssetKind::Skeleton,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(inner_joints.len() >= skeleton.len());
    for (joint, &node) in inner_joints.iter().enumerate().take(skeleton.len()) {
        assert!(under.contains(&node), "inner joint {joint} is not under the plug");
        assert!(
            !wearer_joints.contains(&node),
            "inner joint {joint} is a wearer joint"
        );
        assert_eq!(json["nodes"][node]["extras"]["cs_joint"], joint);
        let name = skeleton.joints()[joint].name.clone().unwrap();
        assert_eq!(json["nodes"][node]["name"], name.as_str());
    }
    // Nothing else under it: no plug, cloak or effect of the character's own.
    for node in &under {
        let name = json["nodes"][*node]["name"].as_str().unwrap();
        assert!(
            inner_joints.contains(node) || name.ends_with(":scale"),
            "{name} hangs from the plug character"
        );
    }

    // Its parts only, skinned to its own skin.
    let mut parts: Vec<&str> = list(json, "nodes")
        .iter()
        .filter(|node| node.get("skin").and_then(Value::as_u64) == Some(1))
        .map(|node| node["name"].as_str().unwrap())
        .collect();
    parts.sort_unstable();
    assert_eq!(
        parts,
        [
            "skeletal:left:part:head:characters/hero/head.part.glb",
            "skeletal:left:part:lower:characters/hero/lower.part.glb",
            "skeletal:left:part:upper:characters/hero/upper.part.glb",
        ]
    );
    assert!(
        list(json, "nodes")
            .iter()
            .all(|node| !node["name"].as_str().unwrap().contains("collision")),
        "the plug character's collision part is exported"
    );

    // The map in `extras`, and the glow on the plug.
    let extras = &json["nodes"][plug_node]["extras"];
    assert_eq!(extras["cs_character"], fixtures::BOW_CHARACTER);
    assert_eq!(
        extras["cs_clip_map"],
        serde_json::json!([
            { "from": 0, "to": 0, "slot": "idle", "once": false },
            { "from": 1, "to": 1, "slot": "upper_wave", "once": false },
            { "from": 2, "to": 2, "slot": "attack", "once": true },
            { "from": 3, "to": 4, "slot": 1, "once": false },
        ])
    );
    assert_eq!(parents.get(&node_named(json, "glow:left:0")), Some(&plug_node));
}

/// The frame cs-world's animation of the plug character shows `seconds` after it started `clip` (looped, or once and
/// held), with no blend: computed from the clip's frames, not stepped.
fn plug_frame(table: &cs_formats::character::ClipTable, clip: usize, once: bool, seconds: f64) -> f32 {
    let clip = table.get(clip).unwrap();
    let (start, end, rate) = (f64::from(clip.start), f64::from(clip.end), f64::from(clip.rate));
    let advanced = seconds * rate;
    if once {
        (start + advanced).min(end) as f32
    } else {
        (start + advanced.rem_euclid(end - start)) as f32
    }
}

// ENG-166, CHR-035: each exported wearer clip drives the plug character's armature with the clip its map chooses (the
// walk: `upper_wave`, looped; the attack: `attack`, once and held; the rest pose clip, which no row maps: clip 0),
// from that clip's first frame on its own timing over the wearer clip's length: each joint's exported channels at
// each clip frame are cs-world's samples of the plug's timeline at the frame its animation shows then. The choice is
// in the animation's `extras`.
#[test]
fn eng_166_each_wearer_clip_drives_the_plug_character_with_its_mapped_clip() {
    use cs_formats::character::timeline::{Sample, sample_channel};

    let package = package_from(fixtures::skeletal);
    let gltf = Gltf::check(&package.export(&skeletal_request(&SKELETAL_CLIPS)).unwrap());
    let json = &gltf.json;
    let read = |id: &str, kind| read_kind(&package.resolver, &id.parse().unwrap(), kind).unwrap();
    let character = descriptor::parse(&read(fixtures::BOW_CHARACTER, AssetKind::Character)).unwrap();
    let skeleton = Skeleton::from_slice(&read(&character.skeleton, AssetKind::Skeleton)).unwrap();
    let timeline = Timeline::from_slice(&read(&character.timeline, AssetKind::Animation)).unwrap();
    let table = clips::parse(&read(&character.clips, AssetKind::Animation)).unwrap();
    let inner_joints: Vec<usize> = list(&json["skins"][1], "joints").iter().map(index).collect();
    let parents = gltf.parents();
    let wearer = clips::parse(&read(&fixtures_descriptor(&package).clips, AssetKind::Animation)).unwrap();

    let mut wraps = 0;
    for (name, clip, once) in [("walk", 3, false), ("attack", 2, true), ("pose_rest", 0, false)] {
        assert_eq!(
            table.get(clip).unwrap().name,
            ["idle", "walk", "attack", "upper_wave"][clip]
        );
        let animation = list(json, "animations")
            .iter()
            .find(|animation| animation["name"] == name)
            .unwrap();
        assert_eq!(
            animation["extras"]["cs_skeletal_clips"],
            serde_json::json!([{ "slot": "left", "clip": clip, "once": once }]),
            "{name}"
        );
        let length = f64::from(clip_length(wearer.get(wearer.index_of(name).unwrap()).unwrap()));
        let inner_clip = table.get(clip).unwrap();
        let steps = (length * f64::from(inner_clip.rate)).round() as u32;
        let mut checked = 0;
        for (joint, &node) in inner_joints.iter().enumerate().take(skeleton.len()) {
            let timeline_node = skeleton.joint_node(joint).unwrap() as usize;
            let outer = if skeleton.joints()[joint].scale_in_parent_space {
                parents[&node]
            } else {
                node
            };
            for (path, target, key) in [
                (ChannelPath::Translation, outer, "translation"),
                (ChannelPath::Rotation, node, "rotation"),
                (ChannelPath::Scale, outer, "scale"),
            ] {
                let Some(channel) = timeline.channel(timeline_node, path) else {
                    continue;
                };
                let rest = skeleton.joints()[joint].rest;
                let target = serde_json::json!({ "node": target, "path": key });
                for k in 0..=steps {
                    let seconds = f64::from(k) / f64::from(inner_clip.rate.max(1.0));
                    let advanced = seconds * f64::from(inner_clip.rate);
                    let span = f64::from(inner_clip.end - inner_clip.start);
                    // A clip frame on its wrap is either end or start, by rounding: left out.
                    if !once
                        && span > 0.0
                        && k > 0
                        && (advanced / span - (advanced / span).round()).abs() < 1e-6
                    {
                        wraps += 1;
                        continue;
                    }
                    let frame = plug_frame(&table, clip, once, seconds);
                    let expected: Vec<f32> = match sample_channel(channel, timeline.frame_rate(), frame) {
                        Some(Sample::Translation(value) | Sample::Scale(value)) => value.to_vec(),
                        Some(Sample::Rotation(value)) => {
                            Quat::from_array(value).normalize().to_array().to_vec()
                        }
                        None => match path {
                            ChannelPath::Translation => rest.translation.to_vec(),
                            ChannelPath::Rotation => {
                                Quat::from_array(rest.rotation).normalize().to_array().to_vec()
                            }
                            ChannelPath::Scale => rest.scale.to_vec(),
                        },
                    };
                    let exported = channel_at(&gltf, animation, &target, seconds as f32);
                    let sign = if path == ChannelPath::Rotation
                        && exported.iter().zip(&expected).map(|(a, b)| a * b).sum::<f32>() < 0.0
                    {
                        -1.0
                    } else {
                        1.0
                    };
                    for (a, b) in exported.iter().zip(&expected) {
                        assert!(
                            (a * sign - b).abs() < 2e-3,
                            "{name} joint {joint} {key} at {seconds} s (frame {frame}): {exported:?} against {expected:?}"
                        );
                    }
                    checked += 1;
                }
            }
        }
        assert!(checked > 0, "{name}: no plug channel checked");
    }
    assert!(wraps > 0, "the walk's plug clip does not wrap inside it");
}

// ENG-166, CHR-035 (ITM-087): the plug's glow shades every part of its character, as it shades a plug: with the
// weapons' steady emissive row, each of the plug character's part materials is emissive.
#[test]
fn eng_166_a_skeletal_plug_glow_shades_its_character_parts() {
    fn glowing_bow(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        fixtures::skeletal(path)?;
        std::fs::write(
            path.join("profile/items.toml"),
            "variant_divisor = 10\nemissive = [\n    { when = \"category = weapon\", mode = \"steady\" },\n]\n",
        )?;
        Ok(())
    }
    let package = package_from(glowing_bow);
    let gltf = Gltf::check(&package.export(&skeletal_request(&CLIPS)).unwrap());
    let json = &gltf.json;
    let parts: Vec<usize> = list(json, "nodes")
        .iter()
        .enumerate()
        .filter(|(_, node)| node.get("skin").and_then(Value::as_u64) == Some(1))
        .map(|(number, _)| number)
        .collect();
    assert_eq!(parts.len(), 3);
    for node in parts {
        let mesh = index(&json["nodes"][node]["mesh"]);
        for primitive in list(&json["meshes"][mesh], "primitives") {
            let material = &json["materials"][index(&primitive["material"])];
            assert_eq!(
                material["emissiveFactor"],
                serde_json::json!([1.0, 1.0, 1.0]),
                "{material}"
            );
            assert_eq!(material["extras"]["cs_emissive"]["mode"], "steady", "{material}");
        }
    }
    // The wearer's own parts are not weapons: they do not glow.
    let upper = node_named(json, &format!("part:upper:{}", fixtures::WHOLE));
    assert!(material_of(json, upper).get("emissiveFactor").is_none());
}

// ENG-166, CHR-035: an export with a skeletal plug is byte-identical when written twice.
#[test]
fn eng_166_a_skeletal_plug_export_is_byte_identical_when_written_twice() {
    let package = package_from(fixtures::skeletal);
    let first = package.export(&skeletal_request(&SKELETAL_CLIPS)).unwrap();
    assert!(first == package.export(&skeletal_request(&SKELETAL_CLIPS)).unwrap());
    let other = package_from(fixtures::skeletal);
    assert!(first == other.export(&skeletal_request(&SKELETAL_CLIPS)).unwrap());
}
