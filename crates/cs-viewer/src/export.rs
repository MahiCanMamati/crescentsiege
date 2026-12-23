//! Exporting a dressed character to a glTF 2.0 binary (ENG-166).
//!
//! [`export_glb`] dresses an [`ExportRequest`]'s [`Dressing`] with the shared dresser ([`crate::dress`], ENG-165) and
//! writes what the viewport's dressed subject draws as a `.glb`, returned as bytes or an [`ExportError`], never a
//! panic. [`spawn_export`] (or [`Viewport::export`](crate::Viewport::export) with the package a viewport shows) runs
//! it off the calling thread as an [`ExportJob`] the host polls, waits on or cancels. The file holds:
//!
//! - **the armature:** one node per joint of the character's skeleton, named as in the skeleton asset, under a root
//!   node that carries the character's scale. A joint's node holds its rest pose (CHR-003); a joint that scales in
//!   its parent's space (`scale_in_parent_space`, T × S × R) is two nodes, `<joint>:scale` with its translation and
//!   scale and the joint's own node with its rotation, so the matrix is exact. One skin lists the joint nodes with
//!   the skeleton's inverse bind matrices as stored (CHR-002), which is the bind the engine skins with.
//! - **parts:** each at its most detailed LOD (the first present of `lod0` to `lod3`, CHR-020), skinned to that skin
//!   and named `part:<slot>:<asset ID>`. glTF needs a vertex's weights to sum to 1: they are scaled to 1 (CHR-021 uses
//!   them as stored). A vertex with no weight above 0 on a joint of the skeleton (no weights, all 0, or only on
//!   joints the skeleton lacks), which the engine draws where it is stored, is bound wholly to `cs:static`, the one
//!   joint the skin may have beyond the skeleton's: the last joint, a child of the character's root node with the
//!   identity inverse bind matrix, so the vertex stays in the character's model space as in the engine. The skin has
//!   it only when some part has such a vertex.
//! - **plugs:** each a rigid mesh `plug:<slot>:<asset ID>` parented to its joint's node with the plug's offset,
//!   rotation and scale (CHR-030, the looks row's height factor of ITM-075 applied), its mesh at full detail with
//!   the mesh's own node matrix applied (MESH-004); a cloak `cloak:<slot>:<asset ID>` the same way with its grid in its
//!   rest shape at the most detailed LOD's rows and columns (its simulation is not exported, CHR-040).
//! - **skeletal plugs (CHR-035):** a plug that carries a character is its `plug:<slot>:<asset ID>` node on its joint
//!   with the plug's transform, holding `cs_character` and its `clip_map` as `cs_clip_map` in `extras`, and under it
//!   a node `skeletal:<slot>:<character>` with the plug character's scale, its own armature (as the character's) and
//!   its parts only (no collision part, plug or effect plug of its own), named `skeletal:<slot>:part:<slot>:<asset
//!   ID>` and skinned to its own skin `armature:<slot>`, written after the character's (with its own `cs:static`
//!   `cs:static:<slot>` under that node when a vertex needs it). The plug's glow (ITM-087) shades its parts as it
//!   shades a plug.
//! - **materials:** metallic-roughness, roughness 1 and metallic 0, the diffuse colour as the base colour factor and
//!   the first texture stage as the base colour texture, embedded as an sRGB PNG (see [`texture`]); alpha mode `BLEND`
//!   for an additive material; an `alpha`-blended part without an alpha test by its base texture's alpha (Q-2203):
//!   `OPAQUE` when every texel is 255, `BLEND` when more than a tenth are 16 to 239, else `MASK` at 0.5, and `BLEND`
//!   without a readable texture; `MASK` for an alpha test `greater` than r (the profile's default included, MESH-023)
//!   with the cut-off (r + 0.5) ÷ 255, or `greater_equal` r with the cut-off (r − 0.5) ÷ 255, r in 8-bit steps, so
//!   that an 8-bit alpha passes in the file exactly when it passes in the engine (Q-1860, Q-1861), else `OPAQUE`
//!   (`greater_equal` 0 too, which every alpha passes); `doubleSided` from the material. What glTF cannot say is in the
//!   material's `extras`: for a blending material `cs_blend`, `"add"` when its destination factor is one and
//!   `"alpha"` for any other factors, with the factors in `cs_blend_factors`; any other alpha test
//!   (`cs_alpha_test`); a second texture stage. A glow or effect material is always `BLEND` and always has
//!   `cs_blend`, `"none"` when the engine draws it unblended (Q-1860).
//! - **flipbooks (Q-1861, Q-1865):** a plug's or cloak's material that flips inline frames (MESH-022, at its
//!   `texture_fps`, looping) or draws a texture sequence (TEX-030, at its frame rate with its loop mode, which
//!   `cs_texture_sequence` in the material's `extras` also records) has, for 2 to 32 frames, one mesh per frame with
//!   that frame's texture on children `<plug node>:frame:<k>`, shown in turn from the clip's start by `STEP` scale
//!   keys as a glow's flipbook. A longer flipbook, and any skinned part's (glTF ignores a skinned mesh node's
//!   transform, so scale cannot hide it), draws its first frame, the frame list and its timing in the material's
//!   `extras`: `cs_texture_frames` (`frames`, `fps`) or `cs_texture_sequence` (`frames`, `frame_rate`, `loop_mode`).
//! - **glows and effects (FXR-080, FXR-085):** see [`effects`], and for effect mesh parts [`effect_mesh`].
//! - **animations:** one per listed clip slot, named after the slot, sampled at the clip's own keys (each channel's
//!   keys inside the clip, and the clip's first and last frame), linear, rotations as unit quaternions on the
//!   shortest arc, times in seconds from the clip's start at speed 1; a channel whose first key is after the clip's
//!   start holds its rest value until 1 ms before that key, as the engine does (Q-1860). Plus, from the clip's start
//!   over its length: the glow and emissive animations, the effect meshes' root motion, the UV scrolls
//!   (`KHR_texture_transform` offsets through `KHR_animation_pointer`) and the flipbooks (`STEP` scale keys). Each
//!   skeletal plug's armature plays the clip its map chooses for the clip slot (clip 0 looped when no row covers
//!   it), from that clip's first frame on its own clock at rate 1 over the clip slot's length, looped or once and
//!   held, sampled at one clip frame apart as cs-world plays it (a looped clip jumps back at each wrap, its blend back
//!   to the start is not exported); the animation's `extras` list the choice as `cs_skeletal_clips`.
//! - **units and axes:** metres, Y up, +Z forward: the engine's own axes (MESH-003, ARCH-111), so nothing is converted.
//!
//! The same package, dressing and clip list give byte-identical files: every list follows the dressing's order, JSON
//! objects keep sorted keys, and no time or hash order is written.

