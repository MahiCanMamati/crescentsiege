//! `cs-pack build --jobs` and `--cache` give the same package as a serial build without a cache (ARCH-031, T-ARCH-02).

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use clap::Parser;
use image::{ExtendedColorType, ImageEncoder, Rgba, RgbaImage, codecs::png::PngEncoder};

use super::{Cli, run};
use crate::files::Result;

/// Texture rules for one source per encoding; `etc1s-*` sources use the default encoding.
const TEXTURE_RULES: &str = r#"
[kinds]
raw = ["data/**"]
[textures]
"textures/uastc-*.png" = { encode = "basis-uastc" }
"textures/bc7-*.png" = { encode = "bc7" }
"textures/bc1-*.png" = { encode = "bc1", mips = false }
"textures/bc3-*.png" = { encode = "bc3", color_space = "linear" }
"textures/bc4-*.png" = { encode = "bc4" }
"textures/bc5-*.png" = { encode = "bc5" }
"textures/rgba8-*.png" = { encode = "rgba8" }
"#;

fn put(root: &Path, id: &str, bytes: impl AsRef<[u8]>) {
    let file = root.join(id);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}

fn png(width: u32, height: u32, seed: u32) -> Vec<u8> {
    let image = RgbaImage::from_fn(width, height, |x, y| {
        let noise = (x.wrapping_mul(7919) ^ y.wrapping_mul(104_729) ^ seed.wrapping_mul(31)) % 61;
        Rgba([
            (x * 255 / width + noise) as u8,
            (y * 255 / height) as u8,
            (seed * 40 + noise) as u8,
            if (x + y + seed).is_multiple_of(9) { 96 } else { 255 },
        ])
    });
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(image.as_raw(), width, height, ExtendedColorType::Rgba8)
        .unwrap();
    bytes
}

/// A 16-bit mono WAV tone.
fn wav(frames: u32, pitch: u32) -> Vec<u8> {
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((36 + frames * 2).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(24_000_u32.to_le_bytes());
    bytes.extend(48_000_u32.to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((frames * 2).to_le_bytes());
    for frame in 0..frames {
        let sample = ((frame * pitch % 200) as i16 - 100) * 80;
        bytes.extend(sample.to_le_bytes());
    }
    bytes
}

/// A package with a texture source per encoding, two sources with the same pixels, a sound and raw files. The
/// first sources in input order are the largest, so with several threads later ones finish first.
fn package(root: &Path) {
    put(
        root,
        "package.toml",
        format!("name = \"base\"\nversion = \"1.0.0\"\n{TEXTURE_RULES}"),
    );
    let sources = [
        ("textures/bc7-a.png", 96, 80),
        ("textures/etc1s-a.png", 128, 64),
        ("textures/uastc-a.png", 64, 64),
        ("textures/bc1-a.png", 37, 29),
        ("textures/bc3-a.png", 33, 17),
        ("textures/bc4-a.png", 16, 16),
        ("textures/bc5-a.png", 20, 12),
        ("textures/etc1s-b.png", 9, 7),
        ("textures/rgba8-a.png", 5, 3),
        ("textures/uastc-b.png", 8, 8),
    ];
    for (seed, (id, width, height)) in (0..).zip(sources) {
        put(root, id, png(width, height, seed));
    }
    // The same pixels under another source ID: the source ID is recorded in the encoded texture.
    put(root, "textures/zz/etc1s-a.png", png(128, 64, 1));
    put(root, "sounds/tone.wav", wav(2400, 3));
    for index in 0..6 {
        put(root, &format!("data/raw-{index}.bin"), format!("raw {index}"));
    }
}

/// The texture and audio sources `package` encodes.
const ENCODED_SOURCES: usize = 12;

fn build(folder: &Path, out: &Path, extra: &[&OsStr]) -> Result<String> {
    let mut args: Vec<&OsStr> = ["cs-pack", "build", "--quiet", "--out"]
        .into_iter()
        .map(OsStr::new)
        .collect();
    args.push(out.as_os_str());
    args.push(folder.as_os_str());
    args.extend(extra);
    let mut stdout = Vec::new();
    run(Cli::try_parse_from(args)?, &mut stdout)?;
    Ok(String::from_utf8(stdout)?)
}

fn jobs(count: &str) -> [&OsStr; 2] {
    [OsStr::new("--jobs"), OsStr::new(count)]
}

fn cache(dir: &Path) -> [&OsStr; 2] {
    [OsStr::new("--cache"), dir.as_os_str()]
}

/// Every file under `root` by relative path: the blobs and the package index.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, at: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

fn entries(cache: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    if cache.exists() {
        snapshot(cache)
    } else {
        BTreeMap::new()
    }
}

fn assert_same(expected: &Path, actual: &Path, label: &str) {
    let (expected, actual) = (snapshot(expected), snapshot(actual));
    assert_eq!(
        expected.keys().collect::<Vec<_>>(),
        actual.keys().collect::<Vec<_>>(),
        "{label}"
    );
    for (path, bytes) in &expected {
        assert!(actual[path] == *bytes, "{label}: {} differs", path.display());
    }
}

// ARCH-031, T-ARCH-02: serial, four-thread and default-thread builds of one package give byte-identical blobs and
// manifest.
#[test]
fn t_arch_02_parallel_and_serial_builds_are_byte_identical() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input");
    package(&input);
    let serial = dir.path().join("serial");
    let hash = build(&input, &serial, &jobs("1"))?;
    // Ten texture blobs, a twin with its own provenance, the sound, six raw files, the manifest and the index.
    assert_eq!(snapshot(&serial).len(), ENCODED_SOURCES + 6 + 2);
    for (label, extra) in [("four jobs", jobs("4").to_vec()), ("default jobs", Vec::new())] {
        let out = dir.path().join(label);
        assert_eq!(build(&input, &out, &extra)?, hash, "{label}");
        assert_same(&serial, &out, label);
    }
    Ok(())
}

// ARCH-031: a parallel build reports the error a serial build reports, for the first failing input in input order.
#[test]
fn arch_031_parallel_build_reports_the_first_error_in_input_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input");
    package(&input);
    put(&input, "textures/bc7-b.png", b"not a png");
    put(&input, "textures/rgba8-b.png", b"not a png either");
    let errors: Vec<_> = ["1", "4", "8"]
        .into_iter()
        .map(|count| {
            build(&input, &dir.path().join(count), &jobs(count))
                .err()
                .map(|error| error.to_string())
        })
        .collect();
    let first = errors[0].as_deref().ok_or("the serial build passed")?;
    assert!(first.contains("textures/bc7-b.png"), "{first}");
    assert!(
        errors.iter().all(|error| error.as_deref() == Some(first)),
        "{errors:?}"
    );
    Ok(())
}

