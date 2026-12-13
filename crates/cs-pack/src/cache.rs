//! The opt-in encoder cache of `cs-pack build --cache <dir>`: encoded texture and audio sources, kept across builds.
//!
//! An entry is found by a key that hashes everything an encoder output depends on: the source bytes, the source
//! asset ID, the codec and its effective settings, this crate's version and [`CODEC_SCHEMA`]. A hit only replaces the
//! encode: the output is still validated as a fresh encode is, and compression, hashing and the manifest are made
//! from it as before, so a build with a cache gives the same bytes as one without (ARCH-031). An entry that is
//! unreadable, truncated, corrupt or refused by the validator is a miss: the build warns, encodes and rewrites it.

use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use cs_pack_core::{AssetId, BlobHash, shown};
use serde::Serialize;
use tempfile::NamedTempFile;

use crate::{
    files::{self, Context, Result},
    progress::Progress,
};

/// Bump when an encoder's output can change for the same source and settings: a change to its code, to its
/// parameters or to the version of an encoder library. Old entries are then never read again.
pub(crate) const CODEC_SCHEMA: u32 = 1;

const MAGIC: &[u8; 8] = b"cspkenc1";
/// The magic, the entry's key and the hash of its output.
const HEADER_BYTES: usize = MAGIC.len() + 32 + 32;

/// The cache directory of one build.
pub(crate) struct Cache {
    root: PathBuf,
    max_output: u64,
}

/// What a cache entry is stored under.
pub(crate) struct Key(BlobHash);

impl Cache {
    /// Use `root` for building `folder` into `out`, with outputs of at most `max_output` bytes. The directory is
    /// refused, and not created, inside the package folder or the output directory.
    pub(crate) fn open(root: &Path, folder: &Path, out: &Path, max_output: u64) -> Result<Self> {
        let resolved = resolve(root).at(root)?;
        for (other, what) in [(folder, "package folder"), (out, "output directory")] {
            if resolved.starts_with(resolve(other).at(other)?) {
                return Err(format!(
                    "{}: the cache directory must be outside the {what} {}",
                    shown(root),
                    shown(other)
                )
                .into());
            }
        }
        fs::create_dir_all(root).at(root)?;
        Ok(Self {
            root: root.to_owned(),
            max_output,
        })
    }

    /// The key of the output of `codec` with `settings` for the source `source` with bytes `input`.
    pub(crate) fn key(codec: &str, settings: &impl Serialize, source: &AssetId, input: &[u8]) -> Result<Key> {
        let mut material = Vec::new();
        for part in [
            b"cs-pack encoder cache".as_slice(),
            env!("CARGO_PKG_VERSION").as_bytes(),
            &CODEC_SCHEMA.to_le_bytes(),
            codec.as_bytes(),
            &serde_json::to_vec(settings)?,
            source.as_str().as_bytes(),
            BlobHash::digest(input).as_bytes(),
        ] {
            // Length-prefixed, so no two different part lists give the same material.
            material.extend_from_slice(&(part.len() as u64).to_le_bytes());
            material.extend_from_slice(part);
        }
        Ok(Key(BlobHash::digest(&material)))
    }

    /// The output stored under `key` if `check` accepts it; otherwise the output of `encode`, which is stored.
    /// Diagnostics about the cache itself go to `progress`; only `encode` errors fail.
    pub(crate) fn get_or_encode(
        &self,
        key: &Key,
        progress: &Progress,
        check: impl FnOnce(&[u8]) -> Result<()>,
        encode: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let path = self.path(key);
        match self
            .read(&path, key)
            .and_then(|output| output.map(|output| check(&output).map(|()| output)).transpose())
        {
            Ok(Some(output)) => return Ok(output),
            Ok(None) => {}
            Err(error) => progress.diagnostic(format_args!(
                "warning: {}: ignoring a bad cache entry: {error}",
                shown(&path)
            )),
        }
        let output = encode()?;
        if let Err(error) = write(&path, key, &output) {
            progress.diagnostic(format_args!(
                "warning: {}: cannot write the cache entry: {error}",
                shown(&path)
            ));
        }
        Ok(output)
    }

    pub(crate) fn path(&self, key: &Key) -> PathBuf {
        let hex = key.0.to_string();
        self.root.join(&hex[..2]).join(hex)
    }

    /// The output stored under `key`, or `None` if there is no entry.
    fn read(&self, path: &Path, key: &Key) -> Result<Option<Vec<u8>>> {
        let Some(bytes) = files::read_optional(path, self.max_output.saturating_add(HEADER_BYTES as u64))?
        else {
            return Ok(None);
        };
        let (header, output) = bytes.split_at_checked(HEADER_BYTES).ok_or("truncated entry")?;
        let (magic, hashes) = header.split_at(MAGIC.len());
        let (stored_key, hash) = hashes.split_at(32);
        if magic != MAGIC || stored_key != key.0.as_bytes() {
            return Err("not an entry for this key".into());
        }
        if hash != BlobHash::digest(output).as_bytes() {
            return Err("output hash mismatch".into());
        }
        Ok(Some(output.to_vec()))
    }
}