mod effect_mesh;
mod effects;
mod glb;
mod material;
mod scene;
#[cfg(test)]
mod tests;
mod texture;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

use cs_engine::assets::RuntimeProfile;
use cs_pack_core::Resolver;

use crate::Dressing;
use crate::dressing::{DressingTables, dress};
use crate::viewport::ViewportError;

/// What to export (ENG-166): a dressing and the clip slots to write as animations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    /// The character to dress. Its `clip` is not used: [`Self::clips`] lists the animations.
    pub dressing: Dressing,
    /// The clip slots to export, each a [`ClipSlot::name`](crate::dressing::ClipSlot::name) of the body, in the order
    /// the file lists their animations. Empty exports the rest pose only.
    pub clips: Vec<String>,
}

/// Why an export failed (ENG-166).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ExportError {
    /// The dressing failed: its looks row, character or animation is missing or does not read.
    #[error("{0}")]
    Dress(#[from] ViewportError),
    /// A listed clip slot is not one of the body's.
    #[error("the character has no clip slot {0}")]
    UnknownClip(String),
    /// An asset the dressed character draws is missing or does not read.
    #[error("{asset}: {reason}")]
    Asset { asset: String, reason: String },
    /// The data cannot be written: a value that is not finite, or a file over glTF's limits.
    #[error("{0}")]
    Data(String),
    /// The job was cancelled.
    #[error("the export was cancelled")]
    Cancelled,
    /// The export thread could not start or stopped without a result.
    #[error("{0}")]
    Thread(String),
}

/// Exports `request` from the package of `resolver` and `profile`, with its opened `tables`, as a glTF binary
/// (ENG-166) on the calling thread. See the [module](self) for what the file holds.
///
/// The skin has the skeleton's joints and, only when some part has a vertex with no weight above 0 on a joint of the
/// skeleton, one more: `cs:static`, a child of the character's root node with the identity inverse bind matrix, which
/// carries those vertices so that they stay in the character's model space, where the engine draws them.
///
/// # Errors
/// [`ExportError::Dress`] when the dressing fails, [`ExportError::UnknownClip`] for a clip slot the body lacks,
/// [`ExportError::Asset`] when a piece the character draws does not read, [`ExportError::Data`] when the data cannot
/// be written as glTF.
pub fn export_glb(
    resolver: &Resolver,
    profile: &RuntimeProfile,
    tables: &DressingTables,
    request: &ExportRequest,
) -> Result<Vec<u8>, ExportError> {
    export_with(resolver, profile, tables, request, &|| false)
}