// ARCH-031: builds with no cache, a cold cache and a warm cache are byte-identical; the cold build stores one
// entry per encoded source and the warm build changes none.
#[test]
fn t_arch_02_cold_warm_and_no_cache_builds_are_byte_identical() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input");
    package(&input);
    let store = dir.path().join("cache");
    let plain = dir.path().join("plain");
    let hash = build(&input, &plain, &[])?;
    let cold = dir.path().join("cold");
    assert_eq!(build(&input, &cold, &cache(&store))?, hash);
    let stored = entries(&store);
    assert_eq!(stored.len(), ENCODED_SOURCES);
    for (label, extra) in [
        ("warm", cache(&store).to_vec()),
        ("warm serial", [cache(&store), jobs("1")].concat()),
    ] {
        let out = dir.path().join(label);
        assert_eq!(build(&input, &out, &extra)?, hash, "{label}");
        assert_same(&plain, &out, label);
        assert_eq!(entries(&store), stored, "{label}");
    }
    assert_same(&plain, &cold, "cold");
    // The cache directory is refused inside the package or the output, before it is created.
    let refused = dir.path().join("refused");
    for inside in [input.join("cache"), refused.join("cache")] {
        let error = build(&input, &refused, &cache(&inside)).err().ok_or("accepted")?;
        assert!(
            error.to_string().contains("the cache directory must be outside"),
            "{error}"
        );
        assert!(!inside.exists());
    }
    Ok(())
}

// A corrupt or truncated cache entry is ignored and rewritten, and the build output is unchanged.
#[test]
fn corrupt_cache_entries_are_ignored_and_rewritten() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input");
    package(&input);
    let store = dir.path().join("cache");
    let plain = dir.path().join("plain");
    let hash = build(&input, &plain, &[])?;
    build(&input, &dir.path().join("cold"), &cache(&store))?;
    let stored = entries(&store);
    let mut paths = stored.keys().map(|path| store.join(path));
    let (flipped, truncated, emptied) = (
        paths.next().ok_or("no entry")?,
        paths.next().ok_or("one entry")?,
        paths.next().ok_or("two entries")?,
    );
    let mut bytes = fs::read(&flipped)?;
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x40;
    fs::write(&flipped, bytes)?;
    let bytes = fs::read(&truncated)?;
    fs::write(&truncated, &bytes[..bytes.len() - 3])?;
    fs::write(&emptied, b"")?;
    assert_ne!(entries(&store), stored);
    let out = dir.path().join("repaired");
    assert_eq!(build(&input, &out, &cache(&store))?, hash);
    assert_same(&plain, &out, "repaired");
    assert_eq!(entries(&store), stored);
    Ok(())
}

// A changed source or changed settings miss the cache: the build matches a build without one and adds entries.
#[test]
fn changed_sources_and_settings_miss_the_cache() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input");
    package(&input);
    let store = dir.path().join("cache");
    build(&input, &dir.path().join("cold"), &cache(&store))?;
    let stored = entries(&store);

    // New pixels for one source, and new settings for another, the BC1 source without mips.
    put(&input, "textures/bc7-a.png", png(96, 80, 99));
    let descriptor = fs::read_to_string(input.join("package.toml"))?
        .replace("encode = \"bc1\", mips = false", "encode = \"bc1\"");
    put(&input, "package.toml", descriptor);
    put(&input, "sounds/tone.wav", wav(2400, 5));
    let plain = dir.path().join("plain");
    let hash = build(&input, &plain, &[])?;
    let out = dir.path().join("changed");
    assert_eq!(build(&input, &out, &cache(&store))?, hash);
    assert_same(&plain, &out, "changed");
    let now = entries(&store);
    assert_eq!(now.len(), stored.len() + 3);
    assert!(stored.iter().all(|(path, bytes)| now.get(path) == Some(bytes)));
    Ok(())
}