/// Write an entry atomically: a temporary file in the same directory, renamed over any previous entry.
fn write(path: &Path, key: &Key, output: &[u8]) -> io::Result<()> {
    let directory = files::parent(path);
    fs::create_dir_all(directory)?;
    let mut temp = NamedTempFile::new_in(directory)?;
    let file = temp.as_file_mut();
    file.write_all(MAGIC)?;
    file.write_all(key.0.as_bytes())?;
    file.write_all(BlobHash::digest(output).as_bytes())?;
    file.write_all(output)?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// `path` made absolute, with `.` and `..` removed and its longest existing ancestor's symbolic links resolved, so
/// a directory can be compared with another that does not exist yet.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut lexical = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            other => lexical.push(other),
        }
    }
    let mut missing: Vec<OsString> = Vec::new();
    let mut existing = lexical.as_path();
    loop {
        match existing.canonicalize() {
            Ok(real) => return Ok(missing.iter().rev().fold(real, |path, name| path.join(name))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match (existing.parent(), existing.file_name()) {
                    (Some(parent), Some(name)) => {
                        missing.push(name.to_owned());
                        existing = parent;
                    }
                    _ => return Ok(lexical),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(root: &Path) -> Cache {
        Cache {
            root: root.to_owned(),
            max_output: 64,
        }
    }

    // A stored output is read back; a changed source, ID, codec or setting is another key.
    #[test]
    fn entries_round_trip_and_keys_cover_every_input() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = cache(dir.path());
        let id: AssetId = "art/a.png".parse()?;
        let key = Cache::key("texture", &("bc7", true), &id, b"source")?;
        let progress = Progress::holding();
        let encoded = cache.get_or_encode(&key, &progress, |_| Ok(()), || Ok(b"encoded".to_vec()))?;
        assert_eq!(encoded, b"encoded");
        let cached = cache.get_or_encode(&key, &progress, |_| Ok(()), || Err("not cached".into()))?;
        assert_eq!(cached, b"encoded");

        let other: AssetId = "art/b.png".parse()?;
        let keys = [
            Cache::key("texture", &("bc7", true), &id, b"source2")?,
            Cache::key("texture", &("bc7", false), &id, b"source")?,
            Cache::key("audio", &("bc7", true), &id, b"source")?,
            Cache::key("texture", &("bc7", true), &other, b"source")?,
        ];
        for other in &keys {
            assert_ne!(cache.path(other), cache.path(&key));
        }
        assert_eq!(progress.held(), Vec::<String>::new());
        Ok(())
    }

    // A truncated, foreign or altered entry, or one the validator refuses, is a warned miss and is rewritten.
    #[test]
    fn bad_entries_are_misses_that_are_rewritten() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = cache(dir.path());
        let id: AssetId = "art/a.png".parse()?;
        let key = Cache::key("texture", &1, &id, b"source")?;
        let path = cache.path(&key);
        let encode = || Ok(b"encoded".to_vec());
        cache.get_or_encode(&key, &Progress::holding(), |_| Ok(()), encode)?;
        let good = fs::read(&path)?;
        let mut altered = good.clone();
        *altered.last_mut().ok_or("empty")? ^= 1;
        let mut foreign = good.clone();
        foreign[MAGIC.len()] ^= 1;
        let mut oversized = good.clone();
        oversized.extend([0; 64]);
        for (bytes, reason) in [
            (good[..HEADER_BYTES - 1].to_vec(), "truncated entry"),
            (foreign, "not an entry for this key"),
            (altered, "output hash mismatch"),
            (oversized, "exceeding the configured limit"),
            (good.clone(), "refused"),
        ] {
            fs::write(&path, &bytes)?;
            let progress = Progress::holding();
            let output = cache.get_or_encode(
                &key,
                &progress,
                |_| {
                    if bytes == good {
                        Err("refused".into())
                    } else {
                        Ok(())
                    }
                },
                encode,
            )?;
            assert_eq!(output, b"encoded");
            let held = progress.held();
            assert!(
                held.len() == 1 && held[0].contains("ignoring a bad cache entry") && held[0].contains(reason),
                "{reason}: {held:?}"
            );
            assert_eq!(fs::read(&path)?, good, "{reason}");
        }
        Ok(())
    }

    // The cache directory is refused inside the package folder or the output directory, and is then not created.
    #[test]
    fn the_cache_is_refused_inside_the_package_or_the_output() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("package");
        let out = dir.path().join("out");
        fs::create_dir_all(&folder)?;
        for (root, what) in [
            (folder.join("cache"), "package folder"),
            (folder.clone(), "package folder"),
            (out.join("new/../cache"), "output directory"),
            (dir.path().join("elsewhere/../out/cache"), "output directory"),
        ] {
            let error = Cache::open(&root, &folder, &out, 64).err().ok_or("accepted")?;
            assert!(error.to_string().contains(what), "{error}");
            assert!(!root.exists() || root == folder, "{}", root.display());
        }
        Cache::open(&dir.path().join("cache"), &folder, &out, 64)?;
        assert!(dir.path().join("cache").is_dir());
        Ok(())
    }
}
