//! A package texture as an embedded PNG (ENG-166): level 0 of its KTX2, decoded to straight-alpha RGBA8.
//!
//! Level 0 goes through the engine's own upload preparation ([`texture::prepare_top`] with the default device: ETC1S
//! transcoded to BC1 or BC3, UASTC to BC7, the packed 16-bit formats expanded to RGBA8), then its BC blocks through a
//! BC decoder, so the PNG holds the texels the GPU samples: one-channel formats are red (R8, BC4) or red and green
//! (BC5) with blue 0 and alpha 1, signed ones clamped at 0. A cube or array texture gives its first image. Premultiplied
//! texels are divided by their alpha. A texture that does not prepare is a 1×1 PNG of its placeholder colour (its
//! `average_rgba` metadata), and the image's `extras` say so and why.
//!
//! The PNG is in sRGB, as glTF reads base-colour and emissive textures (Q-1860): a texture the package marks linear
//! (its KTX2 transfer function) has its red, green and blue converted from linear to sRGB with the standard transfer
//! function (IEC 61966-2-1), alpha untouched, and `cs_colour_space` in the image's `extras` records the package's
//! value.
//!
//! The texels' [`Coverage`] (how many are opaque or truly translucent) goes with the PNG, so an alpha-blended part's
//! alpha mode follows what the file holds (Q-2203).

use cs_engine::assets::read_kind;
use cs_formats::texture::{self, DeviceCaps, PixelFormat, Texture, sequence};
use cs_pack_core::{AssetId, AssetKind, Resolver};
use serde_json::{Value, json};

use super::ExportError;

/// The KTX2 file identifier.
const KTX2_MAGIC: [u8; 12] = [
    0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
];

/// A texture ready to embed.
#[derive(Debug)]
pub(super) struct Png {
    pub bytes: Vec<u8>,
    /// What the image is: the asset, the frame of a sequence it came from, and whether it was decoded.
    pub extras: Value,
    /// How the PNG's texels' alpha reads.
    pub coverage: Coverage,
}

/// How a texture's alpha reads (Q-2203), which decides an alpha-blended part's glTF alpha mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Coverage {
    /// Every texel's alpha is 255.
    Opaque,
    /// More than 10% of the texels have an alpha from [`TRANSLUCENT`]'s start to its end.
    Translucent,
    /// Neither: mostly fully transparent or fully opaque texels.
    Cutout,
}

/// The alphas of a truly translucent texel (Q-2203).
pub(super) const TRANSLUCENT: std::ops::RangeInclusive<u8> = 16..=239;

/// The [`Coverage`] of straight-alpha RGBA8 `pixels`: translucent when more than a tenth of the texels have an alpha in
/// [`TRANSLUCENT`] (exactly a tenth is a cut-out), opaque when every alpha is 255 (as is no texel at all).
pub(super) fn coverage(pixels: &[u8]) -> Coverage {
    let texels = pixels.as_chunks::<4>().0;
    let translucent = texels
        .iter()
        .filter(|[.., alpha]| TRANSLUCENT.contains(alpha))
        .count();
    if translucent * 10 > texels.len() {
        Coverage::Translucent
    } else if texels.iter().all(|&[.., alpha]| alpha == 255) {
        Coverage::Opaque
    } else {
        Coverage::Cutout
    }
}

/// Straight-alpha RGBA8 rows.
#[derive(Debug, PartialEq)]
pub(super) struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The texture sequence (TEX-030) that texture asset `id` is, or `None` for a KTX2 texture or an asset that does not
/// read as either (whose error [`png`] reports).
pub(super) fn sequence_of(resolver: &Resolver, id: &str) -> Option<sequence::Sequence> {
    let key: AssetId = id.parse().ok()?;
    let bytes = read_kind(resolver, &key, AssetKind::Texture).ok()?;
    if bytes.starts_with(&KTX2_MAGIC) {
        return None;
    }
    sequence::parse(&bytes).ok()
}

