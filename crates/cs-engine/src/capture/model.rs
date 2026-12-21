//! REF-010/013/014/016 capture manifests. This module has no renderer or file-system dependencies.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path};

use cs_formats::font::raster_settings::RasterSettings;
use serde::Deserialize;

use super::front::{self, Align, At, Front, State};

pub const MAX_CAPTURE_BYTES: usize = 1024 * 1024;
pub const MAX_TICKS: u32 = 1_000_000;
pub const TICKS_PER_SECOND: u32 = 30;
pub const DEFAULT_SEQUENCE_STEP: f64 = 0.033333333;
const MAX_FRAMES: u32 = 100_000;
/// REF-004: the client of every capture without a `client` field (the captures recorded before Q-1960).
pub const DEFAULT_CLIENT: &str = "client-1534";

#[derive(Debug, Deserialize)]
pub struct Capture {
    pub id: Option<String>,
    /// REF-004 (Q-1960): the client version the capture recorded; absent means [`DEFAULT_CLIENT`].
    pub client: Option<String>,
    pub kind: Option<Kind>,
    pub zone: Option<String>,
    pub zone_row: Option<u32>,
    #[serde(default)]
    pub date: CaptureDate,
    #[serde(default)]
    pub settle: Settle,
    pub camera: Option<Camera>,
    #[serde(default)]
    pub camera_path: Vec<CameraKey>,
    pub viewport: Option<Viewport>,
    pub time_of_day: Option<u32>,
    pub weather: Option<Weather>,
    #[serde(default)]
    pub settings: BTreeMap<String, toml::Value>,
    #[serde(default)]
    pub scene: Scene,
    #[serde(default)]
    pub opaque: Vec<Opaque>,
    pub text_face: Option<TextFace>,
    /// REF-034 (Q-1771): the registry windows every frame of the capture shows, the UI regions of the report; without
    /// the list the replay's own open windows stand in.
    pub windows: Option<Vec<String>>,
    pub milestone: Option<Milestone>,
    /// REF-035 (Q-1996): `shared` for a capture recorded from the shared setup; absent for one recorded before it.
    pub setup: Option<Setup>,
    pub frames: Option<Vec<Frame>>,
    /// REF-014 (Q-2063, Q-2069): where the watcher's chase (INP-084) of a placement ends, for a `sequence` capture
    /// that ends one in view, whichever frame form it uses.
    pub chase_stop: Option<ChaseStop>,
    pub tolerance: Option<Tolerance>,
    #[serde(default)]
    pub omit: Vec<Omit>,
    /// Q-2037 (REF-033): `[[cloud_phase]]`, the cloud offsets the replay draws at a checkpoint's compared frame.
    #[serde(default)]
    pub cloud_phase: Vec<CloudPhase>,
    /// Q-2040 (REF-033): `[[preview_phase]]`, the inventory preview's `idle` clip time the replay draws at a
    /// checkpoint's compared frame (IWN-023).
    #[serde(default)]
    pub preview_phase: Vec<PreviewPhase>,
    pub notes: Option<String>,
    pub sequence: Option<Sequence>,
    pub timing: Option<Timing>,
    pub front: Option<Front>,
    pub align: Option<Align>,
    // Legacy single-object shorthand for developer screenshots.
    asset: Option<String>,
    clip: Option<ClipRef>,
    frame: Option<f32>,
    time: Option<f64>,
    pose: Option<BindPose>,
}

/// Q-1979: keys captures no longer carry (Q-1978: nothing is masked; no UI-only compare), refused as unknown keys
/// rather than warned about, at the root and in a `[[frames]]` entry.
const REFUSED: [&str; 4] = ["mask", "vary", "log_text", "compare"];

fn refused(key: &str) -> Result<(), String> {
    if REFUSED.contains(&key) {
        return Err(format!("unknown field `{key}` (Q-1979: nothing is masked)"));
    }
    Ok(())
}

/// Q-2037 (REF-033): one `[[cloud_phase]]` entry: at the checkpoint `checkpoint`, the frame the report compares draws
/// the sky's clouds with offsets oₖ = `cloud_scroll`[k] × `seconds`, wrapped as ENV-043 wraps them, whatever the sky's
/// own scroll accumulator holds.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudPhase {
    pub checkpoint: String,
    pub seconds: f64,
    /// Prose: how the value was fitted.
    #[serde(default)]
    pub notes: Option<String>,
}

/// Q-2037: checks a capture's `[[cloud_phase]]` entries on their own: each names a checkpoint and has a finite,
/// nonnegative `seconds`, and no two name the same checkpoint. Whether the checkpoints exist is the reader's check,
/// which knows them ([`unknown_cloud_phase`]).
pub fn validate_cloud_phase(entries: &[CloudPhase]) -> Result<(), String> {
    validate_phase(
        "cloud_phase",
        "Q-2037",
        entries
            .iter()
            .map(|entry| (entry.checkpoint.as_str(), entry.seconds)),
    )
}

/// Q-2037: the error for the first `[[cloud_phase]]` entry whose checkpoint `known` does not hold, if any.
pub fn unknown_cloud_phase(entries: &[CloudPhase], known: impl Fn(&str) -> bool) -> Result<(), String> {
    unknown_phase(
        "cloud_phase",
        "Q-2037",
        entries.iter().map(|entry| entry.checkpoint.as_str()),
        known,
    )
}

/// Q-2040 (REF-033, IWN-023): one `[[preview_phase]]` entry: at the checkpoint `checkpoint`, the frame the report
/// compares draws the inventory preview's `idle` clip at `seconds` of its clock, wrapped by the clip's length, whatever
/// the clock had added up; the clock goes on from there.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewPhase {
    pub checkpoint: String,
    pub seconds: f64,
    /// Prose: how the value was fitted.
    #[serde(default)]
    pub notes: Option<String>,
}

/// Q-2040: checks a capture's `[[preview_phase]]` entries on their own, as [`validate_cloud_phase`] checks
/// `[[cloud_phase]]`'s: a checkpoint name, a finite, nonnegative `seconds`, one entry per checkpoint.
pub fn validate_preview_phase(entries: &[PreviewPhase]) -> Result<(), String> {
    validate_phase(
        "preview_phase",
        "Q-2040",
        entries
            .iter()
            .map(|entry| (entry.checkpoint.as_str(), entry.seconds)),
    )
}

/// Q-2040: the error for the first `[[preview_phase]]` entry whose checkpoint `known` does not hold, if any.
pub fn unknown_preview_phase(entries: &[PreviewPhase], known: impl Fn(&str) -> bool) -> Result<(), String> {
    unknown_phase(
        "preview_phase",
        "Q-2040",
        entries.iter().map(|entry| entry.checkpoint.as_str()),
        known,
    )
}

/// The checks a phase table's entries (`table`, from question `question`) share, each as (checkpoint, seconds).
fn validate_phase<'a>(
    table: &str,
    question: &str,
    entries: impl IntoIterator<Item = (&'a str, f64)>,
) -> Result<(), String> {
    let mut names = BTreeSet::new();
    for (index, (checkpoint, seconds)) in entries.into_iter().enumerate() {
        let number = index + 1;
        if checkpoint.trim().is_empty() {
            return Err(format!(
                "{table} entry {number} needs a checkpoint name ({question})"
            ));
        }
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(format!(
                "{table} entry {number} (checkpoint {checkpoint:?}) needs a finite, nonnegative `seconds`, not \
                 {seconds} ({question})"
            ));
        }
        if !names.insert(checkpoint) {
            return Err(format!(
                "duplicate {table} entry for checkpoint {checkpoint:?} ({question})"
            ));
        }
    }
    Ok(())
}

/// The error for the first of a phase table's `checkpoints` that `known` does not hold, if any.
fn unknown_phase<'a>(
    table: &str,
    question: &str,
    mut checkpoints: impl Iterator<Item = &'a str>,
    known: impl Fn(&str) -> bool,
) -> Result<(), String> {
    match checkpoints.find(|checkpoint| !known(checkpoint)) {
        Some(checkpoint) => Err(format!(
            "{table} names unknown checkpoint {checkpoint:?} ({question})"
        )),
        None => Ok(()),
    }
}

/// REF-035 (Q-1996): how a capture was recorded. Checks only a shared-setup recording can meet (`NO_ARRIVE`, Q-1994)
/// are errors for `shared` and warnings for a capture without the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Setup {
    /// Recorded from the shared setup (REF-035).
    Shared,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Screenshot,
    Sequence,
    Timing,
    Measurement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub struct Milestone(pub u32);

impl fmt::Display for Milestone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "M{}", self.0)
    }
}

