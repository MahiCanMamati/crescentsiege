//! The login scene's figures (GST-040A): characters playing one clip, looped, under the scene's lights.

use std::{ops::Range, time::Duration};

use cs_pack_core::AssetId;
use cs_world::animation::StartOptions;
use glam::Vec3;

use super::{SelectCamera, descriptor::FigureClip};
use crate::{
    assets::{Assets, LOAD_TIMEOUT, Result},
    scene::{Character, Object, Placement, Preview, character::PoseRequest},
};

/// Loads the descriptor's figures, each on its clip from the first frame. A figure whose model is missing or does not
/// load, or that has no such clip, is logged and skipped (GST-040A). With a worker pool a figure whose textures are
/// still loading is kept; one whose textures then fail is dropped by [`drop_failed`].
pub(super) fn load(assets: &mut Assets, camera: &SelectCamera) -> Result<Vec<Object>> {
    let scene = camera.descriptor.id.as_str();
    let figures = &camera.descriptor.data.figures;
    if figures.is_empty() {
        return Ok(Vec::new());
    }
    assets.with_texture_quality(assets.texture_groups.characters, |assets| {
        let mut objects = Vec::new();
        for (index, figure) in figures.iter().enumerate() {
            match self::figure(assets, &figure.model, &figure.clip) {
                Ok(character) => objects.push(Object {
                    placement: Placement {
                        position: Vec3::from_array(figure.position),
                        heading: figure.heading,
                        ..Placement::default()
                    },
                    pose: Some(PoseRequest::CapturePlayback),
                    ..Object::from(Preview::Character(Box::new(character)))
                }),
                Err(error) => {
                    tracing::warn!(scene, figure = index, model = %figure.model, %error, "login scene figure skipped");
                }
            }
        }
        let streaming = assets.tasks.is_some();
        if !streaming {
            // A host without a worker pool shows the figures with their textures from the first frame.
            assets.textures.finish_pending(LOAD_TIMEOUT)?;
        }
        objects.retain(|object| !skip_failed(scene, object, streaming));
        Ok(objects)
    })
}

/// Whether the figure `object` failed to load, logged as skipped. With `streaming` textures (a host's worker pool) a
/// figure whose textures are still loading has not failed (GST-040A): it is kept, and [`drop_failed`] checks it again.
fn skip_failed(scene: &str, object: &Object, streaming: bool) -> bool {
    let Preview::Character(character) = &object.preview else {
        return false;
    };
    if streaming && character.failed_pieces().is_none() {
        return false;
    }
    match character.check() {
        Ok(()) => false,
        Err(error) => {
            tracing::warn!(scene, %error, "login scene figure skipped");
            true
        }
    }
}

/// Once per frame: drops the figures, `objects[figures]`, whose textures have finished loading and failed, logged as
/// skipped (GST-040A). Returns how many it dropped.
pub(super) fn drop_failed(scene: &str, objects: &mut Vec<Object>, figures: Range<usize>) -> usize {
    let before = objects.len();
    let mut index = 0;
    objects.retain(|object| {
        let figure = figures.contains(&index);
        index += 1;
        !(figure && skip_failed(scene, object, true))
    });
    before - objects.len()
}

fn figure(assets: &mut Assets, model: &str, clip: &FigureClip) -> Result<Character> {
    let id: AssetId = model.parse()?;
    if assets.resolver.get(&id).is_none() {
        return Err(format!("missing model {id}").into());
    }
    let mut character = Character::load(assets, &id)?;
    let index = match clip {
        FigureClip::Index(index) => Some(*index).filter(|index| character.clips().get(*index).is_some()),
        FigureClip::Name(name) => character.clips().index_of(name),
    }
    .ok_or_else(|| format!("{id} has no clip {clip:?}"))?;
    character.start_scene_clip(
        index,
        StartOptions {
            force: true,
            blend_time: Some(0.0),
            ..StartOptions::default()
        },
    )?;
    character.step_capture(0.0)?;
    Ok(character)
}

/// Advances each figure's clip by `dt`.
pub(super) fn advance(objects: &mut [Object], dt: Duration) -> Result<()> {
    for object in objects {
        if let Preview::Character(character) = &mut object.preview {
            character.step_capture(dt.as_secs_f32())?;
        }
    }
    Ok(())
}
