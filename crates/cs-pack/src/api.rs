//! Building packages and composing releases in process (ENG-164): what `cs-pack build` and `cs-pack release` do,
//! without the command line.

use std::{
    fmt,
    num::{NonZeroU64, NonZeroUsize},
    path::PathBuf,
    sync::Arc,
};

use cs_pack_core::{
    BlobHash, BlobStore, Channel, ClientVersions, DEFAULT_COMPRESSION_LEVEL, Limits, RealmId,
    ReleaseIdentity, ReleaseManifest,
};
use semver::Version;
use time::OffsetDateTime;

use crate::{
    build,
    cache::Cache,
    layout::PackageSpec,
    parallel,
    progress::{Progress, ProgressSink},
    releases,
};

/// The version of this library API: the engine crate version, so a tool that pins an engine tag pins the API.
/// Breaking changes are named in the changelog under the release that makes them (ENG-163, ENG-164).
pub const API_VERSION: &str = env!("CARGO_PKG_VERSION");

/// An error from [`build_package`] or [`compose_release`]. Its message is the one `cs-pack` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PackError {
    /// The options cannot be used: a compression level outside zstd's range, or a cache directory that cannot be
    /// created or lies inside the package folder or the output directory.
    Options(String),
    /// The folder package is invalid or could not be read, or the package could not be written.
    Build(String),
    /// The release is invalid (its packages, their assets, its created time or the limits) or could not be
    /// written.
    Release(String),
}

impl PackError {
    /// The error's message.
    pub fn message(&self) -> &str {
        match self {
            Self::Options(message) | Self::Build(message) | Self::Release(message) => message,
        }
    }
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for PackError {}

/// What [`build_package`] builds: a folder package (PKG-080) into a release store.
///
/// Make one with [`BuildOptions::new`] and set the other fields as needed. The defaults are those of `cs-pack build`
/// without flags or configuration, except that the default thread count is the available parallelism.
#[derive(Clone)]
#[non_exhaustive]
pub struct BuildOptions {
    /// The folder package, holding `package.toml`.
    pub folder: PathBuf,
    /// The release store the blobs and `packages/<name>/<version>.manifest` are written to.
    pub out: PathBuf,
    /// The folder package of the dependency that carries the profile, if not this one (`--profile`).
    pub profile: Option<PathBuf>,
    /// The number of threads to compile assets on, or `None` for the available parallelism (`--jobs`). The package
    /// is byte-identical for every count.
    pub jobs: Option<NonZeroUsize>,
    /// The encoder cache directory (`--cache`), outside the folder package and the output directory.
    pub cache: Option<PathBuf>,
    /// The size and count limits (`pack.max_*`).
    pub limits: Limits,
    /// The zstd level for new blobs (`pack.compression_level`).
    pub compression_level: i32,
    /// Where progress and warnings go. `None` prints the warnings to standard error and reports no progress.
    pub progress: Option<Arc<dyn ProgressSink>>,
}

impl BuildOptions {
    /// Build the folder package `folder` into the release store `out`, with the default settings.
    pub fn new(folder: impl Into<PathBuf>, out: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
            out: out.into(),
            profile: None,
            jobs: None,
            cache: None,
            limits: Limits::default(),
            compression_level: DEFAULT_COMPRESSION_LEVEL,
            progress: None,
        }
    }
}

impl fmt::Debug for BuildOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuildOptions")
            .field("folder", &self.folder)
            .field("out", &self.out)
            .field("profile", &self.profile)
            .field("jobs", &self.jobs)
            .field("cache", &self.cache)
            .field("limits", &self.limits)
            .field("compression_level", &self.compression_level)
            .field("progress", &self.progress.is_some())
            .finish()
    }
}

/// What [`build_package`] built.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BuildReport {
    /// The package's name and version, from its `package.toml`.
    pub package: PackageSpec,
    /// The hash of the package manifest blob, which `cs-pack build` prints.
    pub manifest_hash: BlobHash,
    /// The package index file written, `packages/<name>/<version>.manifest` in the store.
    pub index: PathBuf,
}

/// Build a package from a folder package (PKG-080) into a release store, as `cs-pack build` does: validate the
/// folder, compile its assets, write their blobs and the package manifest, and write the package index.
///
/// Progress and warnings go to `options.progress`; without one, the warnings are printed to standard error.
pub fn build_package(options: &BuildOptions) -> Result<BuildReport, PackError> {
    let store = store(&options.out, options.limits, options.compression_level)?;
    let cache = options
        .cache
        .as_deref()
        .map(|dir| Cache::open(dir, &options.folder, &options.out, options.limits.max_asset_size))
        .transpose()
        .map_err(|error| PackError::Options(error.to_string()))?;
    let progress = Progress::reporting(options.progress.clone());
    progress.start();
    build::package_with(
        &options.folder,
        &options.out,
        options.profile.as_deref(),
        &store,
        &progress,
        build::Options {
            jobs: options.jobs.unwrap_or_else(parallel::default_jobs),
            cache: cache.as_ref(),
        },
    )
    .map_err(|error| PackError::Build(error.to_string()))
}

/// What [`compose_release`] composes: an unsigned release of packages already built into a release store.
///
/// Make one with [`ReleaseOptions::new`] and set the other fields as needed.
#[derive(Clone)]
#[non_exhaustive]
pub struct ReleaseOptions {
    /// The release store holding the packages; the release is written to `channels/<channel>.release` in it.
    pub out: PathBuf,
    /// The realm, channel and release number.
    pub identity: ReleaseIdentity,
    /// The release time. It is stored in UTC.
    pub created: OffsetDateTime,
    /// The packages, from bottom to top of the stack.
    pub packages: Vec<PackageSpec>,
    /// The minimum and recommended client versions, `0.0.0` by default.
    pub client: ClientVersions,
    /// The size and count limits (`pack.max_*`).
    pub limits: Limits,
    /// The zstd level for new blobs (`pack.compression_level`).
    pub compression_level: i32,
    /// Where progress and warnings go. `None` prints the warnings to standard error and reports no progress.
    pub progress: Option<Arc<dyn ProgressSink>>,
}