impl TryFrom<String> for Milestone {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let error = "milestone must be M followed by a positive integer";
        let number = value.strip_prefix('M').ok_or(error)?;
        if number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(error);
        }
        Ok(Self(number.parse().map_err(|_| error)?))
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum TextFace {
    Stock(StockFace),
    Substitute(FontFamily),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StockFace {
    Stock,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FontFamily {
    pub family: String,
    pub regular: String,
    pub bold: String,
    pub italic: Option<String>,
    pub bold_italic: Option<String>,
    pub licence: String,
    pub raster: Option<RasterSettings>,
}

impl FontFamily {
    fn validate(&self) -> Result<(), String> {
        nonempty(&self.family, "text_face.family")?;
        for (field, file) in [
            ("regular", Some(self.regular.as_str())),
            ("bold", Some(self.bold.as_str())),
            ("italic", self.italic.as_deref()),
            ("bold_italic", self.bold_italic.as_deref()),
            ("licence", Some(self.licence.as_str())),
        ] {
            if let Some(file) = file
                && (file.trim().is_empty()
                    || file.contains('/')
                    || !matches!(Path::new(file).components().next(), Some(Component::Normal(_)))
                    || relative_file(file).is_err())
            {
                return Err(format!(
                    "text_face.{field} must be a file name in fonts/: {file:?}"
                ));
            }
        }
        Ok(())
    }
}

pub fn parse_font_manifest(bytes: &[u8]) -> Result<FontFamily, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FontManifest {
        text_face: FontFamily,
    }

    if bytes.len() > MAX_CAPTURE_BYTES {
        return Err("fonts.toml exceeds 1 MiB".into());
    }
    let manifest: FontManifest = toml::from_slice(bytes).map_err(|error| error.to_string())?;
    manifest.text_face.validate()?;
    Ok(manifest.text_face)
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Camera {
    pub position: [f32; 3],
    #[serde(alias = "target")]
    pub look_at: [f32; 3],
    pub up: [f32; 3],
    #[serde(alias = "fov_y_deg")]
    pub vertical_fov_deg: f32,
    pub near: f32,
    pub far: f32,
}

#[derive(Debug, Deserialize)]
pub struct CameraKey {
    pub t: f64,
    #[serde(flatten)]
    pub camera: Camera,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Weather {
    pub preset: u32,
    pub percent: u8,
}

/// A date in the profile's game calendar. ENV-002 also permits zero-valued months and days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct CaptureDate {
    pub year: u64,
    pub month: u16,
    pub day: u16,
}

impl Default for CaptureDate {
    fn default() -> Self {
        Self {
            year: 2026,
            month: 1,
            day: 15,
        }
    }
}

impl TryFrom<String> for CaptureDate {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let error = "date must be a quoted YYYY-MM-DD game date";
        let mut parts = value.split('-');
        let mut digits = |len| {
            parts
                .next()
                .filter(|part| part.len() == len && part.bytes().all(|b| b.is_ascii_digit()))
                .ok_or(error)
        };
        let date = Self {
            year: digits(4)?.parse().map_err(|_| error)?,
            month: digits(2)?.parse().map_err(|_| error)?,
            day: digits(2)?.parse().map_err(|_| error)?,
        };
        if parts.next().is_some() {
            return Err(error);
        }
        Ok(date)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default)]
pub struct Settle {
    pub lead: f64,
    pub frames: u32,
    pub step: f64,
    pub time_scale: f64,
}

impl Default for Settle {
    fn default() -> Self {
        Self {
            lead: 120.0,
            frames: 360,
            step: 1.0 / 30.0,
            time_scale: 10.0,
        }
    }
}

impl Settle {
    fn validate(self) -> Result<(), String> {
        if !self.lead.is_finite() || self.lead < 0.0 {
            return Err("settle.lead must be finite and nonnegative".into());
        }
        if self.frames > MAX_TICKS {
            return Err(format!("settle.frames must be in 0..={MAX_TICKS}"));
        }
        let seconds = self.step * f64::from(self.frames.max(1));
        let max_seconds = f64::from(MAX_TICKS) / f64::from(TICKS_PER_SECOND);
        if self.step < 0.000_000_001 || !(0.0..=max_seconds).contains(&seconds) {
            return Err(
                "settle.step must be at least one nanosecond and fit the recording time limit".into(),
            );
        }
        if !self.time_scale.is_finite() || self.time_scale <= 0.0 {
            return Err("settle.time_scale must be finite and positive".into());
        }
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct Scene {
    pub clear_colour: Option<String>,
    pub fog: Option<bool>,
    pub global_ambient: Option<[f32; 3]>,
    pub lights: Option<Vec<Light>>,
    #[serde(default)]
    pub objects: Vec<Object>,
}

#[derive(Debug, Deserialize)]
pub struct Light {
    #[serde(rename = "type")]
    pub kind: LightKind,
    pub direction: Option<[f32; 3]>,
    pub position: Option<[f32; 3]>,
    #[serde(default)]
    pub diffuse: [f32; 3],
    #[serde(default)]
    pub specular: [f32; 3],
    #[serde(default)]
    pub ambient: [f32; 3],
    pub range: Option<f32>,
    pub attenuation: Option<[f32; 3]>,
    pub inner: Option<f32>,
    pub outer: Option<f32>,
    pub falloff: Option<f32>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LightKind {
    Directional,
    Point,
    Spot,
}

#[derive(Debug, Deserialize)]
pub struct Object {
    pub asset: String,
    #[serde(default)]
    pub position: [f32; 3],
    #[serde(default)]
    pub heading: f32,
    pub scale: Option<Scale>,
    pub clip: Option<ClipRef>,
    pub frame: Option<f32>,
    pub action: Option<String>,
    pub time: Option<f64>,
    pub pose: Option<BindPose>,
    #[serde(default)]
    pub equipment: Equipment,
    pub trigger: Option<f64>,
    pub face: Option<u16>,
    pub hair: Option<u16>,
    #[serde(default)]
    pub play: Play,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(untagged)]
pub enum Scale {
    Uniform(f32),
    Axes([f32; 3]),
}

impl Scale {
    pub fn axes(self) -> [f32; 3] {
        match self {
            Self::Uniform(v) => [v; 3],
            Self::Axes(v) => v,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ClipRef {
    Index(usize),
    Name(String),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BindPose {
    Bind,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Play {
    #[default]
    Loop,
    Once,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Equipment {
    Looks(Vec<Equipped>),
    Overrides(EquipmentOverrides),
}

impl Default for Equipment {
    fn default() -> Self {
        Self::Looks(Vec::new())
    }
}

#[derive(Debug, Deserialize)]
pub struct Equipped {
    slot: u8,
    item: u32,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Deserialize)]
pub struct EquipmentOverrides {
    #[serde(default)]
    pub parts: BTreeMap<String, String>,
    #[serde(default)]
    pub plugs: BTreeMap<String, bool>,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(transparent)]
pub struct Rect(pub [u32; 4]);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opaque {
    pub rect: Rect,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
pub struct Frame {
    pub file: String,
    pub t: Option<f64>,
    pub align: Option<At>,
    pub state: Option<State>,
    pub milestone: Option<Milestone>,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Omit {
    ObjectEffects,
    WeatherParticles,
    EffectParticles,
}

/// REF-010's `tolerance`: overrides of TST-010's thresholds for the whole frame, and per world category or window
/// region (`regions`, Q-2035, Q-2044). Only a comparison that scores the frame per category and window region (the
/// session report, REF-034) applies `regions`; a runner that compares whole frames refuses a capture that carries
/// them.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tolerance {
    #[serde(default = "default_channel")]
    pub channel: u8,
    #[serde(default = "default_within")]
    pub within: f64,
    #[serde(default = "default_mean")]
    pub mean: f64,
    /// Required, unless the tolerance only carries `regions` and leaves the frame's thresholds at TST-010's.
    #[serde(default)]
    pub reason: String,
    /// Q-2035: per-category overrides, each scored on that category's pixels alone; Q-2044: in a capture scored by
    /// window regions, also per window region, scored on the pixels its window draws.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub regions: BTreeMap<String, RegionTolerance>,
}

/// The world categories `tolerance.regions` may name (Q-2035): the categories of the session report's category
/// image (REF-034), without its unclassified remainder.
pub const TOLERANCE_CATEGORIES: [&str; 5] = ["sky", "terrain", "object", "character", "effect"];

/// One category's or window region's override in `tolerance.regions` (Q-2035, Q-2044). A field it leaves out takes
/// the capture's own `tolerance` value, which defaults to TST-010's.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RegionTolerance {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub within: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean: Option<f64>,
    pub reason: String,
}

impl Tolerance {
    /// REF-010 and Q-2035: thresholds in range, a reason for every override and only known categories in `regions`.
    pub fn validate(&self) -> Result<(), String> {
        self.check(None)
    }

    /// Q-2044: as [`Self::validate`], for a capture scored by window regions, whose `regions` may also name a window
    /// region: a key that is not a world category must be a nonblank name `is_window` accepts.
    pub fn validate_with_windows(&self, is_window: impl Fn(&str) -> bool) -> Result<(), String> {
        self.check(Some(&is_window))
    }

    fn check(&self, is_window: Option<&dyn Fn(&str) -> bool>) -> Result<(), String> {
        let thresholds = |field: &str, within: f64, mean: f64| {
            if !(0.0..=1.0).contains(&within) {
                return Err(format!("{field}.within must be in 0..=1"));
            }
            if !(0.0..=255.0).contains(&mean) {
                return Err(format!("{field}.mean must be in 0..=255"));
            }
            Ok(())
        };
        thresholds("tolerance", self.within, self.mean)?;
        let defaults = Self::default();
        let frame_overridden =
            self.channel != defaults.channel || self.within != defaults.within || self.mean != defaults.mean;
        if frame_overridden || self.regions.is_empty() {
            nonempty(&self.reason, "tolerance.reason")?;
        }
        for (name, region) in &self.regions {
            let window = || !name.trim().is_empty() && is_window.is_some_and(|is_window| is_window(name));
            if !TOLERANCE_CATEGORIES.contains(&name.as_str()) && !window() {
                return Err(if is_window.is_some() {
                    format!(
                        "tolerance.regions names unknown category or window `{name}`; expected one of {} or a \
                         window region's name",
                        TOLERANCE_CATEGORIES.join(", ")
                    )
                } else {
                    format!(
                        "tolerance.regions names unknown category `{name}`; expected one of {}",
                        TOLERANCE_CATEGORIES.join(", ")
                    )
                });
            }
            let field = format!("tolerance.regions.{name}");
            if region.channel.is_none() && region.within.is_none() && region.mean.is_none() {
                return Err(format!("{field} must set channel, within or mean"));
            }
            let resolved = self.resolve(region);
            thresholds(&field, resolved.within, resolved.mean)?;
            nonempty(&region.reason, &format!("{field}.reason"))?;
        }
        Ok(())
    }

    /// Q-2035: for a runner that compares whole frames, without per-category scores: the tolerance, or an error for
    /// one with `regions`, which only a per-category comparison (the session report, REF-034) can apply.
    pub fn whole_frame(&self) -> Result<&Self, String> {
        match self.regions.keys().next() {
            Some(name) => Err(format!(
                "tolerance.regions ({name}) needs per-category scores, which only a session or setup capture's \
                 report gives; this capture is compared as a whole frame"
            )),
            None => Ok(self),
        }
    }

    /// Q-2035: the thresholds a category is scored under, `None` for a category without its own override.
    pub fn region(&self, category: &str) -> Option<Self> {
        self.regions.get(category).map(|region| self.resolve(region))
    }

    fn resolve(&self, region: &RegionTolerance) -> Self {
        Self {
            channel: region.channel.unwrap_or(self.channel),
            within: region.within.unwrap_or(self.within),
            mean: region.mean.unwrap_or(self.mean),
            reason: region.reason.clone(),
            regions: BTreeMap::new(),
        }
    }
}

fn default_channel() -> u8 {
    8
}

fn default_within() -> f64 {
    0.99
}

fn default_mean() -> f64 {
    2.0
}

impl Default for Tolerance {
    fn default() -> Self {
        Self {
            channel: default_channel(),
            within: default_within(),
            mean: default_mean(),
            reason: String::new(),
            regions: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Sequence {
    pub rate: f64,
    pub start: f64,
    pub count: u32,
    pub files: String,
    #[serde(default = "default_sequence_step")]
    pub step: f64,
    /// Q-2069: `[sequence].chase_stop` is withdrawn for the top-level [`Capture::chase_stop`]; read only to refuse it.
    #[serde(default, rename = "chase_stop")]
    withdrawn_chase_stop: Option<serde::de::IgnoredAny>,
}

/// REF-014 (Q-2063): `chase_stop = { target, distance }`: the replay ends the watcher's chase of the placement `target`
/// on the same line at `distance` metres from it, cutting only the last step to land there.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChaseStop {
    /// A placement `id` of the capture's start.
    pub target: String,
    /// Metres, horizontal, from the target at which the chase ends.
    pub distance: f64,
}

impl ChaseStop {
    /// Checks the entry on its own: a nonempty target and a finite, positive distance. Whether the target names a
    /// placement is the reader's check, which knows the start.
    pub fn validate(&self) -> Result<(), String> {
        nonempty(&self.target, "chase_stop.target")?;
        if !self.distance.is_finite() || self.distance <= 0.0 {
            return Err(format!(
                "chase_stop.distance must be a finite number of metres above 0, got {} (Q-2063)",
                self.distance
            ));
        }
        Ok(())
    }
}

fn default_sequence_step() -> f64 {
    DEFAULT_SEQUENCE_STEP
}

#[derive(Debug)]
pub struct FilePattern<'a> {
    prefix: &'a str,
    suffix: &'a str,
    width: usize,
}

impl<'a> FilePattern<'a> {
    pub fn parse(pattern: &'a str) -> Result<Self, String> {
        let error = || format!("invalid sequence file pattern {pattern:?}; expected %d or %0Nd");
        let (prefix, conversion) = pattern.split_once('%').ok_or_else(error)?;
        let (width, suffix) = conversion.split_once('d').ok_or_else(error)?;
        let width = if width.is_empty() {
            0
        } else {
            width
                .strip_prefix('0')
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|n| (1..=16).contains(n))
                .ok_or_else(error)?
        };
        if suffix.contains('%') {
            return Err(error());
        }
        let pattern = Self {
            prefix,
            suffix,
            width,
        };
        relative_file(&pattern.file(0))?;
        Ok(pattern)
    }

    pub fn file(&self, index: u32) -> String {
        format!(
            "{}{index:0width$}{}",
            self.prefix,
            self.suffix,
            width = self.width
        )
    }
}

#[derive(Debug, Deserialize)]
pub struct Timing {
    pub start: String,
    pub tolerance: f64,
    pub file: String,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingKind {
    Animation,
    Sound,
    EffectTrigger,
}

impl TimingKind {
    pub fn columns(self) -> &'static [&'static str] {
        match self {
            Self::Animation => &["t", "event", "frame_before", "frame_after"],
            Self::Sound => &["t", "mark", "sound_column", "sound_id"],
            Self::EffectTrigger => &["t", "effect_capture", "effect_row", "sound_id", "sound_file"],
        }
    }
}

impl Timing {
    pub fn kind(&self) -> Option<TimingKind> {
        [
            TimingKind::Animation,
            TimingKind::Sound,
            TimingKind::EffectTrigger,
        ]
        .into_iter()
        .find(|kind| {
            self.columns
                .iter()
                .map(String::as_str)
                .eq(kind.columns().iter().copied())
        })
    }
}

pub fn parse(bytes: &[u8]) -> Result<(Capture, Vec<String>), String> {
    if bytes.len() > MAX_CAPTURE_BYTES {
        return Err("capture file exceeds 1 MiB".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let de = toml::de::Deserializer::parse(text).map_err(|error| error.to_string())?;
    let mut warnings = Vec::new();
    let mut capture: Capture = serde_ignored::deserialize(de, |path| {
        warnings.push(format!("unknown field {}", path.to_string().replace(".?.", ".")));
    })
    .map_err(|error| error.to_string())?;
    for warning in &warnings {
        refused(warning.trim_start_matches("unknown field "))?;
    }
    capture.validate(&mut warnings)?;
    warnings.sort();
    Ok((capture, warnings))
}

impl Capture {
    pub fn kind(&self) -> Kind {
        self.kind.unwrap_or_default()
    }

    /// Interpolate a recorded world camera at the given time, holding the final pose.
    pub fn camera_at(&self, seconds: f64) -> Option<Camera> {
        let after = self.camera_path.partition_point(|key| key.t <= seconds);
        let Some(left) = self.camera_path.get(after.saturating_sub(1)) else {
            return self.camera;
        };
        let Some(right) = self.camera_path.get(after).filter(|_| after > 0) else {
            return Some(left.camera);
        };
        let factor = ((seconds - left.t) / (right.t - left.t)) as f32;
        let lerp = |a: f32, b: f32| a * (1.0 - factor) + b * factor;
        let vector = |a: [f32; 3], b: [f32; 3]| {
            let [x, y, z] = a;
            let [bx, by, bz] = b;
            [lerp(x, bx), lerp(y, by), lerp(z, bz)]
        };
        let (a, b) = (left.camera, right.camera);
        Some(Camera {
            position: vector(a.position, b.position),
            look_at: vector(a.look_at, b.look_at),
            up: vector(a.up, b.up),
            vertical_fov_deg: lerp(a.vertical_fov_deg, b.vertical_fov_deg),
            near: lerp(a.near, b.near),
            far: lerp(a.far, b.far),
        })
    }

    fn validate(&mut self, warnings: &mut Vec<String>) -> Result<(), String> {
        if let Some(id) = &self.id {
            nonempty(id, "id")?;
        }
        if let Some(zone) = &self.zone {
            nonempty(zone, "zone")?;
        }
        if self
            .zone_row
            .is_some_and(|row| !(1..=u32::from(u16::MAX)).contains(&row))
        {
            return Err("zone_row must be in 1..=65535".into());
        }
        if self.zone_row.is_some() && self.zone.is_none() {
            return Err("zone_row requires zone".into());
        }
        self.settle.validate()?;
        if self.zone.is_none() && self.time_of_day.is_some_and(|time| time >= 86_400) {
            return Err("time_of_day must be in 0..86400 seconds".into());
        }
        if let Some(weather) = &self.weather
            && weather.percent > 100
        {
            return Err(format!(
                "weather preset {} needs percent in 0..=100",
                weather.preset
            ));
        }
        if !self.camera_path.is_empty() {
            if self.camera.is_some() || self.zone.is_none() || !self.opaque.is_empty() {
                return Err(
                    "camera_path requires a zone and cannot be combined with camera or opaque regions".into(),
                );
            }
            if self.camera_path.len() > MAX_FRAMES as usize
                || self.camera_path.first().is_some_and(|key| key.t != 0.0)
                || self
                    .camera_path
                    .windows(2)
                    .any(|keys| matches!(keys, [a, b] if a.t >= b.t))
            {
                return Err("camera_path times must start at zero and increase strictly".into());
            }
            for key in &self.camera_path {
                tick_at(key.t)?;
                key.camera.validate()?;
            }
        }
        if let Some(camera) = &self.camera {
            camera.validate()?;
            if !self.opaque.is_empty() {
                return Err("opaque regions require a capture with no camera".into());
            }
        }
        if let Some(size) = self.viewport {
            if !(1..=16384).contains(&size.width) || !(1..=16384).contains(&size.height) {
                return Err("viewport dimensions must be in 1..=16384".into());
            }
        } else if matches!(self.kind(), Kind::Screenshot | Kind::Sequence) || !self.opaque.is_empty() {
            return Err("viewport is required for images and opaque regions".into());
        }
        for region in &self.opaque {
            validate_rect(region.rect, self.viewport)
                .map_err(|_| "opaque rectangle must be nonempty and within the viewport")?;
            nonempty(&region.reason, "opaque.reason")?;
        }
        if let Some(TextFace::Substitute(face)) = &self.text_face {
            face.validate()?;
        }
        for window in self.windows.iter().flatten() {
            nonempty(window, "windows entry")?;
        }
        if let Some(tolerance) = &self.tolerance {
            if self.kind() == Kind::Timing {
                return Err("timing captures use timing.tolerance in seconds".into());
            }
            // Q-2044: in a capture scored by window regions, `regions` may name a window region, and which windows
            // the registry has is known only to the run, which refuses an unknown one before it starts. A runner
            // that compares whole frames refuses any `regions` (`Tolerance::whole_frame`).
            tolerance.validate_with_windows(|_| true)?;
        }
        self.validate_recording(warnings)?;
        validate_cloud_phase(&self.cloud_phase)?;
        validate_preview_phase(&self.preview_phase)?;
        if let Some(align) = &self.align {
            if self.kind() != Kind::Sequence {
                return Err("align requires a sequence capture".into());
            }
            front::signed_time(align.t)?;
        }
        if let Some(front) = &self.front {
            for action in &front.actions {
                tick_at(action.wait)?;
                if action.action.is_none() && (action.input.is_none() || !action.args.is_empty()) {
                    return Err("front action needs action or input".into());
                }
            }
            if let Some(at) = &front.at {
                at.validate()?;
            }
            if let Some(state) = front.state {
                state.validate()?;
            }
        }
        self.scene.validate()?;
        if let Some(asset) = self.asset.take() {
            if !self.scene.objects.is_empty() {
                return Err("use either asset or scene.objects".into());
            }
            self.scene.objects.push(Object {
                asset,
                position: [0.0; 3],
                heading: 0.0,
                scale: None,
                clip: self.clip.take(),
                frame: self.frame.take(),
                action: None,
                time: self.time.take(),
                pose: self.pose.take(),
                equipment: Equipment::default(),
                trigger: None,
                face: None,
                hair: None,
                play: Play::Loop,
            });
        } else if self.clip.is_some() || self.frame.is_some() || self.time.is_some() || self.pose.is_some() {
            return Err("top-level clip, frame, time and pose require a top-level asset".into());
        }
        for (index, object) in self.scene.objects.iter().enumerate() {
            object.validate(warnings, index)?;
            if let Some(trigger) = object.trigger {
                let step = self
                    .sequence
                    .as_ref()
                    .map_or(DEFAULT_SEQUENCE_STEP, |sequence| sequence.step);
                sequence_tick_at(trigger, step)?;
            }
        }
        Ok(())
    }

    fn validate_recording(&self, warnings: &mut Vec<String>) -> Result<(), String> {
        if let Some(stop) = &self.chase_stop {
            if self.kind() != Kind::Sequence {
                return Err("chase_stop belongs to a sequence capture (REF-014, Q-2069)".into());
            }
            stop.validate()?;
        }
        match (self.kind(), &self.sequence, &self.frames, &self.timing) {
            (Kind::Sequence, Some(sequence), frames, None) => {
                if !sequence.rate.is_finite()
                    || sequence.rate <= 0.0
                    || !(1..=MAX_FRAMES).contains(&sequence.count)
                {
                    return Err(format!(
                        "sequence needs a positive rate and count in 1..={MAX_FRAMES}"
                    ));
                }
                if !(0.001..=0.1).contains(&sequence.step) {
                    return Err("sequence.step must be in 0.001..=0.1 seconds".into());
                }
                sequence.tick_at(sequence.start)?;
                sequence.tick_at(sequence.time(sequence.count - 1))?;
                if sequence.withdrawn_chase_stop.is_some() {
                    return Err(
                        "sequence.chase_stop is withdrawn: give chase_stop as a top-level key (REF-014, Q-2069)".into(),
                    );
                }
                let pattern = FilePattern::parse(&sequence.files)?;
                if let Some(frames) = frames {
                    let mut files = BTreeSet::new();
                    for frame in frames {
                        frame.validate()?;
                        if frame.t.is_some()
                            || frame.milestone.is_none()
                            || frame.align.is_some()
                            || frame.state.is_some()
                            || !frame.unknown.is_empty()
                        {
                            return Err("frames beside sequence require file and milestone".into());
                        }
                        if !files.insert(frame.file.as_str()) {
                            return Err(format!("duplicate entry for frame {:?}", frame.file));
                        }
                    }
                    for index in 0..sequence.count {
                        files.remove(pattern.file(index).as_str());
                        if files.is_empty() {
                            break;
                        }
                    }
                    if let Some(file) = files.first() {
                        return Err(format!("frame {file:?} is outside the sequence"));
                    }
                }
            }
            (Kind::Sequence, None, Some(frames), None) => {
                if frames.is_empty() || frames.len() > MAX_FRAMES as usize {
                    return Err(format!("frames must contain 1..={MAX_FRAMES} entries"));
                }
                let mut previous = 0.0;
                for (index, frame) in frames.iter().enumerate() {
                    frame.validate()?;
                    unknown_fields(warnings, &format!("frames.{index}"), &frame.unknown);
                    let t = frame.t.ok_or("frames without sequence require a time t")?;
                    tick_at(t)?;
                    if t < previous {
                        return Err("frames must be in nondecreasing time order".into());
                    }
                    previous = t;
                }
            }
            (Kind::Timing, None, None, Some(timing)) => {
                nonempty(&timing.start, "timing.start")?;
                tick_at(timing.tolerance)?;
                relative_file(&timing.file)?;
                if timing.columns.first().is_none_or(|name| name != "t")
                    || timing.columns.iter().any(|name| name.trim().is_empty())
                    || timing.columns.iter().collect::<BTreeSet<_>>().len() != timing.columns.len()
                {
                    return Err("timing.columns must start with t and contain unique nonempty names".into());
                }
            }
            (Kind::Sequence, ..) => {
                return Err("sequence capture needs sequence or a timed list of frames".into());
            }
            (Kind::Timing, ..) => return Err("timing capture needs a timing table".into()),
            (_, None, None, None) => {}
            _ => return Err("sequence, frames or timing do not match the capture kind".into()),
        }
        Ok(())
    }
}

impl Frame {
    fn validate(&self) -> Result<(), String> {
        relative_file(&self.file)?;
        for key in self.unknown.keys() {
            refused(key)?;
        }
        if self.align.is_some() && self.state.is_some() {
            return Err("frame may carry either align or state".into());
        }
        if let Some(align) = &self.align {
            align.validate()?;
        }
        if let Some(state) = self.state {
            state.validate()?;
        }
        Ok(())
    }
}

impl Sequence {
    pub fn tick_at(&self, time: f64) -> Result<u32, String> {
        sequence_tick_at(time, self.step)
    }

    pub fn time(&self, index: u32) -> f64 {
        self.start + f64::from(index) / self.rate
    }
}

pub fn sequence_tick_at(time: f64, step: f64) -> Result<u32, String> {
    let ticks = (time / step).round();
    if time < 0.0 || !(0.0..=f64::from(MAX_TICKS)).contains(&ticks) {
        return Err(format!(
            "time must be finite, nonnegative and within {MAX_TICKS} sequence ticks"
        ));
    }
    Ok(ticks as u32)
}

impl Camera {
    fn validate(&self) -> Result<(), String> {
        if !finite(self.position)
            || !finite(self.look_at)
            || !finite(self.up)
            || !(0.0 < self.vertical_fov_deg && self.vertical_fov_deg < 180.0)
            || !(0.0 < self.near && self.near < self.far && self.far.is_finite())
            || self.position == self.look_at
            || self.up == [0.0; 3]
        {
            return Err("invalid camera position, direction or projection".into());
        }
        Ok(())
    }
}

impl Scene {
    fn validate(&self) -> Result<(), String> {
        if let Some(colour) = &self.clear_colour
            && (colour.len() != 7
                || !colour
                    .strip_prefix('#')
                    .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit())))
        {
            return Err("clear_colour must be #rrggbb".into());
        }
        if self.global_ambient.is_some_and(|colour| !rgb(colour)) {
            return Err("global_ambient components must be in 0..=1".into());
        }
        if let Some(lights) = &self.lights {
            if lights.len() > 8 {
                return Err("scene supports at most eight lights".into());
            }
            for light in lights {
                light.validate()?;
            }
        }
        Ok(())
    }
}

impl Light {
    fn validate(&self) -> Result<(), String> {
        if !rgb(self.diffuse) || !rgb(self.specular) || !rgb(self.ambient) {
            return Err("light colours must be in 0..=1".into());
        }
        if matches!(self.kind, LightKind::Directional | LightKind::Spot)
            && self.direction.is_none_or(|v| !finite(v) || v == [0.0; 3])
        {
            return Err("directional and spot lights need a finite, nonzero direction".into());
        }
        if matches!(self.kind, LightKind::Point | LightKind::Spot)
            && (self.position.is_none_or(|v| !finite(v))
                || self.range.is_none_or(|v| !nonnegative_f32(v))
                || self
                    .attenuation
                    .is_none_or(|v| !v.into_iter().all(nonnegative_f32)))
        {
            return Err("point and spot lights need position, range and attenuation".into());
        }
        if matches!(self.kind, LightKind::Spot)
            && !matches!((self.inner, self.outer, self.falloff),
                (Some(inner), Some(outer), Some(falloff))
                if 0.0 <= inner && inner <= outer && outer <= std::f32::consts::PI && nonnegative_f32(falloff))
        {
            return Err("spot lights need valid inner, outer and falloff values".into());
        }
        Ok(())
    }
}

impl Object {
    fn validate(&self, warnings: &mut Vec<String>, index: usize) -> Result<(), String> {
        nonempty(&self.asset, "object.asset")?;
        if !finite(self.position)
            || !self.heading.is_finite()
            || self
                .scale
                .is_some_and(|s| !s.axes().into_iter().all(|v| v.is_finite() && v > 0.0))
        {
            return Err("object needs finite placement and strictly positive scale".into());
        }
        if self.pose.is_some() && (self.clip.is_some() || self.frame.is_some()) {
            return Err("bind pose cannot be combined with clip or frame".into());
        }
        if self.frame.is_some_and(|f| !nonnegative_f32(f)) {
            return Err("object.frame must be finite and nonnegative".into());
        }
        if let Some(action) = &self.action {
            nonempty(action, "object.action")?;
        }
        if let Some(time) = self.time {
            std::time::Duration::try_from_secs_f64(time).map_err(|error| format!("object.time: {error}"))?;
        }
        let field = format!("scene.objects.{index}.equipment");
        match &self.equipment {
            Equipment::Looks(items) => {
                let mut slots = BTreeSet::new();
                if items.len() > 32 || items.iter().any(|item| !slots.insert(item.slot)) {
                    return Err("equipment permits at most 32 distinct slots".into());
                }
                for (i, item) in items.iter().enumerate() {
                    unknown_fields(warnings, &format!("{field}.{i}"), &item.unknown);
                }
            }
            Equipment::Overrides(overrides) => unknown_fields(warnings, &field, &overrides.unknown),
        }
        Ok(())
    }

    /// Whether the object wears any item (ITM-072 and later dressing).
    pub fn equipped(&self) -> bool {
        matches!(&self.equipment, Equipment::Looks(items) if items.iter().any(|item| item.item != 0))
    }

    pub fn worn_items(&self) -> Vec<(u8, u32)> {
        match &self.equipment {
            Equipment::Looks(items) => items.iter().map(|item| (item.slot, item.item)).collect(),
            Equipment::Overrides(_) => Vec::new(),
        }
    }

    pub fn dressed(&self) -> bool {
        self.face.is_some()
            || self.hair.is_some()
            || matches!(&self.equipment, Equipment::Looks(items) if items.iter().any(|item| item.item != 0))
    }
}

pub fn tick_at(time: f64) -> Result<u32, String> {
    let ticks = time * f64::from(TICKS_PER_SECOND);
    // Decimal timestamps and i/rate can fall a few representable values below a tick boundary.
    let corrected = ticks + ticks.abs().max(1.0) * 4.0 * f64::EPSILON;
    if time < 0.0 || !ticks.is_finite() || corrected.floor() > f64::from(MAX_TICKS) {
        return Err(format!(
            "time must be finite, nonnegative and within {MAX_TICKS} animation ticks"
        ));
    }
    Ok(corrected.floor() as u32)
}

fn relative_file(file: &str) -> Result<(), String> {
    if file.is_empty()
        || file.contains(['\\', ':'])
        || file.chars().any(char::is_control)
        || !Path::new(file)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(format!(
            "recording path must be relative to the capture folder: {file:?}"
        ));
    }
    Ok(())
}

fn validate_rect(Rect([x, y, width, height]): Rect, viewport: Option<Viewport>) -> Result<(), String> {
    if width == 0
        || height == 0
        || viewport
            .is_none_or(|size| width > size.width.saturating_sub(x) || height > size.height.saturating_sub(y))
    {
        return Err("rectangle must be nonempty and within the viewport".into());
    }
    Ok(())
}

fn unknown_fields(warnings: &mut Vec<String>, prefix: &str, unknown: &BTreeMap<String, toml::Value>) {
    warnings.extend(unknown.keys().map(|key| format!("unknown field {prefix}.{key}")));
}

fn nonempty(text: &str, field: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(format!("{field} must be nonempty"));
    }
    Ok(())
}

fn finite(values: [f32; 3]) -> bool {
    values.into_iter().all(f32::is_finite)
}

fn rgb(values: [f32; 3]) -> bool {
    values.into_iter().all(|v| (0.0..=1.0).contains(&v))
}

fn nonnegative_f32(value: f32) -> bool {
    value.is_finite() && value >= 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_testdata::front::captures::FONT_MANIFEST;

    #[test]
    fn eng_114_camera_path_interpolates_and_holds_the_last_pose() {
        let key = |time, x| {
            format!(
                r#"
[[camera_path]]
t = {time}
position = [{x}, 1, 4]
look_at = [0, 1, 0]
up = [0, 1, 0]
vertical_fov_deg = 55
near = 0.01
far = 100.0
"#
            )
        };
        let scene = |first, last| {
            format!(
                "zone = 'zones/example.cszone'\n[viewport]\nwidth = 320\nheight = 240\n{}{}",
                key(first, 0),
                key(last, 4),
            )
        };
        let (capture, warnings) = parse(scene(0, 2).as_bytes()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(capture.camera_at(0.0).unwrap().position, [0.0, 1.0, 4.0]);
        assert_eq!(capture.camera_at(1.0).unwrap().position, [2.0, 1.0, 4.0]);
        assert_eq!(capture.camera_at(3.0).unwrap().position, [4.0, 1.0, 4.0]);
        assert!(parse(scene(0, 0).as_bytes()).is_err());
        assert!(parse(scene(1, 2).as_bytes()).is_err());
    }

    const VIEW: &str = r#"
[camera]
position = [0, 1, 4]
look_at = [0, 1, 0]
up = [0, 1, 0]
vertical_fov_deg = 55
near = 0.01
far = 100.0
[viewport]
width = 320
height = 240
"#;

    #[test]
    fn t_ref_01_ref_003_ref_010_validate_capture_font_tables() {
        let family = parse_font_manifest(FONT_MANIFEST.as_bytes()).unwrap();
        assert_eq!(family.family, "Synthetic Squares");
        assert_eq!(family.bold, "Bold.ttf");
        assert!(family.italic.is_none());

        let stock = format!("text_face = 'stock'\n{VIEW}");
        let (capture, warnings) = parse(stock.as_bytes()).unwrap();
        assert!(matches!(
            capture.text_face,
            Some(TextFace::Stock(StockFace::Stock))
        ));
        assert!(warnings.is_empty());
        let valid = format!("{VIEW}{FONT_MANIFEST}italic = 'Italic.ttf'\nbold_italic = 'Both.ttf'");
        let (capture, warnings) = parse(valid.as_bytes()).unwrap();
        let Some(TextFace::Substitute(family)) = capture.text_face else {
            panic!("expected a substitute");
        };
        assert_eq!(family.italic.as_deref(), Some("Italic.ttf"));
        assert_eq!(family.bold_italic.as_deref(), Some("Both.ttf"));
        assert!(warnings.is_empty());

        for invalid in [
            FONT_MANIFEST.replace("Regular.ttf", "../outside.ttf"),
            FONT_MANIFEST.replace("Bold.ttf", "/absolute.ttf"),
            FONT_MANIFEST.replace("LICENCE.txt", r"C:\\outside.txt"),
            FONT_MANIFEST.replace("LICENCE.txt", "dir/LICENCE.txt"),
            FONT_MANIFEST.replace("Regular.ttf", ".."),
            FONT_MANIFEST.replace("Synthetic Squares", ""),
            FONT_MANIFEST.replace("bold =", "unrecognised ="),
            format!("{FONT_MANIFEST}italic = 2"),
        ] {
            assert!(parse_font_manifest(invalid.as_bytes()).is_err(), "{invalid}");
            assert!(parse(format!("{VIEW}{invalid}").as_bytes()).is_err(), "{invalid}");
        }
        assert!(parse(format!("text_face = 'other'\n{VIEW}").as_bytes()).is_err());
        assert!(parse_font_manifest(b"text_face = 'stock'").is_err());
    }

    /// REF-034 (Q-1771): a capture may list the registry windows all its frames show; the list is optional, is
    /// read without an unknown-field warning, and refuses an empty name.
    /// Q-1979: `[[mask]]`, a frame's `mask`, `vary`, `log_text` and `compare` are refused as unknown keys, at the root
    /// and in a `[[frames]]` entry, with an error naming the key; other unknown keys stay warnings.
    #[test]
    fn q1996_setup_is_shared_or_absent() {
        let manifest =
            |setup: &str| format!("kind = 'sequence'\n{setup}\n{VIEW}\n[[frames]]\nfile = 'a.png'\nt = 0\n");
        let (capture, warnings) = parse(manifest("setup = 'shared'").as_bytes()).unwrap();
        assert_eq!((capture.setup, warnings.len()), (Some(Setup::Shared), 0));
        assert_eq!(parse(manifest("").as_bytes()).unwrap().0.setup, None);
        for setup in ["setup = 'other'", "setup = 'Shared'", "setup = true"] {
            let error = parse(manifest(setup).as_bytes())
                .err()
                .unwrap_or_else(|| panic!("{setup} loaded"));
            assert!(error.contains("setup"), "{setup}: {error}");
        }
    }

    #[test]
    fn q1979_old_mask_keys_are_refused_naming_the_key() {
        let frame = "[[frames]]\nfile = 'a.png'\nt = 0\n";
        for (key, root) in [
            ("mask", "[[mask]]\nrect = [0, 0, 1, 1]\nreason = 'old'\n"),
            ("vary", "vary = { runs = 4, why = 'clouds' }\n"),
            ("log_text", "log_text = 'scored'\n"),
            ("compare", "compare = 'ui'\n"),
        ] {
            let manifest = format!("kind = 'sequence'\n{VIEW}\n{frame}{root}");
            let error = parse(manifest.as_bytes())
                .err()
                .unwrap_or_else(|| panic!("{key} loaded"));
            assert!(
                error.contains(&format!("unknown field `{key}`")),
                "{key}: {error}"
            );
            let entry = format!("kind = 'sequence'\n{VIEW}\n{frame}{key} = [[0, 0, 1, 1]]\n");
            let error = parse(entry.as_bytes())
                .err()
                .unwrap_or_else(|| panic!("frame {key} loaded"));
            assert!(
                error.contains(&format!("unknown field `{key}`")),
                "frame {key}: {error}"
            );
        }
        let (_, warnings) =
            parse(format!("kind = 'sequence'\nfuture = 1\n{VIEW}\n{frame}").as_bytes()).unwrap();
        assert_eq!(warnings, ["unknown field future"]);
    }

    #[test]
    fn q1771_capture_lists_the_windows_its_frames_show() {
        let (capture, warnings) = parse(VIEW.as_bytes()).unwrap();
        assert_eq!(capture.windows, None);
        assert!(warnings.is_empty());

        let listed = format!("windows = ['panel', 'bag']\n{VIEW}");
        let (capture, warnings) = parse(listed.as_bytes()).unwrap();
        assert_eq!(capture.windows, Some(vec!["panel".into(), "bag".into()]));
        assert!(warnings.is_empty(), "{warnings:?}");

        let (capture, _) = parse(format!("windows = []\n{VIEW}").as_bytes()).unwrap();
        assert_eq!(capture.windows, Some(vec![]));

        for invalid in [
            "windows = ['panel', '']",
            "windows = [' ']",
            "windows = 'panel'",
            "windows = [1]",
        ] {
            assert!(
                parse(format!("{invalid}\n{VIEW}").as_bytes()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn t_ref_01_ref_003_validates_raster_in_both_manifests() {
        use cs_formats::font::raster_settings::{Advance, Hinting, Pen};

        let raster =
            "[text_face.raster]\nhinting = 'truetype_v40'\npen = 'whole'\nlevels = 3\ntable = [0, 90, 255]";
        let manifest = format!("{FONT_MANIFEST}{raster}");
        let global = parse_font_manifest(manifest.as_bytes()).unwrap().raster.unwrap();
        let (capture, warnings) = parse(format!("{VIEW}{manifest}").as_bytes()).unwrap();
        let Some(TextFace::Substitute(local)) = capture.text_face else {
            panic!("expected a substitute");
        };
        assert!(warnings.is_empty());
        assert_eq!(local.raster.as_ref(), Some(&global));
        assert_eq!(global.hinting, Hinting::TruetypeV40);
        assert_eq!(global.pen, Pen::Whole);
        assert_eq!(global.advance, None);
        assert_eq!(global.alpha(128), 90);

        let manifest = format!("{manifest}\nadvance = 'round'");
        let global = parse_font_manifest(manifest.as_bytes()).unwrap().raster.unwrap();
        let (capture, _) = parse(format!("{VIEW}{manifest}").as_bytes()).unwrap();
        let Some(TextFace::Substitute(local)) = capture.text_face else {
            panic!("expected a substitute");
        };
        assert_eq!(local.raster.as_ref(), Some(&global));
        assert_eq!(global.advance, Some(Advance::Round));

        for invalid in [
            "raster = true".into(),
            raster.replace("'truetype_v40'", "'light'"),
            raster.replace("'whole'", "'half'"),
            format!("{raster}\nadvance = 'floor'"),
            raster.replace("levels = 3", "levels = 1"),
            raster.replace("levels = 3", "levels = 257"),
            raster.replace("levels = 3", "levels = 3.0"),
            raster.replace("levels = 3", ""),
            raster.replace("[0, 90, 255]", "[0, 255]"),
            raster.replace("[0, 90, 255]", "[0, -1, 255]"),
            raster.replace("[0, 90, 255]", "[0, 256, 255]"),
            format!("{raster}\nextra = true"),
        ] {
            let manifest = format!("{FONT_MANIFEST}{invalid}");
            assert!(parse_font_manifest(manifest.as_bytes()).is_err(), "{invalid}");
            assert!(
                parse(format!("{VIEW}{manifest}").as_bytes()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn t_ref_01_ref_010_validate_opaque_regions() {
        const OPAQUE: &str = "\n[[opaque]]\nrect = [0, 3, 10, 9]\nreason = 'window body'\n";
        let view = "viewport = { width = 12, height = 12 }";
        let (capture, warnings) = parse(format!("{view}{OPAQUE}").as_bytes()).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(capture.opaque[0].rect.0, [0, 3, 10, 9]);
        assert_eq!(capture.opaque[0].reason, "window body");
        assert!(parse(format!("{VIEW}{OPAQUE}").as_bytes()).is_err());
        for invalid in [
            OPAQUE.replace("10, 9", "10, 10"),
            OPAQUE.replace("10, 9", "0, 9"),
            OPAQUE.replace("window body", " "),
            OPAQUE.replace("reason", "unknown"),
            format!("{OPAQUE}unexpected = 0"),
        ] {
            assert!(parse(format!("{view}{invalid}").as_bytes()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn t_ref_01_ref_010_ref_014_validate_milestones_and_intro_state() {
        let shot = format!("milestone = 'M10'\n{VIEW}\n[front]\nstate = {{ intro = {{ chars = 172 }} }}");
        let (capture, warnings) = parse(shot.as_bytes()).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(capture.milestone, Some(Milestone(10)));
        assert!(matches!(
            capture.front.unwrap().state,
            Some(State::Intro { chars: 172 })
        ));
        for invalid in [
            shot.replace("'M10'", "'10'"),
            shot.replace("'M10'", "'M0'"),
            shot.replace("'M10'", "'M+10'"),
            shot.replace("'M10'", "'M010'"),
            shot.replace("'M10'", "'M4294967296'"),
            shot.replace("chars = 172", "chars = -1"),
            shot.replace("chars = 172", "chars = 1.5"),
            shot.replace("chars = 172", "count = 172"),
            shot.replace("chars = 172", "chars = 172, extra = true"),
        ] {
            assert!(parse(invalid.as_bytes()).is_err(), "{invalid}");
        }

        let sequence = format!(
            "kind = 'sequence'\n{VIEW}\n[sequence]\nrate = 30\nstart = 0\ncount = 2\nfiles = 'f%d.png'\n\
             [[frames]]\nfile = 'f1.png'\nmilestone = 'M6'"
        );
        let (capture, warnings) = parse(sequence.as_bytes()).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(capture.frames.unwrap()[0].milestone, Some(Milestone(6)));
    }

    #[test]
    fn ref_010_013_014_016_parse_all_fields_and_warn_for_extensions() {
        let shot = format!(
            r##"
id = "viewer/synthetic"
kind = "screenshot"
zone = "zones/synthetic"
time_of_day = 43200
weather = {{ preset = 2, percent = 41, another = true }}
notes = "positions.csv carries t,x,y,z"
tolerance = {{ channel = 10, within = 0.985, mean = 3, reason = "Synthetic pixel differences" }}
omit = ["object_effects", "weather_particles"]
future = true
{VIEW}
[camera.future]
roll = 0.2
[settings]
"video.brightness" = 1.2
"future.library_option" = {{ enabled = true }}
[scene]
clear_colour = "#aabbcc"
fog = true
global_ambient = [0.1, 0.2, 0.3]
[[scene.lights]]
type = "directional"
direction = [1, 0, 0]
diffuse = [0.7, 0.7, 0.7]
specular = [0.3, 0.3, 0.3]
ambient = [0.1, 0.1, 0.1]
[[scene.lights]]
type = "point"
position = [1, 2, 3]
range = 30
attenuation = [1, 0, 0]
[[scene.lights]]
type = "spot"
position = [4, 5, 6]
direction = [0, -1, 0]
range = 10
attenuation = [1, 0.1, 0.01]
inner = 0.1
outer = 0.2
falloff = 1.0
[[scene.objects]]
asset = "characters/test.cschr"
position = [1, 2, 3]
heading = 1.5
scale = [1, 2, 3]
equipment = [{{ slot = 2, item = 5, enchant = 4 }}]
face = 1
hair = 2
clip = 0
frame = 41.5
play = "once"
[[scene.objects]]
asset = "effects/test"
trigger = 0.2
[[scene.objects]]
asset = "characters/bind.cschr"
pose = "bind"
equipment = []
[[scene.objects]]
asset = "meshes/test.glb"
scale = 2.0
frame = 0
"##
        );
        let (capture, warnings) = parse(shot.as_bytes()).unwrap();
        assert_eq!(capture.kind(), Kind::Screenshot);
        assert_eq!(capture.id.as_deref(), Some("viewer/synthetic"));
        assert_eq!(capture.zone.as_deref(), Some("zones/synthetic"));
        assert_eq!(capture.weather.unwrap().percent, 41);
        assert_eq!(capture.time_of_day, Some(43200));
        assert_eq!(capture.notes.as_deref(), Some("positions.csv carries t,x,y,z"));
        assert_eq!(capture.settings.len(), 2);
        let tolerance = capture.tolerance.unwrap();
        assert_eq!(tolerance.within, 0.985);
        assert_eq!(tolerance.channel, 10);
        assert_eq!(tolerance.mean, 3.0);
        assert_eq!(tolerance.reason, "Synthetic pixel differences");
        assert_eq!(capture.omit, [Omit::ObjectEffects, Omit::WeatherParticles]);
        assert_eq!(capture.scene.lights.unwrap().len(), 3);
        let [actor, effect, bind, shape] = capture.scene.objects.as_slice() else {
            panic!()
        };
        assert!(actor.dressed());
        assert_eq!((actor.face, actor.hair), (Some(1), Some(2)));
        assert_eq!(actor.play, Play::Once);
        assert_eq!(actor.frame, Some(41.5));
        assert_eq!(actor.scale.unwrap().axes(), [1.0, 2.0, 3.0]);
        assert_eq!(effect.trigger, Some(0.2));
        assert!(matches!(bind.pose, Some(BindPose::Bind)));
        assert!(!bind.dressed());
        assert_eq!(shape.frame, Some(0.0));
        for field in ["camera.future", "weather.another", "future", "enchant"] {
            assert!(
                warnings.iter().any(|warning| warning.ends_with(field)),
                "{warnings:?}"
            );
        }
        assert_eq!(warnings.len(), 4);
    }

    #[test]
    fn ref_010_world_fields_and_defaults() {
        let header =
            "zone = 'zones/synthetic.cszone'\ntime_of_day = 21\nweather = { preset = 3, percent = 88 }";
        let defaults = parse(format!("{header}\n{VIEW}").as_bytes()).unwrap().0;
        assert_eq!(defaults.zone_row, None);
        assert_eq!(
            defaults.date,
            CaptureDate {
                year: 2026,
                month: 1,
                day: 15
            }
        );
        assert_eq!(
            defaults.settle,
            Settle {
                lead: 120.0,
                frames: 360,
                step: 1.0 / 30.0,
                time_scale: 10.0
            }
        );

        let explicit = format!(
            r#"
{header}
zone_row = 42
date = "2120-05-30"
{VIEW}
[settle]
lead = 24
frames = 12
step = 0.25
time_scale = 8
future = true
"#
        );
        let (capture, warnings) = parse(explicit.as_bytes()).unwrap();
        assert_eq!(capture.zone_row, Some(42));
        assert_eq!(
            capture.date,
            CaptureDate {
                year: 2120,
                month: 5,
                day: 30
            }
        );
        assert_eq!(
            capture.settle,
            Settle {
                lead: 24.0,
                frames: 12,
                step: 0.25,
                time_scale: 8.0
            }
        );
        assert_eq!(warnings, ["unknown field settle.future"]);

        let partial = parse(format!("{header}\n{VIEW}\n[settle]\nframes = 0").as_bytes())
            .unwrap()
            .0;
        assert_eq!(
            partial.settle,
            Settle {
                frames: 0,
                ..Settle::default()
            }
        );
        for invalid in [
            "zone_row = 0",
            "zone_row = 65536",
            "date = 2026-01-15",
            "date = '2026-1-15'",
            "date = '2026-01-15-01'",
        ] {
            assert!(
                parse(format!("{header}\n{invalid}\n{VIEW}").as_bytes()).is_err(),
                "{invalid}"
            );
        }
        for invalid in [
            "lead = -1",
            "lead = inf",
            "frames = -1",
            "frames = 1000001",
            "step = 0",
            "step = nan",
            "time_scale = 0",
            "time_scale = inf",
        ] {
            assert!(
                parse(format!("{header}\n{VIEW}\n[settle]\n{invalid}").as_bytes()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn ref_014_parse_fixed_and_uneven_sequences_and_timing() {
        let fixed = format!(
            r#"
kind = "sequence"
{VIEW}
[sequence]
rate = 30
start = 0.25
count = 4
files = "rgb/frame-%02d.png"
"#
        );
        let seq = parse(fixed.as_bytes()).unwrap().0.sequence.unwrap();
        assert_eq!(seq.time(3), 0.35);
        assert_eq!((seq.step as f32).to_bits() + 1, (1.0_f32 / 30.0).to_bits());
        assert_eq!(
            FilePattern::parse(&seq.files).unwrap().file(3),
            "rgb/frame-03.png"
        );
        let uneven = format!(
            r#"
kind = "sequence"
{VIEW}
[[frames]]
file = "first.png"
t = 0.0
[[frames]]
file = "second.png"
t = 0.3333333333333333
future = 2
"#
        );
        let (uneven, warnings) = parse(uneven.as_bytes()).unwrap();
        let frames = uneven.frames.unwrap();
        assert_eq!(tick_at(frames[1].t.unwrap()).unwrap(), 10);
        assert_eq!(warnings, ["unknown field frames.1.future"]);

        let timing = parse(
            br#"
kind = "timing"
[timing]
start = "first update"
tolerance = 0.01
file = "events.csv"
columns = ["t", "event", "frame_before", "frame_after"]
"#,
        )
        .unwrap()
        .0
        .timing
        .unwrap();
        assert_eq!(timing.file, "events.csv");
        assert_eq!(timing.tolerance, 0.01);
    }

    /// REF-014 (Q-2063, Q-2069): a top-level `chase_stop = { target, distance }` parses beside `[sequence]` and beside
    /// a timed `[[frames]]` list; a missing or empty target and a distance that is not a finite number above 0 are
    /// refused, naming the key; so are `[sequence].chase_stop` (withdrawn) and a `chase_stop` on a capture of another kind.
    #[test]
    fn ref_014_chase_stop_parses_and_refuses_bad_entries() {
        let sequence = |stop: &str| {
            format!(
                "kind = 'sequence'\n{stop}\n{VIEW}\n[sequence]\nrate = 30\nstart = 0\ncount = 2\nfiles = 'f%d.png'\n"
            )
        };
        let frames = |stop: &str| {
            format!(
                "kind = 'sequence'\n{stop}\n{VIEW}\n[[frames]]\nfile = 'f0.png'\nt = 0.0\n\
                 [[frames]]\nfile = 'f1.png'\nt = 0.5\n"
            )
        };
        let prey = ChaseStop {
            target: "prey".into(),
            distance: 2.11,
        };
        for capture in [sequence, frames] {
            let (parsed, warnings) =
                parse(capture("chase_stop = { target = 'prey', distance = 2.11 }").as_bytes()).unwrap();
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(parsed.chase_stop.as_ref(), Some(&prey));
            assert_eq!(parse(capture("").as_bytes()).unwrap().0.chase_stop, None);
        }
        for (stop, error) in [
            ("{ target = 'prey', distance = 0 }", "chase_stop.distance"),
            ("{ target = 'prey', distance = -1.5 }", "chase_stop.distance"),
            ("{ target = 'prey', distance = nan }", "chase_stop.distance"),
            ("{ target = 'prey', distance = inf }", "chase_stop.distance"),
            ("{ target = ' ', distance = 2.0 }", "chase_stop.target"),
            ("{ distance = 2.0 }", "missing field `target`"),
            ("{ target = 'prey' }", "missing field `distance`"),
            (
                "{ target = 'prey', distance = 2.0, at = 1 }",
                "unknown field `at`",
            ),
        ] {
            for capture in [sequence, frames] {
                let refused = parse(capture(&format!("chase_stop = {stop}")).as_bytes()).unwrap_err();
                assert!(refused.contains(error), "{stop}: {refused}");
            }
        }
        let withdrawn = format!(
            "kind = 'sequence'\n{VIEW}\n[sequence]\nrate = 30\nstart = 0\ncount = 2\nfiles = 'f%d.png'\n\
             chase_stop = {{ target = 'prey', distance = 2.11 }}\n"
        );
        let refused = parse(withdrawn.as_bytes()).unwrap_err();
        assert!(refused.contains("sequence.chase_stop is withdrawn"), "{refused}");
        let screenshot =
            format!("kind = 'screenshot'\nchase_stop = {{ target = 'prey', distance = 2.11 }}\n{VIEW}\n");
        let refused = parse(screenshot.as_bytes()).unwrap_err();
        assert!(
            refused.contains("chase_stop belongs to a sequence capture"),
            "{refused}"
        );
    }

    #[test]
    fn ref_010_fixed_capture_frame_entries_and_ref_014_custom_step() {
        let header = format!("kind = 'sequence'\nomit = ['effect_particles']\n{VIEW}");
        let sequence =
            "\n[sequence]\nstep = 0.05\nrate = 30\nstart = 0\ncount = 3\nfiles = 'frame-%02d.png'\n";
        let frame = "[[frames]]\nfile = 'frame-02.png'\nmilestone = 'M6'\n";
        let (capture, warnings) = parse(format!("{header}{sequence}{frame}").as_bytes()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(capture.omit, [Omit::EffectParticles]);
        let seq = capture.sequence.unwrap();
        assert_eq!(seq.tick_at(seq.time(2)).unwrap(), 1);
        let frames = capture.frames.unwrap();
        assert_eq!(frames[0].file, "frame-02.png");
        assert_eq!(frames[0].t, None);
        assert_eq!(frames[0].milestone, Some(Milestone(6)));
        for invalid in [
            format!("{header}{sequence}{frame}t = 0.1"),
            format!("{header}{sequence}{frame}{frame}"),
            format!("{header}{sequence}{}", frame.replace("frame-02", "frame-03")),
            format!("{header}{}", sequence.replace("0.05", "0.0")),
            format!("{header}{frame}"),
        ] {
            assert!(parse(invalid.as_bytes()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn t_ref_01_image_tolerance_fields_default_independently() {
        let shot = format!("tolerance = {{ reason = 'fixture', within = 0.995 }}\n{VIEW}");
        let (capture, warnings) = parse(shot.as_bytes()).unwrap();
        assert!(warnings.is_empty());
        let tolerance = capture.tolerance.unwrap();
        assert_eq!(tolerance.channel, 8);
        assert_eq!(tolerance.mean, 2.0);
        assert_eq!(tolerance.within, 0.995);
    }

    /// Q-2035: `tolerance.regions` holds per-category overrides with their own reason; a field an override leaves out
    /// takes the capture's own tolerance, and a tolerance that only carries `regions` needs no reason of its own.
    #[test]
    fn ref_010_tolerance_regions_parse_and_resolve_per_category() {
        let shot = format!(
            "tolerance = {{ channel = 10, reason = 'fixture', regions = {{ object = {{ within = 0.968, reason = 'sway' }}, \
             sky = {{ channel = 12, mean = 3, reason = 'clouds' }} }} }}\n{VIEW}"
        );
        let (capture, _) = parse(shot.as_bytes()).unwrap();
        let tolerance = capture.tolerance.unwrap();
        assert_eq!(tolerance.regions.len(), 2);
        let object = tolerance.region("object").unwrap();
        assert_eq!((object.channel, object.within, object.mean), (10, 0.968, 2.0));
        assert_eq!(object.reason, "sway");
        let sky = tolerance.region("sky").unwrap();
        assert_eq!((sky.channel, sky.within, sky.mean), (12, 0.99, 3.0));
        assert!(tolerance.region("terrain").is_none());

        let only = format!(
            "tolerance = {{ regions = {{ object = {{ within = 0.975, reason = 'sway' }} }} }}\n{VIEW}"
        );
        let (capture, _) = parse(only.as_bytes()).unwrap();
        let tolerance = capture.tolerance.unwrap();
        assert_eq!(
            (tolerance.channel, tolerance.within, tolerance.mean),
            (8, 0.99, 2.0)
        );
        assert_eq!(tolerance.region("object").unwrap().within, 0.975);
    }

    /// Q-2035: a whole-frame comparison refuses `regions` rather than ignore them.
    #[test]
    fn ref_010_whole_frame_comparisons_refuse_tolerance_regions() {
        let plain: Tolerance = toml::from_str("within = 0.98\nreason = 'fixture'").unwrap();
        assert_eq!(plain.whole_frame().unwrap().within, 0.98);
        let regions: Tolerance =
            toml::from_str("regions = { effect = { within = 0.9, reason = 'fixture' } }").unwrap();
        let error = regions.whole_frame().unwrap_err();
        assert!(error.contains("tolerance.regions (effect)"), "{error}");
    }

    /// Q-2035: an override names a known category, gives a nonempty reason and sets thresholds in range.
    #[test]
    fn ref_010_tolerance_regions_refuse_unknown_categories_missing_reasons_and_bad_values() {
        let error = |fragment: &str| {
            parse(format!("{fragment}\n{VIEW}").as_bytes())
                .unwrap_err()
                .to_string()
        };
        // Q-2044: a key that is not a world category may be a window region's name, which the run checks against
        // its registry (and a whole-frame comparison refuses); a blank one is no window's and is refused here.
        let blank = error("tolerance = { regions = { ' ' = { within = 0.97, reason = 'sway' } } }");
        assert!(blank.contains("unknown category or window ` `"), "{blank}");
        let foliage: Tolerance =
            toml::from_str("regions = { foliage = { within = 0.97, reason = 'sway' } }").unwrap();
        let unknown = foliage.validate().unwrap_err();
        assert!(unknown.contains("unknown category `foliage`"), "{unknown}");
        let missing = error("tolerance = { regions = { object = { within = 0.97 } } }");
        assert!(missing.contains("reason"), "{missing}");
        let empty = error("tolerance = { regions = { object = { within = 0.97, reason = ' ' } } }");
        assert!(empty.contains("tolerance.regions.object.reason"), "{empty}");
        for (fragment, expected) in [
            (
                "{ within = 1.5, reason = 'x' }",
                "tolerance.regions.object.within",
            ),
            (
                "{ within = nan, reason = 'x' }",
                "tolerance.regions.object.within",
            ),
            ("{ mean = -1, reason = 'x' }", "tolerance.regions.object.mean"),
            ("{ channel = 256, reason = 'x' }", "channel"),
            ("{ reason = 'x' }", "must set channel, within or mean"),
            ("{ within = 0.97, reason = 'x', mask = true }", "mask"),
        ] {
            let message = error(&format!("tolerance = {{ regions = {{ object = {fragment} }} }}"));
            assert!(message.contains(expected), "{fragment}: {message}");
        }
        // The frame's own thresholds still need a reason when they are loosened beside `regions`.
        let frame =
            error("tolerance = { within = 0.98, regions = { object = { within = 0.97, reason = 'x' } } }");
        assert!(frame.contains("tolerance.reason"), "{frame}");
    }

    /// Q-2044: in a capture scored by window regions, `tolerance.regions` may also name a window region; a name that
    /// is neither a world category nor a known window is refused, each override still sets a field and gives a
    /// reason, and a whole-frame comparison still refuses `regions`.
    #[test]
    fn q2044_tolerance_regions_may_name_a_window_region() {
        let windows = |name: &str| name == "inventory";
        let tolerance: Tolerance =
            toml::from_str("regions = { inventory = { within = 0.984, reason = 'triage' }, object = { within = 0.97, reason = 'sway' } }")
                .unwrap();
        tolerance.validate_with_windows(windows).unwrap();
        let inventory = tolerance.region("inventory").unwrap();
        assert_eq!(
            (inventory.channel, inventory.within, inventory.mean),
            (8, 0.984, 2.0)
        );
        let error = tolerance.validate().unwrap_err();
        assert!(error.contains("unknown category `inventory`"), "{error}");
        let error = tolerance.whole_frame().unwrap_err();
        assert!(error.contains("tolerance.regions (inventory)"), "{error}");

        let refused = |fragment: &str| {
            toml::from_str::<Tolerance>(fragment)
                .map_err(|error| error.to_string())
                .and_then(|tolerance| tolerance.validate_with_windows(windows))
                .unwrap_err()
        };
        for (fragment, expected) in [
            (
                "regions = { bag = { within = 0.98, reason = 'x' } }",
                "unknown category or window `bag`",
            ),
            (
                "regions = { inventory = { reason = 'x' } }",
                "tolerance.regions.inventory must set channel, within or mean",
            ),
            (
                "regions = { inventory = { within = 0.98, reason = ' ' } }",
                "tolerance.regions.inventory.reason",
            ),
            ("regions = { inventory = { within = 0.98 } }", "reason"),
            (
                "regions = { inventory = { within = 1.2, reason = 'x' } }",
                "tolerance.regions.inventory.within",
            ),
        ] {
            let error = refused(fragment);
            assert!(error.contains(expected), "{fragment}: {error}");
        }
        // A blank name is no window's, whatever the capture's windows.
        let blank: Tolerance = toml::from_str("regions = { ' ' = { within = 0.98, reason = 'x' } }").unwrap();
        let error = blank.validate_with_windows(|_| true).unwrap_err();
        assert!(error.contains("unknown category or window"), "{error}");
    }

    /// Q-2044: a capture's own `capture.toml` may name a window region in `tolerance.regions` (a session or setup
    /// capture's, scored by window regions); the parse accepts any nonblank name, leaving an unknown window to the
    /// run's registry check, and a whole-frame comparison refuses the override rather than ignore it.
    #[test]
    fn q2044_capture_toml_tolerance_regions_may_name_a_window_region() {
        let shot = format!(
            "tolerance = {{ regions = {{ object = {{ within = 0.979, reason = 'sway, two recordings' }}, \
             inventory = {{ within = 0.973, reason = 'triage: preview flips' }} }} }}\n{VIEW}"
        );
        let (capture, warnings) = parse(shot.as_bytes()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let tolerance = capture.tolerance.unwrap();
        let inventory = tolerance.region("inventory").unwrap();
        assert_eq!(
            (inventory.channel, inventory.within, inventory.mean),
            (8, 0.973, 2.0)
        );
        assert_eq!(inventory.reason, "triage: preview flips");
        assert_eq!(tolerance.region("object").unwrap().within, 0.979);
        let error = tolerance.whole_frame().unwrap_err();
        assert!(error.contains("tolerance.regions (inventory)"), "{error}");
        // The run's registry check is the one that refuses a window it does not have.
        let error = tolerance.validate_with_windows(|name| name == "bag").unwrap_err();
        assert!(
            error.contains("unknown category or window `inventory`"),
            "{error}"
        );

        for (fragment, expected) in [
            (
                "regions = { '' = { within = 0.97, reason = 'x' } }",
                "unknown category or window ``",
            ),
            (
                "regions = { inventory = { reason = 'x' } }",
                "tolerance.regions.inventory must set channel, within or mean",
            ),
            (
                "regions = { inventory = { within = 0.97, reason = ' ' } }",
                "tolerance.regions.inventory.reason",
            ),
        ] {
            let error = parse(format!("tolerance = {{ {fragment} }}\n{VIEW}").as_bytes()).unwrap_err();
            assert!(error.contains(expected), "{fragment}: {error}");
        }
    }

    #[test]
    fn ref_010_013_014_malformed_captures_return_errors() {
        for fragment in [
            "kind = \"alien\"",
            "time_of_day = -2",
            "weather = { preset = 0, percent = 101 }",
            "tolerance = { within = nan, reason = 'test' }",
            "tolerance = { within = 1.01, reason = 'test' }",
            "tolerance = { channel = 256, reason = 'test' }",
            "tolerance = { mean = -1, reason = 'test' }",
            "tolerance = { channel = 5 }",
            "tolerance = { min_matching_percent = 99, reason = 'test' }",
            "tolerance = { max_channel_error = 8, reason = 'test' }",
            "tolerance = { max_mean_channel_error = 2, reason = 'test' }",
            "tolerance = { unknown = true, reason = 'test' }",
            "omit = ['terrain']",
            "[scene]\nclear_colour = '#23zz00'",
            "[scene]\nglobal_ambient = [0, 0, 2]",
            "[[scene.lights]]\ntype = 'point'\nrange = 0",
            "[[scene.objects]]\nasset = 'mesh'\npose = 'bind'\nframe = 1",
            "[[scene.objects]]\nasset = 'mesh'\nplay = 'sometimes'",
            "[[scene.objects]]\nasset = 'mesh'\nscale = [1, 0, 1]",
            "[[scene.objects]]\nasset = 'mesh'\nframe = nan",
            "[[scene.objects]]\nasset = 'mesh'\ntrigger = -1",
            "[[scene.objects]]\nasset = 'mesh'\nequipment = [{ slot = 1, item = -1 }]",
        ] {
            let input = if fragment.starts_with('[') {
                format!("{VIEW}\n{fragment}")
            } else {
                format!("{fragment}\n{VIEW}")
            };
            assert!(parse(input.as_bytes()).is_err(), "{fragment}");
        }
        for fragment in [
            "[sequence]\nrate = 0\nstart = 0\ncount = 2\nfiles = 'frame-%d.png'",
            "[sequence]\nrate = 30\nstart = 0\ncount = 2\nfiles = 'frame-%s.png'",
            "[sequence]\nrate = 30\nstart = 0\ncount = 2\nfiles = 'frame-%0999999d.png'",
            "[[frames]]\nfile = '../out.png'\nt = 0",
            "[[frames]]\nfile = 'out.png'\nt = inf",
            "[[frames]]\nfile = 'out.png'\nt = 4\n[[frames]]\nfile = 'next.png'\nt = 3",
        ] {
            let input = format!("kind = 'sequence'\n{VIEW}\n{fragment}");
            assert!(parse(input.as_bytes()).is_err(), "{fragment}");
        }
        assert!(parse(&[0xff]).is_err());
        assert!(parse(&vec![b' '; MAX_CAPTURE_BYTES + 1]).is_err());
    }

    /// Q-2037 (REF-033): `[[cloud_phase]]` entries sit at the top level of capture.toml, each with a `checkpoint` and a
    /// finite, nonnegative `seconds` (and optional `notes`); an entry with an unknown key, a missing or empty
    /// checkpoint, a negative or non-finite `seconds`, or a second entry for a checkpoint is refused, naming it.
    #[test]
    fn q2037_cloud_phase_entries_parse_and_refuse_bad_seconds_and_repeats() {
        let manifest = |entries: &str| {
            format!("kind = 'sequence'\n{VIEW}\n[[frames]]\nfile = 'a.png'\nt = 0\n{entries}")
        };
        let (capture, warnings) = parse(manifest("").as_bytes()).unwrap();
        assert!(capture.cloud_phase.is_empty());
        assert!(warnings.is_empty(), "{warnings:?}");
        let (capture, warnings) = parse(
            manifest(
                "[[cloud_phase]]\ncheckpoint = 'a'\nseconds = 12.35\nnotes = 'fitted'\n\
                 [[cloud_phase]]\ncheckpoint = 'b'\nseconds = 0\n",
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            capture.cloud_phase,
            [
                CloudPhase {
                    checkpoint: "a".into(),
                    seconds: 12.35,
                    notes: Some("fitted".into()),
                },
                CloudPhase {
                    checkpoint: "b".into(),
                    seconds: 0.0,
                    notes: None,
                },
            ]
        );
        for (entries, expected) in [
            (
                "[[cloud_phase]]\ncheckpoint = 'a'\nseconds = -0.05\n",
                "cloud_phase entry 1 (checkpoint \"a\") needs a finite, nonnegative `seconds`, not -0.05 (Q-2037)",
            ),
            (
                "[[cloud_phase]]\ncheckpoint = 'a'\nseconds = 1\n[[cloud_phase]]\ncheckpoint = 'b'\nseconds = inf\n",
                "cloud_phase entry 2 (checkpoint \"b\") needs a finite, nonnegative `seconds`, not inf (Q-2037)",
            ),
            (
                "[[cloud_phase]]\ncheckpoint = 'a'\nseconds = nan\n",
                "cloud_phase entry 1 (checkpoint \"a\") needs a finite, nonnegative `seconds`, not NaN (Q-2037)",
            ),
            (
                "[[cloud_phase]]\ncheckpoint = 'a'\nseconds = 1\n[[cloud_phase]]\ncheckpoint = 'a'\nseconds = 2\n",
                "duplicate cloud_phase entry for checkpoint \"a\" (Q-2037)",
            ),
            (
                "[[cloud_phase]]\ncheckpoint = ' '\nseconds = 1\n",
                "cloud_phase entry 1 needs a checkpoint name (Q-2037)",
            ),
            (
                "[[cloud_phase]]\ncheckpoint = 'a'\nseconds = 1\nphase = 2\n",
                "unknown field `phase`",
            ),
            ("[[cloud_phase]]\ncheckpoint = 'a'\n", "missing field `seconds`"),
            ("[[cloud_phase]]\nseconds = 1\n", "missing field `checkpoint`"),
        ] {
            let error = parse(manifest(entries).as_bytes())
                .err()
                .unwrap_or_else(|| panic!("{entries:?} loaded"));
            assert!(error.contains(expected), "{entries:?}: {error}");
        }
        let entries = |names: &[&str]| {
            names
                .iter()
                .map(|name| CloudPhase {
                    checkpoint: (*name).into(),
                    seconds: 1.0,
                    notes: None,
                })
                .collect::<Vec<_>>()
        };
        let known = |name: &str| ["a", "b"].contains(&name);
        assert_eq!(unknown_cloud_phase(&entries(&["a", "b"]), known), Ok(()));
        assert_eq!(
            unknown_cloud_phase(&entries(&["a", "c"]), known),
            Err("cloud_phase names unknown checkpoint \"c\" (Q-2037)".into())
        );
    }

    /// Q-2040 (REF-033): `[[preview_phase]]` entries sit at the top level of capture.toml beside `[[cloud_phase]]`,
    /// each with a `checkpoint` and a finite, nonnegative `seconds` (and optional `notes`); an entry with an unknown
    /// key, a missing or empty checkpoint, a negative or non-finite `seconds`, or a second entry for a checkpoint is
    /// refused, naming it. A cloud phase and a preview phase may pin the same checkpoint.
    #[test]
    fn q2040_preview_phase_entries_parse_and_refuse_bad_seconds_and_repeats() {
        let manifest = |entries: &str| {
            format!("kind = 'sequence'\n{VIEW}\n[[frames]]\nfile = 'a.png'\nt = 0\n{entries}")
        };
        let (capture, warnings) = parse(manifest("").as_bytes()).unwrap();
        assert!(capture.preview_phase.is_empty());
        assert!(warnings.is_empty(), "{warnings:?}");
        let (capture, warnings) = parse(
            manifest(
                "[[preview_phase]]\ncheckpoint = 'a'\nseconds = 1.25\nnotes = 'fitted'\n\
                 [[preview_phase]]\ncheckpoint = 'b'\nseconds = 0\n\
                 [[cloud_phase]]\ncheckpoint = 'a'\nseconds = 3\n",
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            capture.preview_phase,
            [
                PreviewPhase {
                    checkpoint: "a".into(),
                    seconds: 1.25,
                    notes: Some("fitted".into()),
                },
                PreviewPhase {
                    checkpoint: "b".into(),
                    seconds: 0.0,
                    notes: None,
                },
            ]
        );
        assert_eq!(capture.cloud_phase.len(), 1);
        for (entries, expected) in [
            (
                "[[preview_phase]]\ncheckpoint = 'a'\nseconds = -0.05\n",
                "preview_phase entry 1 (checkpoint \"a\") needs a finite, nonnegative `seconds`, not -0.05 (Q-2040)",
            ),
            (
                "[[preview_phase]]\ncheckpoint = 'a'\nseconds = 1\n[[preview_phase]]\ncheckpoint = 'b'\nseconds = inf\n",
                "preview_phase entry 2 (checkpoint \"b\") needs a finite, nonnegative `seconds`, not inf (Q-2040)",
            ),
            (
                "[[preview_phase]]\ncheckpoint = 'a'\nseconds = nan\n",
                "preview_phase entry 1 (checkpoint \"a\") needs a finite, nonnegative `seconds`, not NaN (Q-2040)",
            ),
            (
                "[[preview_phase]]\ncheckpoint = 'a'\nseconds = 1\n[[preview_phase]]\ncheckpoint = 'a'\nseconds = 2\n",
                "duplicate preview_phase entry for checkpoint \"a\" (Q-2040)",
            ),
            (
                "[[preview_phase]]\ncheckpoint = ''\nseconds = 1\n",
                "preview_phase entry 1 needs a checkpoint name (Q-2040)",
            ),
            (
                "[[preview_phase]]\ncheckpoint = 'a'\nseconds = 1\nclip = 'idle'\n",
                "unknown field `clip`",
            ),
            ("[[preview_phase]]\ncheckpoint = 'a'\n", "missing field `seconds`"),
            ("[[preview_phase]]\nseconds = 1\n", "missing field `checkpoint`"),
        ] {
            let error = parse(manifest(entries).as_bytes())
                .err()
                .unwrap_or_else(|| panic!("{entries:?} loaded"));
            assert!(error.contains(expected), "{entries:?}: {error}");
        }
        let entries = |names: &[&str]| {
            names
                .iter()
                .map(|name| PreviewPhase {
                    checkpoint: (*name).into(),
                    seconds: 1.0,
                    notes: None,
                })
                .collect::<Vec<_>>()
        };
        let known = |name: &str| ["a", "b"].contains(&name);
        assert_eq!(unknown_preview_phase(&entries(&["a", "b"]), known), Ok(()));
        assert_eq!(
            unknown_preview_phase(&entries(&["a", "c"]), known),
            Err("preview_phase names unknown checkpoint \"c\" (Q-2040)".into())
        );
    }
}
