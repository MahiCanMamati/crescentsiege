use std::path::Path;

use cs_formats::{
    audio::{self, AudioCodec, AudioError},
    character::{clips, descriptor, part, plug, skeleton, timeline},
    effect::{self, Asset, ReferenceScope},
    environment, events, font, layout, mesh, strings,
    table::{self, SourceFormat},
    terrain, texture, walk, zone,
};
use cs_pack_core::{AssetId, AssetKind, SupportedFormats, shown};

use crate::{
    files::{Context, Result},
    progress::Progress,
    validate,
};

#[derive(Clone, Copy)]
pub(crate) enum Validator {
    Table,
    Texture,
    Glb,
    Animation,
    Plug,
    Character,
    Terrain,
    Zone,
    Environment,
    Events,
    Effect,
    Audio,
    Profile,
    Script,
    /// A file checked on its own; its warnings go to the [`Progress`].
    Standalone {
        build: fn(&AssetId, Vec<u8>, &Progress) -> Result<Vec<u8>>,
    },
    Raw,
}

#[derive(Clone, Copy)]
pub(crate) struct Kind {
    pub(crate) asset_kind: AssetKind,
    pub(crate) format: u32,
    pub(crate) validator: Validator,
}

const KINDS: &[Kind] = &[
    Kind {
        asset_kind: AssetKind::Table,
        format: table::FORMAT_VERSION as u32,
        validator: Validator::Table,
    },
    Kind {
        asset_kind: AssetKind::Texture,
        format: texture::FORMAT_VERSION as u32,
        validator: Validator::Texture,
    },
    Kind {
        asset_kind: AssetKind::Mesh,
        format: mesh::FORMAT_VERSION,
        validator: Validator::Glb,
    },
    Kind {
        asset_kind: AssetKind::Skeleton,
        format: skeleton::FORMAT_VERSION,
        validator: Validator::Glb,
    },
    Kind {
        asset_kind: AssetKind::Animation,
        format: timeline::FORMAT_VERSION,
        validator: Validator::Animation,
    },
    Kind {
        asset_kind: AssetKind::Part,
        format: part::FORMAT_VERSION,
        validator: Validator::Glb,
    },
    // The newest version written; each plug is recorded at its own ([`asset_format`], PKG-051).
    Kind {
        asset_kind: AssetKind::Plug,
        format: plug::FORMAT_VERSION,
        validator: Validator::Plug,
    },
    Kind {
        asset_kind: AssetKind::Character,
        format: descriptor::FORMAT_VERSION,
        validator: Validator::Character,
    },
    Kind {
        asset_kind: AssetKind::Environment,
        format: environment::FORMAT_VERSION,
        validator: Validator::Environment,
    },
    Kind {
        asset_kind: AssetKind::Sound,
        format: 1,
        validator: Validator::Audio,
    },
    Kind {
        asset_kind: AssetKind::Music,
        format: 1,
        validator: Validator::Audio,
    },
    Kind {
        asset_kind: AssetKind::Terrain,
        format: terrain::FORMAT_VERSION as u32,
        validator: Validator::Terrain,
    },
    Kind {
        asset_kind: AssetKind::Zone,
        format: zone::FORMAT_VERSION as u32,
        validator: Validator::Zone,
    },
    Kind {
        asset_kind: AssetKind::Events,
        format: events::FORMAT_VERSION,
        validator: Validator::Events,
    },
    Kind {
        asset_kind: AssetKind::Script,
        format: 1,
        validator: Validator::Script,
    },
    // The newest version written; each bundle is recorded at its own ([`asset_format`], PKG-051).
    Kind {
        asset_kind: AssetKind::Effect,
        format: effect::FORMAT_VERSION as u32,
        validator: Validator::Effect,
    },
    Kind {
        asset_kind: AssetKind::Profile,
        format: 1,
        validator: Validator::Profile,
    },
    Kind {
        asset_kind: AssetKind::Layout,
        format: layout::FORMAT_VERSION,
        validator: Validator::Standalone {
            build: validate::layout::validate,
        },
    },
    Kind {
        asset_kind: AssetKind::Strings,
        format: strings::FORMAT_VERSION,
        validator: Validator::Standalone {
            build: validate::strings::validate,
        },
    },
    Kind {
        asset_kind: AssetKind::Font,
        format: font::FORMAT_VERSION,
        validator: Validator::Standalone {
            build: validate::font::validate,
        },
    },
    Kind {
        asset_kind: AssetKind::Raw,
        format: 1,
        validator: Validator::Raw,
    },
];

