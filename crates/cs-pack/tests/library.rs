//! ENG-164: building a package and composing a release through the library API, without the command line.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::{
    collections::BTreeMap,
    fs,
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use cs_pack::{
    BuildOptions, PackError, PackageSpec, Phase, ProgressSink, ReleaseOptions, build_package,
    compose_release,
    time::{OffsetDateTime, format_description::well_known::Rfc3339},
};
use cs_pack_core::{BlobHash, BlobStore, Limits, PackageManifest, ReleaseManifest, Role};

const RULES: &str = "[kinds]\nraw = [\"**\"]\n[roles]\nserver = [\"private/**\"]\nclient = [\"client/**\"]\n";
const CREATED: &str = "2026-01-01T05:00:00+05:00";

fn put(root: &Path, id: &str, bytes: impl AsRef<[u8]>) {
    let file = root.join(id);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}

/// A tiny synthetic folder package `base@1.0.0` with one asset of each role.
fn folder(root: &Path) {
    put(
        root,
        "package.toml",
        format!("name = \"base\"\nversion = \"1.0.0\"\n{RULES}"),
    );
    put(root, "shared.bin", "shared");
    put(root, "client/near.bin", "client bytes");
    put(root, "private/far.bin", "server bytes");
}

fn created() -> OffsetDateTime {
    OffsetDateTime::parse(CREATED, &Rfc3339).unwrap()
}

fn base() -> PackageSpec {
    "base@1.0.0".parse().unwrap()
}

fn release_options(out: &Path, packages: Vec<PackageSpec>) -> ReleaseOptions {
    ReleaseOptions::new(
        out,
        "test-realm".parse().unwrap(),
        "live".parse().unwrap(),
        NonZeroU64::new(3).unwrap(),
        created(),
        packages,
    )
}

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl ProgressSink for Recorder {
    fn start(&self) {
        self.0.lock().unwrap().push("start".to_owned());
    }

    fn phase(&self, phase: Phase) {
        self.0.lock().unwrap().push(phase.name().to_owned());
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, at: &Path, result: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, result);
            } else {
                result.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

// ENG-164: a tool builds a package from a folder package and composes a release with its realm, channel, number,
// created time and packages in process; the outputs read back with cs-pack-core's readers.
#[test]
fn eng_164_library_builds_a_package_and_composes_a_release() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let out = dir.path().join("store");
    folder(&input);

    let recorder = Arc::new(Recorder::default());
    let mut options = BuildOptions::new(&input, &out);
    options.jobs = Some(NonZeroUsize::MIN);
    options.progress = Some(recorder.clone());
    let built = build_package(&options).unwrap();
    assert_eq!(built.package, base());
    assert_eq!(built.index, out.join("packages/base/1.0.0.manifest"));
    assert_eq!(
        fs::read_to_string(&built.index).unwrap(),
        format!("{}\n", built.manifest_hash)
    );
    let events = recorder.0.lock().unwrap().clone();
    assert_eq!(events.first().map(String::as_str), Some("start"));
    assert_eq!(events.last().map(String::as_str), Some("writing"));

    let store = BlobStore::new(&out, Limits::default());
    let manifest = PackageManifest::read(&store, built.manifest_hash).unwrap();
    assert_eq!(manifest.name().as_str(), "base");
    let assets: Vec<(&str, Role, BlobHash)> = manifest
        .assets()
        .iter()
        .map(|asset| (asset.id.as_str(), asset.role, asset.hash))
        .collect();
    assert_eq!(
        assets,
        [
            ("client/near.bin", Role::Client, BlobHash::digest(b"client bytes")),
            ("private/far.bin", Role::Server, BlobHash::digest(b"server bytes")),
            ("shared.bin", Role::Both, BlobHash::digest(b"shared")),
        ]
    );

    let mut options = release_options(&out, vec![built.package.clone()]);
    options.client.minimum = "1.2.3".parse().unwrap();
    let report = compose_release(&options).unwrap();
    assert_eq!(report.release_file, out.join("channels/live.release"));
    assert_eq!(report.server_only_file, out.join("server-only.txt"));
    let read =
        ReleaseManifest::decode_zstd(&fs::read(&report.release_file).unwrap(), &Limits::default()).unwrap();
    assert_eq!(read, report.manifest);
    let identity = read.identity();
    assert_eq!(identity.realm.to_string(), "test-realm");
    assert_eq!(identity.channel.to_string(), "live");
    assert_eq!(identity.release.get(), 3);
    // The created time is stored in UTC.
    assert_eq!(read.created(), created());
    assert!(read.created().offset().is_utc());
    assert_eq!(read.client().minimum.to_string(), "1.2.3");
    assert_eq!(read.packages().len(), 1);
    assert_eq!(read.packages()[0].name.as_str(), "base");
    assert_eq!(read.packages()[0].manifest_hash, built.manifest_hash);
    assert_eq!(
        fs::read_to_string(&report.server_only_file).unwrap(),
        format!("{}\n", BlobHash::digest(b"server bytes"))
    );
}

