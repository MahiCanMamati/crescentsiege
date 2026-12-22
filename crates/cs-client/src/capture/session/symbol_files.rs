//! REF-030 (Q-2157): a session start's `[[symbol_files]]`, the clan symbol source files (CSC-083) the replay writes
//! under the client's `<settings>/<realm>/symbols/` (PLAT-030) before the client starts.

use std::{collections::BTreeSet, fs, path::Path};

use cs_engine::assets::Result;
use cs_platform::paths::{Paths, Platform, RealmId, RealmPaths};
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::{bmp::BmpEncoder, png::PngEncoder, tga::TgaEncoder},
};
use serde::Deserialize;

/// One `[[session.start.symbol_files]]` entry: `file`, a name in the session's symbols folder, and `from`, a fixture
/// image named from the reference repository's root, as the start's clan `symbol` is.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SymbolFile {
    pub file: String,
    pub from: String,
}

/// The formats a symbol source file is written in, by `file`'s extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    /// 24-bit uncompressed BMP; the fixture's alpha is dropped, so the client reads it opaque (CSC-083).
    Bmp,
    /// 8-bit RGBA PNG.
    Png,
    /// 32-bit uncompressed true-colour TGA (image type 2) with 8 alpha bits, top-left origin.
    Tga,
}

impl SymbolFile {
    fn entry(&self, index: usize) -> String {
        format!(
            "session.start.symbol_files entry {} (file {:?})",
            index + 1,
            self.file
        )
    }

    /// The format `file`'s extension names.
    fn format(&self) -> Option<Format> {
        let extension = Path::new(&self.file).extension()?.to_str()?;
        [("bmp", Format::Bmp), ("png", Format::Png), ("tga", Format::Tga)]
            .into_iter()
            .find_map(|(name, format)| extension.eq_ignore_ascii_case(name).then_some(format))
    }
}

/// Each `file` is a plain file name, as the client's symbol sources are (CSC-083), named once, with a `.bmp`, `.png`
/// or `.tga` extension; each `from` is a path relative to the reference repository's root.
pub(super) fn validate(files: &[SymbolFile]) -> Result<()> {
    let mut names = BTreeSet::new();
    for (index, entry) in files.iter().enumerate() {
        let path = Path::new(&entry.file);
        if entry.file.contains(['/', '\\', ':'])
            || path.file_name() != Some(path.as_os_str())
            || matches!(entry.file.as_str(), "." | "..")
        {
            return Err(format!(
                "{} must be a file name in the symbols folder, without a folder (Q-2157)",
                entry.entry(index)
            )
            .into());
        }
        if entry.format().is_none() {
            return Err(format!(
                "{} needs a .bmp, .png or .tga extension, the format the replay writes (Q-2157)",
                entry.entry(index)
            )
            .into());
        }
        if !names.insert(entry.file.as_str()) {
            return Err(format!("{} is listed twice (Q-2157)", entry.entry(index)).into());
        }
        if entry.from.is_empty()
            || Path::new(&entry.from).is_absolute()
            || entry.from.starts_with(['/', '\\'])
        {
            return Err(format!(
                "{}: from {:?} must be a path relative to the reference repository's root",
                entry.entry(index),
                entry.from
            )
            .into());
        }
    }
    Ok(())
}

/// Writes each entry's `from` image, read from the reference repository `reference`, as its `file` under the
/// symbols folder of `realm`'s settings, in a client folder layout of its own under `root` (PLAT-030's portable
/// mode: settings and cache folders next to the client). Returns the realm's folders for the replay's client.
pub(super) fn stage(files: &[SymbolFile], reference: &Path, realm: &str, root: &Path) -> Result<RealmPaths> {
    fs::create_dir_all(root)?;
    fs::write(root.join("portable.toml"), "")?;
    // Portable mode reads no OS folder: the OS only picks the non-portable layout.
    let paths = Paths::resolve(&root.join("client"), Platform::Linux, || {
        Err(std::io::Error::other(
            "portable client folders need no OS folders",
        ))
    })?;
    let realm = RealmId::new(realm).map_err(|error| format!("realm {realm:?}: {error}"))?;
    let folders = paths.for_realm(&realm)?;
    let symbols = folders.settings().join("symbols");
    fs::create_dir_all(&symbols)?;
    fs::create_dir_all(folders.cache())?;
    let reference = reference.canonicalize()?;
    for (index, entry) in files.iter().enumerate() {
        let source =
            fixture(&reference, &entry.from).map_err(|error| format!("{}: {error}", entry.entry(index)))?;
        let format = entry
            .format()
            .ok_or_else(|| format!("{} has no format to write", entry.entry(index)))?;
        write(&symbols.join(&entry.file), format, &source)
            .map_err(|error| format!("{}: {error}", entry.entry(index)))?;
    }
    Ok(folders)
}

/// The fixture `from` names: a PNG inside the reference repository `root` (canonical), read as the clan `symbol` is.
fn fixture(root: &Path, from: &str) -> Result<cs_render::RgbaImage> {
    let path = root
        .join(from)
        .canonicalize()
        .ok()
        .filter(|path| path.starts_with(root) && path.is_file())
        .ok_or_else(|| format!("from {from:?} must be a file inside the reference repository"))?;
    let (image, _) =
        cs_engine::capture::images::read_png(&path).map_err(|error| format!("from {from:?}: {error}"))?;
    Ok(image)
}