/// [`export_glb`], stopping with [`ExportError::Cancelled`] at the next piece once `cancelled` returns true.
fn export_with(
    resolver: &Resolver,
    profile: &RuntimeProfile,
    tables: &DressingTables,
    request: &ExportRequest,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, ExportError> {
    let dressed = dress(resolver, profile, tables, &request.dressing)?;
    let clips = request
        .clips
        .iter()
        .map(|name| {
            dressed
                .clip_slots
                .iter()
                .find(|slot| slot.name == *name)
                .cloned()
                .ok_or_else(|| ExportError::UnknownClip(name.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    scene::Exporter::new(resolver, profile, cancelled).export(&dressed, &clips)
}

/// The package an [`ExportJob`] reads, shared with the thread that runs it.
#[derive(Debug, Clone)]
pub struct ExportPackage {
    pub resolver: Arc<Resolver>,
    pub profile: Arc<RuntimeProfile>,
    /// The package's opened looks and item tables; `None` opens them on the job's thread.
    pub tables: Option<Arc<DressingTables>>,
}

/// An export running on its own thread (ENG-166): poll it each frame, wait for it, or cancel it.
#[derive(Debug)]
pub struct ExportJob {
    result: mpsc::Receiver<Result<Vec<u8>, ExportError>>,
    cancel: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

/// Starts exporting `request` from `package` on a new thread (ENG-166).
///
/// # Errors
/// [`ExportError::Thread`] when the thread cannot start.
pub fn spawn_export(package: ExportPackage, request: ExportRequest) -> Result<ExportJob, ExportError> {
    spawn_with(package, request, || {})
}

/// [`spawn_export`], running `before` on the job's thread first (a test holds the job there).
fn spawn_with(
    package: ExportPackage,
    request: ExportRequest,
    before: impl FnOnce() + Send + 'static,
) -> Result<ExportJob, ExportError> {
    let (sender, result) = mpsc::sync_channel(1);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let thread = thread::Builder::new()
        .name("cs-viewer export".to_owned())
        .spawn(move || {
            before();
            let cancelled = || flag.load(Ordering::Relaxed);
            let run = || {
                let ExportPackage {
                    resolver,
                    profile,
                    tables,
                } = &package;
                let tables = match tables {
                    Some(tables) => Arc::clone(tables),
                    None => Arc::new(DressingTables::open(resolver, profile)?),
                };
                if cancelled() {
                    return Err(ExportError::Cancelled);
                }
                export_with(resolver, profile, &tables, &request, &cancelled)
            };
            // The receiver may be gone: a dropped job's result is not wanted.
            let _ = sender.send(run());
        })
        .map_err(|error| ExportError::Thread(format!("the export thread did not start: {error}")))?;
    Ok(ExportJob {
        result,
        cancel,
        thread: Some(thread),
    })
}

impl ExportJob {
    /// The result once the export has ended, else `None`; it is returned once, then `None` again.
    pub fn poll(&mut self) -> Option<Result<Vec<u8>, ExportError>> {
        match self.result.try_recv() {
            Ok(result) => {
                self.join();
                Some(result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.thread.is_some().then(|| self.ended_without_result())
            }
        }
    }

    /// Waits for the export to end and returns its result.
    ///
    /// # Errors
    /// The export's error, [`ExportError::Cancelled`] after [`Self::cancel`], or [`ExportError::Thread`] when the
    /// thread stopped without a result.
    pub fn wait(mut self) -> Result<Vec<u8>, ExportError> {
        match self.result.recv() {
            Ok(result) => {
                self.join();
                result
            }
            Err(mpsc::RecvError) => self.ended_without_result(),
        }
    }

    /// Asks the export to stop: it ends with [`ExportError::Cancelled`] at its next piece.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Whether the export's thread has ended.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(thread::JoinHandle::is_finished)
    }

    fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    fn ended_without_result(&mut self) -> Result<Vec<u8>, ExportError> {
        let panicked = self.thread.take().map(thread::JoinHandle::join);
        Err(ExportError::Thread(match panicked {
            Some(Err(_)) => "the export thread panicked".to_owned(),
            _ => "the export thread ended without a result".to_owned(),
        }))
    }
}