// The manifest has one format version for both kinds of animation files and all zone formats (ZON-022).
const _: () = assert!(timeline::FORMAT_VERSION == clips::FORMAT_VERSION);
const _: () = assert!(zone::FORMAT_VERSION == walk::FORMAT_VERSION);

/// The format version of an asset of kind `kind` built as `data`: the lowest version that expresses it (PKG-051). A
/// table's is in its header; a plug's is its validator's (a skeletal plug is version 4, any other 3); an effect
/// bundle's is in its CSB header (2 when a particle part has its own thinning range, else 1), and an effect plug or
/// glow, which format 2 does not change, is 1; every asset of any other kind is written at the kind's current
/// version.
///
/// # Errors
/// A table too short for its header, a plug that does not validate, or an effect bundle without a CSB header.
pub(crate) fn asset_format(kind: &Kind, data: &[u8]) -> Result<u32> {
    Ok(match kind.asset_kind {
        AssetKind::Table => u32::from(u16::from_le_bytes(
            data.get(8..10)
                .ok_or("missing table format version")?
                .try_into()?,
        )),
        AssetKind::Plug => plug::validate(data)?.format_version,
        AssetKind::Effect if data.starts_with(b"CSB") => u32::from(effect::bundle_version(data)?),
        AssetKind::Effect => u32::from(effect::BASE_FORMAT_VERSION),
        _ => kind.format,
    })
}

/// What a package records as the format version of its assets (PKG-051): for each kind, the highest of its assets'
/// own versions (`(kind, version)` each), given to every asset of that kind. Tables keep each its own version, as the
/// manifest has always recorded them.
pub(crate) fn record_highest_versions<'a>(assets: impl IntoIterator<Item = (AssetKind, &'a mut u32)>) {
    let assets: Vec<(AssetKind, &mut u32)> = assets
        .into_iter()
        .filter(|(kind, _)| *kind != AssetKind::Table)
        .collect();
    let mut highest: Vec<(AssetKind, u32)> = Vec::new();
    for (kind, format) in &assets {
        match highest.iter_mut().find(|(seen, _)| seen == kind) {
            Some((_, version)) => *version = (*version).max(**format),
            None => highest.push((*kind, **format)),
        }
    }
    for (kind, format) in assets {
        if let Some((_, version)) = highest.iter().find(|(seen, _)| *seen == kind) {
            *format = *version;
        }
    }
}

pub(crate) fn get(asset_kind: AssetKind) -> Option<Kind> {
    KINDS.iter().find(|kind| kind.asset_kind == asset_kind).copied()
}

pub(crate) fn supported() -> SupportedFormats {
    // spec#60: the packer admits exactly what every reader admits, from the one shared table. Both table
    // versions can appear in the same release (TBL-005, TBL-006).
    SupportedFormats::from_admitted(
        cs_formats::admitted::ADMITTED
            .iter()
            .map(|entry| (entry.kind, entry.oldest, entry.current)),
    )
    .unwrap_or_default()
}

pub(crate) fn validate_audio(id: &AssetId, bytes: &[u8]) -> Result<()> {
    let extension = id.as_str().rsplit_once('.').map(|(_, extension)| extension);
    if !matches!(extension, Some("opus" | "flac")) {
        return Err("expected an .opus or .flac audio asset".into());
    }
    let header = audio::validate(bytes)?;
    if !matches!(
        (extension, header.codec),
        (Some("opus"), AudioCodec::Opus(_)) | (Some("flac"), AudioCodec::Flac(_)),
    ) {
        return Err(AudioError::Invalid("audio asset codec for its extension").into());
    }
    Ok(())
}

/// Validate a compiled effect asset by ID using the package or release asset lookup.
/// How an effect reference sees another asset (FXF-013): textures by kind, meshes and bundles with their bytes.
pub(crate) fn effect_target<'a>(id: &str, kind: AssetKind, bytes: &'a [u8]) -> Asset<'a> {
    match kind {
        AssetKind::Texture => Asset::Texture,
        AssetKind::Mesh => Asset::Mesh(bytes),
        AssetKind::Effect if id.ends_with(effect::BUNDLE_SUFFIX) => Asset::Bundle(bytes),
        other => Asset::Other(other.as_str()),
    }
}