/// Reads texture `id` (a texture, or a texture sequence whose first frame is used) and encodes level 0 as a PNG.
///
/// # Errors
/// [`ExportError::Asset`] when the asset is missing, is not a texture or does not read.
pub(super) fn png(resolver: &Resolver, id: &str) -> Result<Png, ExportError> {
    let asset_error = |reason: String| ExportError::Asset {
        asset: id.to_owned(),
        reason,
    };
    let read = |id: &str| -> Result<Vec<u8>, ExportError> {
        let key: AssetId = id.parse().map_err(|error| asset_error(format!("{error}")))?;
        read_kind(resolver, &key, AssetKind::Texture).map_err(|error| asset_error(error.to_string()))
    };
    let mut bytes = read(id)?;
    let mut frame = None;
    if !bytes.starts_with(&KTX2_MAGIC) {
        // A texture sequence (TEX-030): its first frame.
        let sequence = sequence::parse(&bytes).map_err(|error| asset_error(error.to_string()))?;
        let first = sequence
            .frames()
            .first()
            .ok_or_else(|| asset_error("the texture sequence has no frame".to_owned()))?
            .clone();
        bytes = read(&first)?;
        frame = Some(first);
    }
    let texture = texture::read(&bytes).map_err(|error| asset_error(error.to_string()))?;
    let info = texture.info();
    let mut extras = serde_json::Map::new();
    extras.insert("cs_texture".to_owned(), json!(id));
    let colour_space = match info.color_space {
        texture::ColorSpace::Srgb => "srgb",
        texture::ColorSpace::Linear => "linear",
    };
    extras.insert("cs_colour_space".to_owned(), json!(colour_space));
    if let Some(frame) = frame {
        extras.insert("cs_frame".to_owned(), json!(frame));
    }
    let mut image = match decode(&texture) {
        Ok(image) => {
            extras.insert("cs_decoded".to_owned(), json!(true));
            image
        }
        Err(reason) => {
            extras.insert("cs_decoded".to_owned(), json!(false));
            extras.insert("cs_payload".to_owned(), json!(format!("{:?}", info.payload)));
            extras.insert("cs_decode_error".to_owned(), json!(reason));
            Rgba {
                width: 1,
                height: 1,
                pixels: info.metadata.placeholder_rgba().to_vec(),
            }
        }
    };
    if info.color_space == texture::ColorSpace::Linear {
        to_srgb(&mut image.pixels);
    }
    Ok(Png {
        bytes: encode(&image).map_err(asset_error)?,
        extras: Value::Object(extras),
        coverage: coverage(&image.pixels),
    })
}