// ENG-164: invalid input comes back as an error value, without a panic or a process exit, and writes no release.
#[test]
fn eng_164_invalid_input_returns_an_error_value() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let out = dir.path().join("store");

    let missing = build_package(&BuildOptions::new(&input, &out)).unwrap_err();
    assert!(matches!(missing, PackError::Build(_)), "{missing:?}");
    assert!(missing.to_string().contains("package.toml"), "{missing}");

    folder(&input);
    let mut options = BuildOptions::new(&input, &out);
    options.compression_level = 1000;
    let error = build_package(&options).unwrap_err();
    assert!(matches!(error, PackError::Options(_)), "{error:?}");
    let mut options = BuildOptions::new(&input, &out);
    options.cache = Some(input.join("cache"));
    let error = build_package(&options).unwrap_err();
    assert!(matches!(error, PackError::Options(_)), "{error:?}");
    assert!(error.message().contains("outside the package folder"), "{error}");
    assert!(!out.join("packages").exists());

    build_package(&BuildOptions::new(&input, &out)).unwrap();
    let error = compose_release(&release_options(&out, vec!["absent@1.0.0".parse().unwrap()])).unwrap_err();
    assert!(matches!(error, PackError::Release(_)), "{error:?}");
    assert!(error.to_string().contains("absent"), "{error}");
    let mut options = release_options(&out, vec![base(), base()]);
    options.limits.max_packages_per_release = 1;
    let error = compose_release(&options).unwrap_err();
    assert!(matches!(error, PackError::Release(_)), "{error:?}");
    assert!(error.to_string().contains("packages per release"), "{error}");
    assert!(!out.join("channels").exists());
}

// ENG-164: the cs-pack binary and the library write byte-identical stores for the same inputs and settings, and the
// binary prints the library's manifest hash.
#[test]
fn eng_164_cli_and_library_write_identical_output() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let by_cli = dir.path().join("cli");
    let by_library = dir.path().join("library");
    folder(&input);
    // Large enough that the compression level changes the stored bytes.
    let rows: String = (0..20_000u32)
        .map(|row| format!("row {row} value {}\n", row.wrapping_mul(2_654_435_761) % 9_973))
        .collect();
    put(&input, "rows.bin", rows);

    let cs_pack = |args: &[&str], paths: &[&Path]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cs-pack"));
        for name in [
            "SOURCE_DATE_EPOCH",
            "CS_PACK_COMPRESSION_LEVEL",
            "CS_PACK_MAX_ASSET_SIZE",
            "CS_PACK_MAX_MANIFEST_SIZE",
            "CS_PACK_MAX_ASSETS_PER_PACKAGE",
            "CS_PACK_MAX_PACKAGES_PER_RELEASE",
        ] {
            command.env_remove(name);
        }
        let output = command.args(args).args(paths).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let printed = cs_pack(
        &[
            "build",
            "--quiet",
            "--jobs",
            "2",
            "--set",
            "pack.compression_level=3",
            "--out",
        ],
        &[&by_cli, &input],
    );
    cs_pack(
        &[
            "release",
            "--quiet",
            "--set",
            "pack.compression_level=3",
            "--realm",
            "test-realm",
            "--channel",
            "live",
            "--number",
            "3",
            "--created",
            CREATED,
            "--package",
            "base@1.0.0",
            "--client-minimum",
            "1.2.3",
            "--out",
        ],
        &[&by_cli],
    );

    let mut options = BuildOptions::new(&input, &by_library);
    options.jobs = NonZeroUsize::new(2);
    options.compression_level = 3;
    let built = build_package(&options).unwrap();
    assert_eq!(printed, format!("{}\n", built.manifest_hash));
    let mut options = release_options(&by_library, vec![built.package]);
    options.compression_level = 3;
    options.client.minimum = "1.2.3".parse().unwrap();
    compose_release(&options).unwrap();

    let files = snapshot(&by_library);
    assert!(files.contains_key(Path::new("channels/live.release")));
    assert_eq!(snapshot(&by_cli), files);
}