/// Encodes `image` in `format` and writes it to `path`.
fn write(path: &Path, format: Format, image: &cs_render::RgbaImage) -> Result<()> {
    let (width, height) = (image.width, image.height);
    let mut bytes = Vec::new();
    match format {
        Format::Bmp => {
            let rgb: Vec<u8> = image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&[r, g, b, _]| [r, g, b])
                .collect();
            BmpEncoder::new(&mut bytes).write_image(&rgb, width, height, ExtendedColorType::Rgb8)?;
        }
        Format::Png => {
            PngEncoder::new(&mut bytes).write_image(&image.rgba, width, height, ExtendedColorType::Rgba8)?
        }
        Format::Tga => TgaEncoder::new(&mut bytes).disable_rle().write_image(
            &image.rgba,
            width,
            height,
            ExtendedColorType::Rgba8,
        )?,
    }
    fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front::clan_runtime::symbols::SourcePixels;

    /// A synthetic 32 × 32 fixture with opaque, half-transparent and clear pixels.
    fn fixture_image() -> cs_render::RgbaImage {
        let rgba = (0..32u32 * 32)
            .flat_map(|index| {
                let alpha = match index % 3 {
                    0 => 0xff,
                    1 => 0x80,
                    _ => 0,
                };
                [
                    (index % 251) as u8,
                    (index / 5) as u8,
                    (index * 7 % 256) as u8,
                    alpha,
                ]
            })
            .collect();
        cs_render::RgbaImage {
            rgba,
            width: 32,
            height: 32,
        }
    }

    /// Q-2157 (REF-030): a fixture written as `.bmp`, `.png` and `.tga` reads back through the client's own symbol
    /// source read (CSC-083's, format found from the file's bytes) to the fixture's pixels; the BMP, 24-bit
    /// uncompressed, reads opaque. The TGA is 32-bit uncompressed true colour.
    #[test]
    fn q2157_symbol_files_read_back_through_the_client_symbol_loader() {
        let temp = tempfile::tempdir().unwrap();
        let image = fixture_image();
        let opaque: Vec<u8> = image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, _]| [r, g, b, 0xff])
            .collect();
        for (name, format, expected) in [
            ("symbol.bmp", Format::Bmp, &opaque),
            ("symbol.png", Format::Png, &image.rgba),
            ("symbol.tga", Format::Tga, &image.rgba),
        ] {
            let path = temp.path().join(name);
            write(&path, format, &image).unwrap();
            let bytes = fs::read(&path).unwrap();
            match format {
                Format::Bmp => {
                    let bits = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
                    let compression = u32::from_le_bytes(bytes[30..34].try_into().unwrap());
                    assert_eq!((&bytes[..2], bits, compression), (&b"BM"[..], 24, 0), "{name}");
                }
                Format::Png => assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{name}"),
                Format::Tga => assert_eq!((bytes[2], bytes[16]), (2, 32), "{name}"),
            }
            let read = SourcePixels::read(&path, None, [32, 32])
                .unwrap_or_else(|| panic!("the client refuses {name}"));
            assert_eq!(read.size, [32, 32], "{name}");
            assert!(read.rgba == *expected, "{name}: pixels differ");
        }
    }

    fn parse(files: &str) -> Result<Vec<SymbolFile>> {
        #[derive(Deserialize)]
        struct Start {
            symbol_files: Vec<SymbolFile>,
        }
        let start: Start = toml::from_str(files)?;
        validate(&start.symbol_files)?;
        Ok(start.symbol_files)
    }

    /// Q-2157: `file` is a plain name with a `.bmp`, `.png` or `.tga` extension, named once; `from` is relative to
    /// the reference repository's root; an unknown key is refused.
    #[test]
    fn q2157_symbol_files_entries_are_checked() {
        let good = "[[symbol_files]]\nfile = 'symbol.bmp'\nfrom = 'windows/fixtures/s.png'\n\
                    [[symbol_files]]\nfile = 'Symbol.TGA'\nfrom = 'windows/fixtures/s.png'\n";
        let files = parse(good).unwrap();
        assert_eq!(
            files.iter().map(SymbolFile::format).collect::<Vec<_>>(),
            [Some(Format::Bmp), Some(Format::Tga)]
        );
        for (bad, message) in [
            (
                "file = 'symbol.gif'\nfrom = 'a.png'",
                "session.start.symbol_files entry 1 (file \"symbol.gif\") needs a .bmp, .png or .tga extension",
            ),
            (
                "file = 'symbol'\nfrom = 'a.png'",
                "needs a .bmp, .png or .tga extension",
            ),
            ("file = 'sub/symbol.png'\nfrom = 'a.png'", "without a folder"),
            ("file = '..'\nfrom = 'a.png'", "without a folder"),
            (
                "file = 'symbol.png'\nfrom = '/a.png'",
                "must be a path relative to the reference repository's root",
            ),
            (
                "file = 'symbol.png'\nfrom = ''",
                "must be a path relative to the reference repository's root",
            ),
            (
                "file = 'symbol.png'\nfrom = 'a.png'\nformat = 'bmp'",
                "unknown field `format`",
            ),
            ("file = 'symbol.png'", "missing field `from`"),
        ] {
            let error = parse(&format!("[[symbol_files]]\n{bad}\n"))
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains(message), "{bad}: {error}");
        }
        let twice = "[[symbol_files]]\nfile = 'symbol.png'\nfrom = 'a.png'\n".repeat(2);
        let error = parse(&twice).err().unwrap().to_string();
        assert!(
            error.contains("entry 2 (file \"symbol.png\") is listed twice"),
            "{error}"
        );
    }
}