/// The sRGB encoding (IEC 61966-2-1) of a linear channel byte, rounded to the nearest byte.
pub(super) fn srgb_from_linear(byte: u8) -> u8 {
    let linear = f64::from(byte) / 255.0;
    let encoded = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Converts straight-alpha RGBA8 texels from linear to sRGB: red, green and blue, alpha untouched.
fn to_srgb(pixels: &mut [u8]) {
    let table: [u8; 256] = std::array::from_fn(|byte| srgb_from_linear(byte as u8));
    for pixel in pixels.as_chunks_mut::<4>().0 {
        for channel in pixel.iter_mut().take(3) {
            *channel = table.get(usize::from(*channel)).copied().unwrap_or(*channel);
        }
    }
}

/// Level 0 of `texture` (its first image) as straight-alpha RGBA8, as the engine prepares it for the GPU.
///
/// # Errors
/// Why it does not prepare or its prepared bytes are short.
pub(super) fn decode(texture: &Texture<'_>) -> Result<Rgba, String> {
    let info = texture.info();
    let caps = DeviceCaps::default();
    let format = texture::target_format(info.payload, caps).map_err(|error| error.to_string())?;
    let prepared = texture::prepare_top(texture, caps).map_err(|error| error.to_string())?;
    let level = texture.levels().first().ok_or("the texture has no level")?;
    let (width, height) = (level.width, level.height);
    let (block_width, block_height, block_bytes) = format.block_layout();
    let columns = width.div_ceil(block_width) as usize;
    let rows = height.div_ceil(block_height) as usize;
    let (block_width, block_height) = (block_width as usize, block_height as usize);
    let blocks = prepared
        .get(..columns * rows * block_bytes as usize)
        .ok_or("the prepared level is shorter than its first image")?;
    let mut pixels = vec![0; width as usize * height as usize * 4];
    let row_bytes = width as usize * 4;
    for (index, block) in blocks.chunks_exact(block_bytes as usize).enumerate() {
        let texels = decode_block(format, block)?;
        let (x0, y0) = (index % columns * block_width, index / columns * block_height);
        for (texel, rgba) in texels.iter().enumerate() {
            let (x, y) = (x0 + texel % block_width, y0 + texel / block_width);
            if x < width as usize && y < height as usize {
                let at = y * row_bytes + x * 4;
                if let Some(pixel) = pixels.get_mut(at..at + 4) {
                    pixel.copy_from_slice(rgba);
                }
            }
        }
    }
    if info.premultiplied_alpha {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let [r, g, b, alpha] = pixel;
            if *alpha > 0 {
                let a = u32::from(*alpha);
                for channel in [r, g, b] {
                    *channel = ((u32::from(*channel) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }
    Ok(Rgba {
        width,
        height,
        pixels,
    })
}

/// The texels of one block of `format`, row by row, as RGBA8.
fn decode_block(format: PixelFormat, block: &[u8]) -> Result<Vec<[u8; 4]>, String> {
    let short = || format!("a {format:?} block is short");
    let texels = match format {
        PixelFormat::Rgba8 => vec![*block.as_array::<4>().ok_or_else(short)?],
        PixelFormat::Bgra8 => {
            let &[b, g, r, a] = block.as_array::<4>().ok_or_else(short)?;
            vec![[r, g, b, a]]
        }
        PixelFormat::R8 => vec![[*block.first().ok_or_else(short)?, 0, 0, 255]],
        PixelFormat::Packed16(packed) => {
            let word = u16::from_le_bytes(*block.as_array::<2>().ok_or_else(short)?);
            vec![texture::expand_packed_pixel(packed, word)]
        }
        PixelFormat::Bc4Unorm | PixelFormat::Bc4Snorm => {
            let signed = format == PixelFormat::Bc4Snorm;
            let mut red = [0; 16];
            bcdec_rs::bc4(block, &mut red, 4, signed);
            red.iter().map(|&r| [unorm(r, signed), 0, 0, 255]).collect()
        }
        PixelFormat::Bc5Unorm | PixelFormat::Bc5Snorm => {
            let signed = format == PixelFormat::Bc5Snorm;
            let mut channels = [0; 32];
            bcdec_rs::bc5(block, &mut channels, 8, signed);
            channels
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[r, g]| [unorm(r, signed), unorm(g, signed), 0, 255])
                .collect()
        }
        PixelFormat::Bc1Rgb
        | PixelFormat::Bc1Rgba
        | PixelFormat::Bc2
        | PixelFormat::Bc3
        | PixelFormat::Bc7 => {
            let mut rgba = [0; 64];
            match format {
                PixelFormat::Bc1Rgb | PixelFormat::Bc1Rgba => bcdec_rs::bc1(block, &mut rgba, 16),
                PixelFormat::Bc2 => bcdec_rs::bc2(block, &mut rgba, 16),
                PixelFormat::Bc3 => bcdec_rs::bc3(block, &mut rgba, 16),
                _ => bcdec_rs::bc7(block, &mut rgba, 16),
            }
            rgba.as_chunks::<4>().0.to_vec()
        }
    };
    Ok(texels)
}

/// A decoded channel byte as unsigned: a signed one (two's complement, -127 to 127) clamped at 0 and scaled to 255.
fn unorm(byte: u8, signed: bool) -> u8 {
    if signed {
        let value = u16::from((byte as i8).max(0) as u8);
        ((value * 255 + 63) / 127) as u8
    } else {
        byte
    }
}

/// Encodes straight-alpha RGBA8 rows as a PNG; the encoder writes no time or other varying chunk.
fn encode(image: &Rgba) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    writer
        .write_image_data(&image.pixels)
        .map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())?;
    Ok(out)
}
