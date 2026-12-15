//! A hand plug's glow that cannot load (FXR-085, Q-1877): the reads a character load, the world effects and a dresser
//! share, and the warning logged once per asset.
//!
//! When a glowing hand plug's `effect_mesh`, the glow descriptor its glow ID names, or that glow's skin or tail bundle
//! is missing, unreadable or empty, the plug draws without its glow and the rest of the character loads as usual. The
//! trail colour and hit effect still follow FXR-086 and FXR-087.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock};

use cs_formats::effect::glow::check_skin;
use cs_formats::effect::{Effect, Glow};
use cs_formats::mesh::MeshAsset;
use cs_world::effects::glow::GlowMesh;

use crate::assets::Result;
use crate::scene::geometry::mesh_node_matrix;

/// A glow that cannot load: the asset that failed and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlowFailure {
    /// The asset ID that is missing, unreadable or empty: the effect mesh, the glow descriptor or one of its bundles.
    pub asset: String,
    /// Why it cannot load.
    pub reason: String,
}

impl GlowFailure {
    /// A failure of `asset` for `reason`.
    pub fn new(asset: impl Into<String>, reason: impl std::fmt::Display) -> Self {
        Self {
            asset: asset.into(),
            reason: reason.to_string(),
        }
    }

    /// Logs the failure, once per asset ID for the process ([`warn_glow_unloadable`]).
    pub fn warn(&self) -> bool {
        warn_glow_unloadable(&self.asset, &self.reason)
    }
}

impl std::fmt::Display for GlowFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.asset, self.reason)
    }
}

impl std::error::Error for GlowFailure {}

/// Reads a hand plug's `effect_mesh` with `read` and makes its glow mesh (FXR-085): the asset's first mesh, with its
/// node matrix (MESH-004). Fails when the asset is missing, unreadable or holds no mesh.
///
/// # Errors
/// The [`GlowFailure`] of `effect`.
pub fn read_glow_mesh(
    effect: &str,
    read: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> std::result::Result<GlowMesh, GlowFailure> {
    let fail = |reason: &dyn std::fmt::Display| GlowFailure::new(effect, reason);
    let bytes = read(effect).map_err(|error| fail(&error))?;
    let mesh = MeshAsset::from_slice(&bytes).map_err(|error| fail(&error))?;
    let first = mesh
        .meshes()
        .first()
        .ok_or_else(|| fail(&"the effect mesh holds no mesh"))?;
    let node = mesh_node_matrix(&mesh, 0).map_err(|error| fail(&error))?;
    Ok(GlowMesh::from_mesh(effect, first).with_node(node))
}

/// The skin bundle and, when the glow has tails, the tail bundle of the glow descriptor `asset` (FXR-085), each as
/// `bundle` gives it, with its asset ID; the skin part must be a billboard of the skin bundle. Fails when a bundle is
/// missing, unreadable or lacks the skin part.
///
/// # Errors
/// The [`GlowFailure`] of the bundle, or of `asset` for a skin bundle without its skin part.
pub fn glow_bundles(
    asset: &str,
    glow: &Glow,
    mut bundle: impl FnMut(&str) -> Result<Arc<Effect>>,
) -> std::result::Result<Vec<(String, Arc<Effect>)>, GlowFailure> {
    let names = std::iter::once(glow.effect.as_str())
        .chain(glow.tail.effect.as_deref().filter(|_| glow.tail.count > 0));
    let mut bundles: Vec<(String, Arc<Effect>)> = Vec::new();
    for name in names {
        if bundles.iter().any(|(read, _)| read == name) {
            continue;
        }
        let read = bundle(name).map_err(|error| GlowFailure::new(name, error))?;
        bundles.push((name.to_owned(), read));
    }
    if let Some((_, skin)) = bundles.first() {
        check_skin(asset, glow, skin).map_err(|error| GlowFailure::new(asset, error))?;
    }
    Ok(bundles)
}

fn warned() -> std::sync::MutexGuard<'static, BTreeSet<String>> {
    static WARNED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    WARNED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Logs that a glow cannot load because of `asset`, once per asset ID for the process (FXR-085, Q-1877): the plug
/// draws without its glow. Returns whether this call logged it.
pub fn warn_glow_unloadable(asset: &str, reason: &dyn std::fmt::Display) -> bool {
    let first = warned().insert(asset.to_owned());
    if first {
        tracing::warn!(%asset, %reason, "a weapon glow cannot load; its plug draws without it");
    }
    first
}

/// Whether [`warn_glow_unloadable`] has logged `asset`.
pub fn glow_warned(asset: &str) -> bool {
    warned().contains(asset)
}

#[cfg(test)]
mod tests {
    use super::*;

    // FXR-085 (Q-1877): a glow that cannot load is logged once per asset ID, however many characters wear it.
    #[test]
    fn fxr_085_a_glow_that_cannot_load_is_warned_about_once_per_asset() {
        let asset = "fxr-085-test/broken.glb";
        assert!(!glow_warned(asset));
        let failure = GlowFailure::new(asset, "missing");
        assert!(failure.warn(), "the first character's failure is not logged");
        assert!(!failure.warn(), "the second character's failure is logged again");
        assert!(!warn_glow_unloadable(asset, &"unreadable"));
        assert!(glow_warned(asset));
        assert!(warn_glow_unloadable("fxr-085-test/other.glb", &"missing"));
    }

    // FXR-085 (Q-1877): an effect mesh that is missing, unreadable or empty fails with its asset ID; one that reads
    // gives the glow mesh.
    #[test]
    fn fxr_085_an_effect_mesh_that_cannot_load_fails_with_its_asset() {
        let effect = "fx/blade.glb";
        let missing =
            read_glow_mesh(effect, |_| Err("fx/blade.glb is not in the package".into())).unwrap_err();
        assert_eq!(missing.asset, effect);
        assert!(missing.reason.contains("not in the package"), "{missing}");
        let corrupt = read_glow_mesh(effect, |_| Ok(b"not a mesh".to_vec())).unwrap_err();
        assert_eq!(corrupt.asset, effect);
        assert!(read_glow_mesh(effect, |_| Ok(Vec::new())).is_err());
    }
}