pub(crate) fn validate_effect<'a>(
    id: &str,
    path: &Path,
    bytes: &[u8],
    scope: ReferenceScope,
    resolve: impl FnMut(&str) -> Option<Asset<'a>>,
) -> Result<()> {
    if id.ends_with(effect::BUNDLE_SUFFIX) {
        effect::validate_with_refs(bytes, scope, resolve).at(path)
    } else if id.ends_with(effect::PLUG_SUFFIX) {
        Ok(effect::plug::validate_with_refs(
            &shown(path).to_string(),
            bytes,
            scope,
            resolve,
        )?)
    } else if id.ends_with(effect::GLOW_SUFFIX) {
        Ok(effect::glow::validate_with_refs(
            &shown(path).to_string(),
            bytes,
            scope,
            resolve,
        )?)
    } else {
        Err(format!(
            "{}: unsupported compiled effect asset extension for {id}",
            shown(path)
        )
        .into())
    }
}

pub(crate) fn table_source(id: &str) -> Option<(&str, SourceFormat)> {
    let file = id.strip_prefix(cs_profile::COMPILED_TABLE_PREFIX)?;
    let (name, extension) = file.rsplit_once('.')?;
    let format = match extension {
        "toml" => SourceFormat::Toml,
        "csv" => SourceFormat::Csv,
        _ => return None,
    };
    Some((name, format))
}