impl ReleaseOptions {
    /// Release `number` of `realm` on `channel`, created at `created`, of `packages` in the store `out`, with the
    /// default settings.
    pub fn new(
        out: impl Into<PathBuf>,
        realm: RealmId,
        channel: Channel,
        number: NonZeroU64,
        created: OffsetDateTime,
        packages: Vec<PackageSpec>,
    ) -> Self {
        Self {
            out: out.into(),
            identity: ReleaseIdentity {
                realm,
                channel,
                release: number,
            },
            created,
            packages,
            client: ClientVersions {
                minimum: Version::new(0, 0, 0),
                recommended: Version::new(0, 0, 0),
            },
            limits: Limits::default(),
            compression_level: DEFAULT_COMPRESSION_LEVEL,
            progress: None,
        }
    }
}

impl fmt::Debug for ReleaseOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReleaseOptions")
            .field("out", &self.out)
            .field("identity", &self.identity)
            .field("created", &self.created)
            .field("packages", &self.packages)
            .field("client", &self.client)
            .field("limits", &self.limits)
            .field("compression_level", &self.compression_level)
            .field("progress", &self.progress.is_some())
            .finish()
    }
}

/// What [`compose_release`] wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReleaseReport {
    /// The release, with its packages pinned to their manifest hashes.
    pub manifest: ReleaseManifest,
    /// The unsigned release file, `channels/<channel>.release` in the store.
    pub release_file: PathBuf,
    /// The list of server-only blob hashes, `server-only.txt` in the store (OPS-010).
    pub server_only_file: PathBuf,
}

/// Compose an unsigned release from packages in a release store, as `cs-pack release` does: pin each package's
/// manifest, resolve and validate the stack, and write the release file and the server-only blob list. A signature
/// file left from an earlier release of the channel is removed.
///
/// Progress and warnings go to `options.progress`; without one, the warnings (the profile's own load warnings
/// included) are printed to standard error ([`ProgressSink`]).
pub fn compose_release(options: &ReleaseOptions) -> Result<ReleaseReport, PackError> {
    let store = store(&options.out, options.limits, options.compression_level)?;
    let progress = Progress::reporting(options.progress.clone());
    progress.start();
    releases::compose(
        &store,
        &options.out,
        options.identity.clone(),
        options.created,
        &options.packages,
        options.client.clone(),
        &progress,
    )
    .map_err(|error| PackError::Release(error.to_string()))
}

fn store(root: &std::path::Path, limits: Limits, compression_level: i32) -> Result<BlobStore, PackError> {
    BlobStore::new(root, limits)
        .with_compression_level(compression_level)
        .map_err(|error| PackError::Options(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use cs_platform::config::LoadOptions;

    use super::*;
    use crate::{config::Settings, progress::Phase};

    // ENG-164: options made with `new` carry the settings `cs-pack` uses without flags or configuration.
    #[test]
    fn eng_164_options_default_to_the_command_line_defaults() {
        let config = crate::config::registry()
            .unwrap()
            .load(LoadOptions::default(), &[])
            .unwrap();
        let settings = Settings::load(&config).unwrap();
        let build = BuildOptions::new("input", "store");
        assert_eq!(build.limits, settings.limits);
        assert_eq!(build.compression_level, settings.compression_level);
        assert_eq!((build.profile, build.jobs, build.cache), (None, None, None));
        let release = ReleaseOptions::new(
            "store",
            "test-realm".parse().unwrap(),
            "live".parse().unwrap(),
            NonZeroU64::MIN,
            OffsetDateTime::UNIX_EPOCH,
            Vec::new(),
        );
        assert_eq!(release.limits, settings.limits);
        assert_eq!(release.compression_level, settings.compression_level);
        assert_eq!(release.client.minimum, Version::new(0, 0, 0));
        assert_eq!(release.client.recommended, Version::new(0, 0, 0));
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

        fn total(&self, total: usize) {
            self.0.lock().unwrap().push(format!("total {total}"));
        }

        fn advance(&self, count: usize) {
            self.0.lock().unwrap().push(format!("advance {count}"));
        }

        fn diagnostic(&self, message: &str) {
            self.0.lock().unwrap().push(format!("warning {message}"));
        }
    }

    // ENG-164: the library reports progress and warnings to the caller's sink, held warnings in input order, and
    // without a sink prints the warnings to standard error (`sink_tests`).
    #[test]
    fn eng_164_a_sink_receives_progress_and_warnings_in_order() {
        let recorder = Arc::new(Recorder::default());
        let progress = Progress::reporting(Some(recorder.clone()));
        progress.start();
        progress.phase(Phase::Tables);
        progress.total(3);
        progress.advance(2);
        progress.diagnostic(format_args!("first"));
        let held = Progress::holding();
        held.diagnostic(format_args!("second"));
        held.diagnostic(format_args!("third"));
        progress.replay(held);
        assert_eq!(
            *recorder.0.lock().unwrap(),
            [
                "start",
                "tables",
                "total 3",
                "advance 2",
                "warning first",
                "warning second",
                "warning third"
            ]
        );
    }

    // ENG-164: an error's message is the one the command line prints.
    #[test]
    fn eng_164_errors_show_their_message() {
        let error = PackError::Release("channels/live.release: too many packages".to_owned());
        assert_eq!(error.to_string(), error.message());
        assert_eq!(error.to_string(), "channels/live.release: too many packages");
    }
}