pub(crate) fn table_name(id: &str) -> Option<&str> {
    let name = id
        .strip_prefix(cs_profile::COMPILED_TABLE_PREFIX)?
        .strip_suffix(cs_profile::COMPILED_TABLE_SUFFIX)?;
    table::ids::is_valid_table_name(name).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    // PKG-051 (Q-1868): each kind records the highest of its assets' own versions on all of them (a plug's is 3, or
    // 4 when skeletal); tables keep each its own.
    #[test]
    fn pkg_051_each_kind_records_its_highest_asset_version() {
        let plug_kind = get(AssetKind::Plug).unwrap();
        let skeletal = b"character = 'a.cschr'\njoint = 0\nclip_map = [{ from = 0, to = 0, slot = 0 }]\n";
        assert_eq!(
            asset_format(&plug_kind, b"mesh = 'a.glb'\njoint = 0\n").unwrap(),
            3
        );
        assert_eq!(asset_format(&plug_kind, skeletal).unwrap(), 4);
        let mut formats = [
            (AssetKind::Plug, 3),
            (AssetKind::Table, 1),
            (AssetKind::Plug, 4),
            (AssetKind::Table, 2),
            (AssetKind::Plug, 3),
            (AssetKind::Mesh, 1),
        ];
        record_highest_versions(formats.iter_mut().map(|(kind, format)| (*kind, format)));
        let recorded: Vec<u32> = formats.iter().map(|&(_, format)| format).collect();
        assert_eq!(recorded, [4, 1, 4, 2, 4, 1]);
        let mut plain = [(AssetKind::Plug, 3), (AssetKind::Plug, 3)];
        record_highest_versions(plain.iter_mut().map(|(kind, format)| (*kind, format)));
        assert_eq!(plain.map(|(_, format)| format), [3, 3]);
    }

    // PKG-051 (Q-1879): an effect bundle's version is its header's, 2 only with a part's own thinning range; an
    // effect plug or glow is 1.
    #[test]
    fn pkg_051_an_effect_asset_reports_its_written_version() {
        let kind = get(AssetKind::Effect).unwrap();
        let particle = effect::ParticlePart {
            max_particles: 1,
            burst: 0,
            emit_kind: effect::EmitKind::None,
            flags: 0,
            size_min: 0.0,
            size_max: 0.0,
            life_min: 0.0,
            life_max: 0.0,
            box_min: [0.0; 3],
            box_max: [0.0; 3],
            emit_interval: 0.0,
            spread: 0.0,
            gather_point: [0.0; 3],
            emit_direction: [0.0; 3],
            speed: 0.0,
            particle_spin: 0.0,
            gravity: 0.0,
            texture_spin: 0.0,
            grow: [0.0; 2],
            keys: Vec::new(),
            emitter_shape: None,
            emitter_rate: 0.0,
            thin_near: 0.0,
            thin_far: 0.0,
        };
        let bundle = |particle| {
            effect::write(&effect::Effect {
                life: 0.0,
                speed: 0.0,
                shake_delay: 0.0,
                forward: 1,
                flags: 0,
                parts: vec![effect::EffectPart {
                    common: effect::PartCommon {
                        state: 0,
                        src_factor: mesh::BlendFactor::One,
                        dst_factor: mesh::BlendFactor::One,
                        start_time: 0.0,
                        life: 0.0,
                        fade_in: 0.0,
                        fade_out: 0.0,
                        hide_time: 0.0,
                        show_time: 0.0,
                        offset: [0.0; 3],
                        velocity: [0.0; 3],
                        acceleration: [0.0; 3],
                        spin: [0.0; 3],
                        frame_rate: 0.0,
                        frame_flags: 0,
                        frames: Vec::new(),
                    },
                    kind: effect::PartKind::Particle(particle),
                }],
            })
            .unwrap()
        };
        assert_eq!(asset_format(&kind, &bundle(particle.clone())).unwrap(), 1);
        let ranged = effect::ParticlePart {
            thin_near: 1.0,
            thin_far: 9.0,
            ..particle
        };
        assert_eq!(asset_format(&kind, &bundle(ranged)).unwrap(), 2);
        assert_eq!(asset_format(&kind, b"effect = 'fx/a.cseffect'\n").unwrap(), 1);
        assert_eq!(
            asset_format(&kind, b"[[entry]]\neffect = 'fx/a.cseffect'\njoint = 0\n").unwrap(),
            1
        );
        assert!(asset_format(&kind, b"CSBT").is_err());
    }

    #[test] // PKG-091 dispatch smoke test for invalid M4 asset inputs.
    fn m4_kind_validators_are_wired() {
        for (kind, id) in [
            (AssetKind::Layout, "ui/example.cslayout"),
            (AssetKind::Strings, "strings/en/ui.csstr"),
            (AssetKind::Strings, "strings/en/example.toml"),
            (AssetKind::Font, "fonts/example.ttf"),
        ] {
            let Validator::Standalone { build, .. } = get(kind).unwrap().validator else {
                panic!("missing M4 validator for {kind}");
            };
            assert!(build(&id.parse().unwrap(), vec![0xff], &Progress::default()).is_err());
        }
    }

    #[test] // PKG-091: dispatch compiled effect forms to their validators.
    fn effect_validator_checks_each_compiled_form() {
        let bundle_id = "fx/sample.cseffect";
        let bundle = effect::write(&effect::Effect {
            life: 0.0,
            speed: 0.0,
            shake_delay: 0.0,
            forward: 1,
            flags: 0,
            parts: Vec::new(),
        })
        .unwrap();
        let plug_id = "fx/sample.csfxplug";
        let plug = b"[[entry]]\neffect = 'fx/sample.cseffect'\njoint = 0\n";
        let glow_id = "fx/sample.csglow";
        let glow = b"effect = 'fx/sample.cseffect'\n";
        let scope = ReferenceScope::Package;
        for (id, bytes) in [(bundle_id, bundle.as_slice()), (plug_id, plug), (glow_id, glow)] {
            validate_effect(id, Path::new(id), bytes, scope, |_| None).unwrap();
            assert!(validate_effect(id, Path::new(id), b"invalid", scope, |_| None).is_err());
        }
        let resolve = |_: &str| Some(Asset::Bundle(&bundle));
        validate_effect(plug_id, Path::new(plug_id), plug, scope, resolve).unwrap();
        let error = validate_effect(glow_id, Path::new(glow_id), glow, scope, resolve).unwrap_err();
        assert!(
            error.to_string().starts_with("\"fx/sample.csglow\": skin_part:"),
            "{error}"
        );
        let source_id = "fx/sample.effect.toml";
        assert!(validate_effect(source_id, Path::new(source_id), glow, scope, |_| None).is_err());
    }

    #[test] // spec#60: every kind the packer writes uses the shared table's current version.
    fn written_formats_match_the_admitted_table() {
        for kind in KINDS {
            let name = kind.asset_kind.as_str();
            if name == "table" {
                // TBL-005, TBL-006: plain schemas write version 1 and compound schemas version 2; both are admitted.
                assert_eq!(kind.format, u32::from(table::FORMAT_VERSION));
                assert_eq!(
                    cs_formats::admitted::current(name),
                    Some(u32::from(table::EXTENDED_FORMAT_VERSION))
                );
                assert!(supported().supports(kind.asset_kind, u32::from(table::EXTENDED_FORMAT_VERSION)));
            } else {
                assert_eq!(cs_formats::admitted::current(name), Some(kind.format), "{name}");
            }
            assert!(supported().supports(kind.asset_kind, kind.format));
        }
    }
}
