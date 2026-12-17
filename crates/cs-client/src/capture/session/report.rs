//! Score live frames using REF-010 tolerances and REF-014 alignment.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    ops::RangeInclusive,
    path::{Path, PathBuf},
};

use cs_engine::{
    assets::Result,
    capture::{
        front::{At, Event, Loading, State},
        images,
        model::{LogText, MAX_CAPTURE_BYTES, MAX_TICKS, Rect, Tolerance},
    },
};
use cs_render::{
    RgbaImage,
    passes::categories::{CategoryImage, WorldCategory},
    ui::UiCoverageImage,
};
use serde::{Deserialize, Serialize};

use super::{
    model::{self, Checkpoint, Frame, Kind, Recording},
    start::Compare,
};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Window {
    pub name: String,
    pub rect: [i32; 4],
}

/// REF-032 (Q-1884): a log window the run shows (the chat and information box logs), from its live UI tree, in screen
/// pixels (left, top, right, bottom): its lines (the output control) and its scroll bar's track, from below the up
/// button to above the down button, across the bar.
#[derive(Clone, Debug)]
pub(super) struct LogWindow {
    pub name: String,
    pub lines: [i32; 4],
    pub track: [i32; 4],
}

#[derive(Clone, Serialize)]
struct Score {
    pixels: u64,
    within: f64,
    mean: [f64; 4],
    score: f64,
    passed: bool,
    /// Q-1767, Q-1769: a `compare = "ui"` window region's share of scored UI pixels in the run (UI alpha at least
    /// 0.9), over its rectangles.
    #[serde(skip_serializing_if = "Option::is_none")]
    opaque: Option<f64>,
    /// Q-1769: a `compare = "ui"` window region's share of pixels with any UI coverage in the run (alpha above 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    covered: Option<f64>,
    /// Q-1769: whether the run has the region's windows open; `false` for a window the recorded frame shows and
    /// the run does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    open: Option<bool>,
    /// Q-1767: why the region fails whatever its pixels score (`UI_MISSING`).
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<&'static str>,
}

#[derive(Clone, Default)]
struct Differences {
    pixels: u64,
    within: u64,
    sums: [u64; 4],
}

impl Differences {
    fn add_pixel(&mut self, a: [u8; 4], b: [u8; 4], channel: u8) {
        let [ar, ag, ab, aa] = a;
        let [br, bg, bb, ba] = b;
        let difference = [ar.abs_diff(br), ag.abs_diff(bg), ab.abs_diff(bb), aa.abs_diff(ba)];
        self.pixels += 1;
        self.within += u64::from(difference.iter().all(|&d| d <= channel));
        for (sum, delta) in self.sums.iter_mut().zip(difference) {
            *sum += u64::from(delta);
        }
    }

    fn score(&self, tolerance: &Tolerance) -> Score {
        let pixels = self.pixels.max(1) as f64;
        let within = if self.pixels == 0 {
            1.0
        } else {
            self.within as f64 / pixels
        };
        let mean = self.sums.map(|sum| sum as f64 / pixels);
        let max_mean = mean.into_iter().fold(0.0, f64::max);
        Score {
            pixels: self.pixels,
            within,
            mean,
            score: (1.0 - within).max(max_mean / 255.0),
            passed: within >= tolerance.within && max_mean <= tolerance.mean,
            opaque: None,
            covered: None,
            open: None,
            failure: None,
        }
    }
}

/// Q-1767, Q-1769 (REF-034): the mask reason of a `compare = "ui"` window's pixels whose run UI alpha is below 0.9.
pub(super) const UI_SEE_THROUGH: &str = "UI_SEE_THROUGH";
/// Q-1769 (REF-034): a window the recorded frame shows that the run does not have open, or that has UI coverage on
/// under 5% of its rectangle in the run.
pub(super) const UI_MISSING: &str = "UI_MISSING";
/// REF-032 (Q-1884): the mask reason of a log window's scroll track when the checkpoint's masks cover any of its
/// lines, as the thumb follows the line count the masked lines hide.
pub(super) const LOG_SCROLL: &str = "LOG_SCROLL";
/// REF-032 (Q-1965): the mask reason of a log window's line area, which holds history the capture did not record (the
/// start log), unless the capture sets `log_text = "scored"`.
pub(super) const LOG_TEXT: &str = "LOG_TEXT";
/// Q-1769: the least coverage byte of a scored UI pixel, UI alpha at least 0.9: `a / 255 >= 0.9` holds from
/// `a = ceil(229.5) = 230` (229 / 255 is about 0.898, 230 / 255 about 0.902).
const SCORED: u8 = 230;
/// Q-1769: a window with UI coverage (alpha above 0) on fewer than 1 in `COVERED_PARTS` of its pixels (5%) is missing.
const COVERED_PARTS: u64 = 20;

/// Q-1767, Q-1769 (REF-034): one window's UI coverage in the run, over its rectangle clipped to the frame.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowCoverage {
    rect: [u32; 4],
    pixels: u64,
    /// Pixels with UI alpha at least 0.9, the ones scored.
    scored: u64,
    /// Pixels with any UI coverage (alpha above 0).
    covered: u64,
}

impl WindowCoverage {
    fn see_through(&self) -> u64 {
        self.pixels - self.scored
    }

    /// Under 5% of the rectangle has any UI coverage (Q-1769).
    fn missing(&self) -> bool {
        self.covered * COVERED_PARTS < self.pixels
    }
}

/// The run's UI coverage for a `compare = "ui"` frame and each window's share of it.
struct UiLayer<'a> {
    coverage: &'a UiCoverageImage,
    windows: Vec<WindowCoverage>,
    /// Q-1769: per run window, whether the recorded frame shows it (always, when the recording lists no windows).
    shown: Vec<bool>,
    /// Q-1769: the windows the recorded frame shows that the run does not have open.
    closed: Vec<Window>,
}

impl<'a> UiLayer<'a> {
    /// `windows` are the run's open windows at the frame; `recorded`, the windows the recorded frame shows, when
    /// the recording lists them (Q-1769). Windows are matched by name.
    fn new(
        coverage: &'a UiCoverageImage,
        [width, height]: [u32; 2],
        windows: &[Window],
        recorded: Option<&[Window]>,
    ) -> Result<Self> {
        if (coverage.size.width, coverage.size.height) != (width, height)
            || Some(coverage.alpha.len()) != (width as usize).checked_mul(height as usize)
        {
            return Err(
                "the UI coverage pass has a different size from the comparison images (Q-1767)".into(),
            );
        }
        let layers = windows
            .iter()
            .map(|window| {
                let [left, top, right, bottom] = window.rect;
                let clip = |coordinate: i32, limit: u32| (coordinate.max(0) as u32).min(limit);
                let (left, top) = (clip(left, width), clip(top, height));
                let (right, bottom) = (clip(right, width).max(left), clip(bottom, height).max(top));
                let (mut scored, mut covered) = (0, 0);
                for &alpha in (top..bottom)
                    .filter_map(|y| {
                        let row = y as usize * width as usize;
                        coverage.alpha.get(row + left as usize..row + right as usize)
                    })
                    .flatten()
                {
                    scored += u64::from(alpha >= SCORED);
                    covered += u64::from(alpha > 0);
                }
                WindowCoverage {
                    rect: [left, top, right - left, bottom - top],
                    pixels: u64::from(right - left) * u64::from(bottom - top),
                    scored,
                    covered,
                }
            })
            .collect();
        let shown = windows
            .iter()
            .map(|window| {
                recorded.is_none_or(|recorded| recorded.iter().any(|shown| shown.name == window.name))
            })
            .collect();
        let closed = recorded
            .unwrap_or_default()
            .iter()
            .filter(|shown| !windows.iter().any(|window| window.name == shown.name))
            .cloned()
            .collect();
        Ok(Self {
            coverage,
            windows: layers,
            shown,
            closed,
        })
    }

    fn row(&self, y: usize) -> Option<&[u8]> {
        let width = self.coverage.size.width as usize;
        self.coverage.alpha.get(y * width..(y + 1) * width)
    }
}

const WORLD_REGIONS: usize = WorldCategory::ALL.len();
const MASKED: usize = usize::MAX;

fn region_labels(
    y: usize,
    labels: &mut [usize],
    categories: Option<&[WorldCategory]>,
    windows: &[Window],
    masks: &[Rect],
    coverage: Option<&[u8]>,
) {
    labels.fill(WorldCategory::Unclassified as usize);
    if let Some(categories) = categories {
        for (label, &category) in labels.iter_mut().zip(categories) {
            *label = category as usize;
        }
    }

    let width = labels.len();
    // The window stack is front to back. Paint the back windows first.
    for (index, window) in windows.iter().enumerate().rev() {
        let [left, top, right, bottom] = window.rect;
        if (top..bottom).contains(&(y as i32)) {
            let clip = |x: i32| (x.max(0) as usize).min(width);
            if let Some(span) = labels.get_mut(clip(left)..clip(right)) {
                span.fill(WORLD_REGIONS + index);
            }
        }
    }
    // Q-1767, Q-1769: inside the windows, the world seen through the run's UI (alpha below 0.9) is not the UI's own
    // pixels.
    if let Some(coverage) = coverage {
        for (label, &alpha) in labels.iter_mut().zip(coverage) {
            if *label >= WORLD_REGIONS && alpha < SCORED {
                *label = MASKED;
            }
        }
    }
    for &Rect([x, top, w, h]) in masks {
        if (top..top.saturating_add(h)).contains(&(y as u32))
            && let Some(span) = labels.get_mut(x as usize..x.saturating_add(w) as usize)
        {
            span.fill(MASKED);
        }
    }
}

fn category_row(categories: Option<&CategoryImage>, width: usize, y: usize) -> Option<&[WorldCategory]> {
    categories?.pixels.get(y * width..(y + 1) * width)
}

fn window_region(window: &Window) -> String {
    if WorldCategory::ALL
        .iter()
        .any(|category| category.name() == window.name)
    {
        format!("ui/{}", window.name)
    } else {
        window.name.clone()
    }
}

/// Scores the pixels outside `masks`, per world category and window. With `ui` (a `compare = "ui"` frame), the
/// window pixels whose run UI alpha is below 0.9 are masked too, and a window the recorded frame shows fails its
/// region with [`UI_MISSING`] when the run does not have it open or covers under 5% of it (Q-1767, Q-1769).
fn score(
    reference: &RgbaImage,
    actual: &RgbaImage,
    categories: Option<&CategoryImage>,
    masks: &[Rect],
    windows: &[Window],
    ui: Option<&UiLayer<'_>>,
    tolerance: &Tolerance,
) -> Result<(Score, BTreeMap<String, Score>)> {
    let (width, height) = (reference.width as usize, reference.height as usize);
    if width == 0
        || (actual.width, actual.height) != (reference.width, reference.height)
        || Some(reference.rgba.len()) != width.checked_mul(height).and_then(|pixels| pixels.checked_mul(4))
        || actual.rgba.len() != reference.rgba.len()
    {
        return Err("session comparison images have different sizes".into());
    }
    if categories.is_some_and(|categories| {
        (categories.size.width, categories.size.height) != (reference.width, reference.height)
            || categories.pixels.len() != reference.rgba.len() / 4
    }) {
        return Err("session category image has a different size from the comparison images".into());
    }
    if ui.is_some_and(|ui| {
        (ui.coverage.size.width, ui.coverage.size.height) != (reference.width, reference.height)
            || ui.windows.len() != windows.len()
    }) {
        return Err("the UI coverage pass does not match the comparison images or windows (Q-1767)".into());
    }
    let mut areas = vec![Differences::default(); WORLD_REGIONS + windows.len()];
    let mut total = Differences::default();
    let mut labels = vec![0; width];
    for (y, (reference, actual)) in reference
        .rgba
        .chunks_exact(width * 4)
        .zip(actual.rgba.chunks_exact(width * 4))
        .enumerate()
    {
        region_labels(
            y,
            &mut labels,
            category_row(categories, width, y),
            windows,
            masks,
            ui.and_then(|ui| ui.row(y)),
        );
        for ((&a, &b), &region) in reference
            .as_chunks::<4>()
            .0
            .iter()
            .zip(actual.as_chunks::<4>().0)
            .zip(&labels)
        {
            if let Some(area) = areas.get_mut(region) {
                area.add_pixel(a, b, tolerance.channel);
                total.add_pixel(a, b, tolerance.channel);
            }
        }
    }
    let mut regions = BTreeMap::<String, Differences>::new();
    for (name, area) in WorldCategory::ALL
        .map(|category| category.name().to_owned())
        .into_iter()
        .chain(windows.iter().map(window_region))
        .zip(areas)
    {
        if area.pixels == 0 {
            continue;
        }
        let region = regions.entry(name).or_default();
        region.pixels += area.pixels;
        region.within += area.within;
        for (sum, delta) in region.sums.iter_mut().zip(area.sums) {
            *sum += delta;
        }
    }
    // Q-1767, Q-1769: each window region's scored and covered shares, and UI_MISSING when the recorded frame shows
    // one of its windows and the run does not have it open or covers under 5% of it. A missing window keeps its
    // region even with every pixel masked, so it cannot pass unseen.
    let mut coverage = BTreeMap::<String, RegionCoverage>::new();
    if let Some(ui) = ui {
        for ((window, layer), &shown) in windows.iter().zip(&ui.windows).zip(&ui.shown) {
            let missing = shown && layer.missing();
            let entry = coverage.entry(window_region(window)).or_default();
            entry.pixels += layer.pixels;
            entry.scored += layer.scored;
            entry.covered += layer.covered;
            entry.missing |= missing;
            if missing {
                regions.entry(window_region(window)).or_default();
            }
        }
        for window in &ui.closed {
            let entry = coverage.entry(window_region(window)).or_default();
            entry.closed = true;
            entry.missing = true;
            regions.entry(window_region(window)).or_default();
        }
    }
    let share = |part: u64, pixels: u64| {
        if pixels == 0 {
            1.0
        } else {
            part as f64 / pixels as f64
        }
    };
    Ok((
        total.score(tolerance),
        regions
            .into_iter()
            .map(|(name, diff)| {
                let mut score = diff.score(tolerance);
                if let Some(region) = coverage.get(&name) {
                    score.open = Some(!region.closed);
                    if !region.closed {
                        score.opaque = Some(share(region.scored, region.pixels));
                        score.covered = Some(share(region.covered, region.pixels));
                    }
                    if region.missing {
                        score.failure = Some(UI_MISSING);
                        score.passed = false;
                        score.score = 1.0;
                    }
                }
                (name, score)
            })
            .collect(),
    ))
}

/// Q-1769: a `compare = "ui"` window region's coverage in the run, over its windows.
#[derive(Default)]
struct RegionCoverage {
    pixels: u64,
    scored: u64,
    covered: u64,
    /// A window of the region the recorded frame shows is not open in the run.
    closed: bool,
    missing: bool,
}

fn write_categories(
    out: &Path,
    image: &RgbaImage,
    categories: Option<&CategoryImage>,
    masks: &[Rect],
    windows: &[Window],
    coverage: Option<&UiCoverageImage>,
) -> Result<()> {
    let width = image.width as usize;
    let palette = WorldCategory::ALL.map(WorldCategory::colour);
    let mut rgba = Vec::with_capacity(image.rgba.len());
    let mut labels = vec![0; width];
    for y in 0..image.height as usize {
        let coverage = coverage.and_then(|coverage| coverage.alpha.get(y * width..(y + 1) * width));
        region_labels(
            y,
            &mut labels,
            category_row(categories, width, y),
            windows,
            masks,
            coverage,
        );
        for &label in &labels {
            rgba.extend_from_slice(
                &palette
                    .get(label)
                    .copied()
                    .unwrap_or(WorldCategory::Unclassified.colour()),
            );
        }
    }
    images::write_png(
        &out.join("categories.png"),
        &RgbaImage {
            width: image.width,
            height: image.height,
            rgba,
        },
    )
}

/// Q-1767: the run's UI coverage as a grey image, white where opaque, for the checkpoint's artifacts.
fn write_ui_coverage(out: &Path, coverage: &UiCoverageImage) -> Result<()> {
    images::write_png(
        &out.join("ui_coverage.png"),
        &RgbaImage {
            width: coverage.size.width,
            height: coverage.size.height,
            rgba: coverage
                .alpha
                .iter()
                .flat_map(|&alpha| [alpha, alpha, alpha, u8::MAX])
                .collect(),
        },
    )
}

/// REF-032 (Q-1965): the [`LOG_TEXT`] masks of a frame: the line area of each log window, clipped to the frame, with
/// the window's name. The frame, tabs, buttons and the rest of each window stay scored.
fn log_text_masks([width, height]: [u32; 2], logs: &[LogWindow]) -> Vec<(Rect, &str)> {
    logs.iter()
        .filter_map(|log| {
            let [left, top, right, bottom] = log.lines;
            let clip = |coordinate: i32, limit: u32| (coordinate.max(0) as u32).min(limit);
            let (left, top) = (clip(left, width), clip(top, height));
            let (right, bottom) = (clip(right, width), clip(bottom, height));
            (left < right && top < bottom)
                .then(|| (Rect([left, top, right - left, bottom - top]), log.name.as_str()))
        })
        .collect()
}

/// REF-032 (Q-1884): the [`LOG_SCROLL`] masks of a frame: the scroll track of each log window whose lines any of the
/// checkpoint's `masks` overlaps, clipped to the frame, with the window's name. A window whose lines no mask touches
/// keeps its track scored, and the buttons and the rest of every window stay scored.
fn log_scroll_masks<'a>(
    [width, height]: [u32; 2],
    masks: &[Rect],
    logs: &'a [LogWindow],
) -> Vec<(Rect, &'a str)> {
    let overlaps = |&Rect([x, y, w, h]): &Rect, [left, top, right, bottom]: [i32; 4]| {
        let (x, y) = (i64::from(x), i64::from(y));
        x < i64::from(right)
            && x + i64::from(w) > i64::from(left)
            && y < i64::from(bottom)
            && y + i64::from(h) > i64::from(top)
    };
    logs.iter()
        .filter(|log| masks.iter().any(|mask| overlaps(mask, log.lines)))
        .filter_map(|log| {
            let [left, top, right, bottom] = log.track;
            let clip = |coordinate: i32, limit: u32| (coordinate.max(0) as u32).min(limit);
            let (left, top) = (clip(left, width), clip(top, height));
            let (right, bottom) = (clip(right, width), clip(bottom, height));
            (left < right && top < bottom)
                .then(|| (Rect([left, top, right - left, bottom - top]), log.name.as_str()))
        })
        .collect()
}

fn world_masks([width, height]: [u32; 2], windows: &[Window]) -> Vec<Rect> {
    let windows: Vec<_> = windows
        .iter()
        .filter_map(|window| {
            let [left, top, right, bottom] = window.rect;
            let clip = |coordinate: i32, limit| (coordinate.max(0) as u32).min(limit);
            let (left, top, right, bottom) = (
                clip(left, width),
                clip(top, height),
                clip(right, width),
                clip(bottom, height),
            );
            (left < right && top < bottom).then_some([left, top, right, bottom])
        })
        .collect();
    let mut edges: Vec<_> = windows
        .iter()
        .flat_map(|&[_, top, _, bottom]| [top, bottom])
        .collect();
    edges.extend([0, height]);
    edges.sort_unstable();
    edges.dedup();
    let mut masks = Vec::new();
    for &[top, bottom] in edges.array_windows() {
        let mut spans: Vec<_> = windows
            .iter()
            .filter_map(|&[left, y, right, end]| (y <= top && bottom <= end).then_some((left, right)))
            .collect();
        spans.sort_unstable();
        let mut x = 0;
        for (left, right) in spans.into_iter().chain([(width, width)]) {
            if left > x {
                masks.push(Rect([x, top, left - x, bottom - top]));
            }
            x = x.max(right);
        }
    }
    masks
}

#[derive(Serialize)]
struct Compared {
    file: String,
    stock_time: f64,
    run_time: f64,
    windows: Vec<Window>,
    masks: Vec<[u32; 4]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mask_reasons: Vec<MaskReason>,
    artifacts: String,
    total: Score,
    regions: BTreeMap<String, Score>,
}

/// Q-1002 (REF-034): without start `stats`, the HP and MP numbers and fills are `vary`.
pub(super) const VITALS_VARY: &str = "HP and MP numbers and fills: the start state has no stats (Q-1002)";

#[derive(Serialize)]
struct MaskReason {
    rect: [u32; 4],
    reason: String,
    /// Q-1767: for `UI_SEE_THROUGH`, the window and how many pixels of its rectangle (`rect`) are masked; for
    /// `LOG_SCROLL` (Q-1884), the log window whose scroll track `rect` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pixels: Option<u64>,
}

/// The run's frame at a tick and what the replay drew beside it.
#[derive(Clone, Copy)]
pub(super) struct Run<'a> {
    pub image: &'a RgbaImage,
    pub categories: Option<&'a CategoryImage>,
    /// Q-1767: the UI coverage pass, present for a `compare = "ui"` frame ([`Report::wants_ui_coverage`]).
    pub ui_coverage: Option<&'a UiCoverageImage>,
    pub windows: &'a [Window],
    /// REF-032 (Q-1884): the log windows the run shows, for [`LOG_SCROLL`].
    pub logs: &'a [LogWindow],
    pub vary: &'a [Rect],
}

struct Candidate {
    compared: Compared,
    image: RgbaImage,
    categories: Option<CategoryImage>,
    ui_coverage: Option<UiCoverageImage>,
}

impl Candidate {
    fn rank(&self) -> (usize, f64) {
        let c = &self.compared;
        let failed = c.regions.values().filter(|score| !score.passed).count() + usize::from(!c.total.passed);
        (failed, c.total.score)
    }
}

struct Sample<'a> {
    checkpoint: usize,
    frame: &'a Frame,
    align: Option<&'a At>,
    range: Option<RangeInclusive<u64>>,
    masks: Vec<(Rect, Option<&'a str>)>,
    reference: Option<(RgbaImage, bool)>,
    best: Option<Candidate>,
    /// REF-033 (Q-1746): the `arrive` step whose run arrival this frame's time counts from.
    anchor: Option<usize>,
    /// REF-034 (Q-1746): the `arrive` step a motion frame before it waits for; it is compared with the run's last
    /// frame before its own arrival.
    waiting: Option<usize>,
}

/// The run's last frame while it waits for an arrival a motion checkpoint spans (Q-1746).
struct Held {
    tick: u64,
    image: RgbaImage,
    categories: Option<CategoryImage>,
    ui_coverage: Option<UiCoverageImage>,
    windows: Vec<Window>,
    logs: Vec<LogWindow>,
    vary: Vec<Rect>,
}

/// REF-034 (Q-1746): the recorded frames of a motion checkpoint that show the wait for an arrival.
#[derive(Serialize)]
struct Waiting {
    recorded_from: f64,
    recorded_to: f64,
    run_time: f64,
    note: String,
}

#[derive(Clone, Serialize)]
struct Step<'a> {
    index: usize,
    t: f64,
    #[serde(flatten)]
    action: &'a model::Action,
}

#[derive(Serialize)]
struct CheckpointReport<'a> {
    name: &'a str,
    kind: &'static str,
    draw_rate: f64,
    step: Option<Step<'a>>,
    frames: Vec<Compared>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    skipped_frames: BTreeMap<String, String>,
    status: &'static str,
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<Waiting>,
    /// REF-014 (Q-1920): the loading state the checkpoint's frame is compared held at.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "model::serialize_state"
    )]
    state: Option<State>,
}

#[derive(Serialize)]
struct Ranked<'a> {
    checkpoint: &'a str,
    region: String,
    frame: String,
    step: Option<Step<'a>>,
    #[serde(flatten)]
    score: Score,
}

fn rank(entries: &mut [Ranked<'_>]) {
    entries.sort_by(|a, b| {
        b.score
            .score
            .total_cmp(&a.score.score)
            .then_with(|| a.checkpoint.cmp(b.checkpoint))
            .then_with(|| a.region.cmp(&b.region))
    });
}

pub(super) struct Report<'a> {
    recording: &'a Recording,
    out: PathBuf,
    rate: f64,
    tolerance: Tolerance,
    samples: Vec<Sample<'a>>,
    pending: BTreeSet<usize>,
    due: BTreeMap<u64, Vec<usize>>,
    active: BTreeSet<usize>,
    motion: Vec<(RangeInclusive<u64>, &'a str)>,
    checkpoints: Vec<CheckpointReport<'a>>,
    steps: BTreeMap<usize, u64>,
    events: BTreeMap<Event, u64>,
    /// The `arrive` steps (REF-030), and the run's arrival tick for each reached.
    arrives: Vec<usize>,
    arrivals: BTreeMap<usize, u64>,
    /// The `arrive` steps motion checkpoints span, with each checkpoint.
    spans: BTreeSet<(usize, usize)>,
    held: Option<Held>,
    /// Q-1769: the windows each recorded frame shows, by frame file, when the recording lists them.
    recorded_windows: Option<BTreeMap<String, Vec<Window>>>,
    /// Q-1771: the windows every frame shows, from `capture.toml`'s `windows`, for frames `recording.json` does not
    /// list. The list names windows only, so each rectangle is empty; a listed window the run does not have open
    /// fails on its name alone, as a closed `recording.json` window does.
    capture_windows: Option<Vec<Window>>,
}

/// The per-frame window list a recording made by `--record` keeps beside its frames.
const RECORDED_WINDOWS: &str = "recording.json";

/// Q-1769 (REF-034): the windows each frame of a recording shows, from its [`RECORDED_WINDOWS`] file, or `None` for
/// a recording without one.
fn recorded_windows(folder: &Path) -> Result<Option<BTreeMap<String, Vec<Window>>>> {
    #[derive(Deserialize)]
    struct Listed {
        windows: BTreeMap<String, Vec<Window>>,
    }
    let path = folder.join(RECORDED_WINDOWS);
    if !path.is_file() {
        return Ok(None);
    }
    let limit = 64 * MAX_CAPTURE_BYTES;
    let mut bytes = Vec::new();
    File::open(&path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(format!("{} exceeds {} MiB", path.display(), limit >> 20).into());
    }
    let listed: Listed =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(Some(listed.windows))
}

impl<'a> Report<'a> {
    pub fn new(recording: &'a Recording, out: &Path) -> Result<Self> {
        let rate = recording.manifest.session.rate;
        let mut report = Self {
            recording,
            out: out.to_owned(),
            rate,
            tolerance: recording.manifest.tolerance.clone().unwrap_or_default(),
            samples: vec![],
            pending: BTreeSet::new(),
            due: BTreeMap::new(),
            active: BTreeSet::new(),
            motion: vec![],
            checkpoints: vec![],
            steps: BTreeMap::new(),
            events: BTreeMap::from([(Event::Launch, 0)]),
            arrives: recording
                .steps
                .iter()
                .enumerate()
                .filter(|(_, step)| matches!(step.action, model::Action::Arrive { .. }))
                .map(|(index, _)| index)
                .collect(),
            arrivals: BTreeMap::new(),
            spans: BTreeSet::new(),
            held: None,
            recorded_windows: if matches!(recording.manifest.session.start.compare, Some(Compare::Ui)) {
                recorded_windows(&recording.folder)?
            } else {
                None
            },
            capture_windows: recording.manifest.windows.as_ref().map(|names| {
                names
                    .iter()
                    .map(|name| Window {
                        name: name.clone(),
                        rect: [0; 4],
                    })
                    .collect()
            }),
        };
        for (index, checkpoint) in recording.checkpoints.iter().enumerate() {
            if checkpoint.kind == Kind::Motion {
                let start = (checkpoint.t * rate - 1e-6).ceil() as u64;
                let end = ((checkpoint.t + checkpoint.settle) * rate + 1e-6).floor() as u64;
                report.motion.push((start..=end, &checkpoint.name));
            }
            report.checkpoints.push(CheckpointReport {
                name: &checkpoint.name,
                kind: checkpoint.kind.name(),
                draw_rate: checkpoint.draw_rate,
                step: checkpoint.cause.and_then(|i| {
                    recording.steps.get(i).map(|step| Step {
                        index: i + 1,
                        t: step.t,
                        action: &step.action,
                    })
                }),
                frames: vec![],
                skipped_frames: BTreeMap::new(),
                status: "pending",
                reason: None,
                waiting: None,
                state: checkpoint.state.map(State::Loading),
            });
            for frame in model::reference_frames(&recording.frames, checkpoint)? {
                if let Some(milestone) = recording
                    .frame_milestone(&frame.file)
                    .filter(|&milestone| milestone > super::super::timeline::CURRENT_MILESTONE)
                {
                    if let Some(checkpoint) = report.checkpoints.last_mut() {
                        checkpoint
                            .skipped_frames
                            .insert(frame.file.clone(), milestone.to_string());
                    }
                    continue;
                }
                let align = recording.alignment(checkpoint, &frame.file);
                // REF-014: a held state takes the place of a frame's alignment.
                if checkpoint.state.is_some() && align.is_some() {
                    return Err(format!(
                        "checkpoint {:?} holds a loading state, so its frame may not carry an align",
                        checkpoint.name
                    )
                    .into());
                }
                let (anchor, waiting) = if align.is_none_or(|align| align.event == Event::Action) {
                    arrival_clock(recording, checkpoint, frame)
                } else {
                    (None, None)
                };
                if let Some(step) = waiting {
                    report.spans.insert((step, index));
                }
                report.pending.insert(report.samples.len());
                report.samples.push(Sample {
                    checkpoint: index,
                    frame,
                    align,
                    masks: recording.masks(checkpoint, frame),
                    range: None,
                    reference: None,
                    best: None,
                    anchor,
                    waiting,
                });
            }
        }
        Ok(report)
    }

    pub fn action(&mut self, step: usize, tick: u64) {
        self.steps.insert(step, tick);
    }

    pub fn observe(&mut self, screen: &str, windows: &[Window], tick: u64) -> Result<bool> {
        self.events.entry(Event::Screen(screen.into())).or_insert(tick);
        for window in windows {
            self.events
                .entry(Event::Window(window.name.clone()))
                .or_insert(tick);
        }
        let ready: Vec<_> = self
            .pending
            .iter()
            .filter_map(|&id| {
                let sample = self.samples.get(id)?;
                let checkpoint = self.recording.checkpoints.get(sample.checkpoint)?;
                // Q-1746: a frame waiting for an arrival is compared when the run arrives; REF-014: a held loading
                // state, on the run's loading screen ([`Self::hold_loading`]).
                if sample.waiting.is_some() || checkpoint.state.is_some() {
                    return None;
                }
                let origin = match sample.align.map(|align| &align.event) {
                    Some(Event::Action) | None => match (sample.anchor, checkpoint.cause) {
                        (Some(arrive), _) => self.arrivals.get(&arrive).copied(),
                        (None, Some(step)) => self.steps.get(&step).copied(),
                        (None, None) => Some(0),
                    },
                    Some(event) => self.events.get(event).copied(),
                }?;
                Some((id, origin))
            })
            .collect();
        for (id, origin) in ready {
            let sample = self.samples.get_mut(id).ok_or("missing report sample")?;
            let checkpoint = self
                .recording
                .checkpoints
                .get(sample.checkpoint)
                .ok_or("missing report checkpoint")?;
            let cause_time = sample
                .anchor
                .or(checkpoint.cause)
                .and_then(|i| self.recording.steps.get(i))
                .map_or(0.0, |step| step.t);
            let interval = alignment(
                checkpoint,
                sample.frame,
                sample.align,
                origin,
                cause_time,
                self.rate,
            )?;
            if *interval.start() < tick {
                return Err(format!(
                    "checkpoint {:?} alignment starts before its event can be observed",
                    checkpoint.name
                )
                .into());
            }
            self.due.entry(*interval.start()).or_default().push(id);
            sample.range = Some(interval);
            self.pending.remove(&id);
        }
        self.active.extend(self.due.remove(&tick).into_iter().flatten());
        Ok(!self.active.is_empty()
            || self.motion.iter().any(|(range, _)| range.contains(&tick))
            || self.holding())
    }

    /// Whether the run's frames are kept while the replay waits for an arrival a motion checkpoint spans: from that
    /// checkpoint's step on, its last one before the arrival is compared with the frames that wait (Q-1746).
    fn holding(&self) -> bool {
        let Some(&next) = self.arrives.iter().find(|step| !self.arrivals.contains_key(step)) else {
            return false;
        };
        self.spans.iter().any(|&(step, checkpoint)| {
            step == next
                && self
                    .recording
                    .checkpoints
                    .get(checkpoint)
                    .is_some_and(|checkpoint| {
                        checkpoint
                            .cause
                            .is_none_or(|cause| self.steps.contains_key(&cause))
                    })
        })
    }

    /// REF-033 (Q-1746): the run drew its own first world or zone frame for the `arrive` step `step` at `tick`. The
    /// frames timed after the step now count from `tick`; the motion frames that wait for it are compared with the
    /// run's last frame before it (or, when the run drew none while waiting, with this one), and each such checkpoint
    /// notes the span.
    pub fn arrive(&mut self, step: usize, tick: u64) -> Result<()> {
        self.arrivals.insert(step, tick);
        let t = self.recording.steps.get(step).map_or(0.0, |step| step.t);
        let held = self.held.take();
        let waiting: Vec<_> = self
            .pending
            .iter()
            .copied()
            .filter(|&id| {
                self.samples
                    .get(id)
                    .is_some_and(|sample| sample.waiting == Some(step))
            })
            .collect();
        let mut spans = BTreeMap::<usize, (f64, f64)>::new();
        for id in waiting {
            self.pending.remove(&id);
            let sample = self.samples.get_mut(id).ok_or("missing waiting report sample")?;
            let span = spans
                .entry(sample.checkpoint)
                .or_insert((sample.frame.t, sample.frame.t));
            *span = (span.0.min(sample.frame.t), span.1.max(sample.frame.t));
            match &held {
                Some(held) => {
                    sample.range = Some(held.tick..=held.tick);
                    self.compare(
                        id,
                        held.tick,
                        Run {
                            image: &held.image,
                            categories: held.categories.as_ref(),
                            ui_coverage: held.ui_coverage.as_ref(),
                            windows: &held.windows,
                            logs: &held.logs,
                            vary: &held.vary,
                        },
                    )?;
                }
                None => {
                    sample.range = Some(tick..=tick);
                    self.due.entry(tick).or_default().push(id);
                }
            }
        }
        let what = match self.recording.steps.get(step).map(|step| &step.action) {
            Some(model::Action::Arrive { what }) => what.name(),
            _ => "world",
        };
        for (checkpoint, (from, to)) in spans {
            let (run_tick, compared) = match &held {
                Some(held) => (held.tick, "the run's last frame before its own arrival"),
                None => (tick, "the run's arrival frame, as it drew none while waiting"),
            };
            let run_time = run_tick as f64 / self.rate;
            let entry = self
                .checkpoints
                .get_mut(checkpoint)
                .ok_or("missing waiting checkpoint")?;
            entry.waiting = Some(Waiting {
                recorded_from: from,
                recorded_to: to,
                run_time,
                note: format!(
                    "recorded frames from {from} s to {to} s wait for the {what} arrival at {t} s (step {}); \
                     compared with {compared}, at {run_time} s (Q-1746)",
                    step + 1
                ),
            });
        }
        // The run frames written for motion checkpoints follow the arrival too.
        for (range, name) in &mut self.motion {
            let Some(checkpoint) = self.recording.checkpoints.iter().find(|c| c.name == *name) else {
                continue;
            };
            let end = checkpoint.t + checkpoint.settle;
            if end < t {
                continue;
            }
            let shifted = |time: f64| tick as f64 + (time - t) * self.rate;
            // A checkpoint spanning the arrival keeps its frames from its start or the arrival, whichever is first.
            let start = if checkpoint.t >= t {
                (shifted(checkpoint.t) - 1e-6).ceil() as u64
            } else {
                (*range.start()).min(tick)
            };
            *range = start..=((shifted(end) + 1e-6).floor() as u64).max(start);
        }
        Ok(())
    }

    /// REF-014 (Q-1920): the run shows the loading screen the mark of `checkpoint` holds its state on: its frames
    /// are compared at `tick`, whatever the mark's `t`.
    pub fn hold_loading(&mut self, checkpoint: usize, tick: u64) {
        let ids: Vec<_> = self
            .pending
            .iter()
            .copied()
            .filter(|&id| {
                self.samples
                    .get(id)
                    .is_some_and(|sample| sample.checkpoint == checkpoint)
            })
            .collect();
        for id in ids {
            self.pending.remove(&id);
            if let Some(sample) = self.samples.get_mut(id) {
                sample.range = Some(tick..=tick);
            }
            self.due.entry(tick).or_default().push(id);
        }
    }

    /// REF-014: the loading state a frame compared at this tick (after [`Self::observe`]) holds the run at.
    pub fn held_loading(&self) -> Option<Loading> {
        self.active.iter().find_map(|&id| {
            let sample = self.samples.get(id)?;
            self.recording.checkpoints.get(sample.checkpoint)?.state
        })
    }

    pub fn has_scheduled_frames(&self) -> bool {
        !self.due.is_empty() || !self.active.is_empty()
    }

    /// Whether a frame compared at this tick (after [`Self::observe`]) is a `still` sampled on the session's own
    /// clock: the UI and world at rest (REF-030). A frame with its own `align` follows its event instead (REF-014),
    /// and one holding a loading state is the run's loading screen (REF-014).
    pub fn compares_timed_still(&self) -> bool {
        self.active.iter().any(|&id| {
            self.samples.get(id).is_some_and(|sample| {
                sample.align.is_none()
                    && self
                        .recording
                        .checkpoints
                        .get(sample.checkpoint)
                        .is_some_and(|checkpoint| {
                            checkpoint.kind == Kind::Still && checkpoint.state.is_none()
                        })
            })
        })
    }

    pub fn wants_categories(&self) -> bool {
        (!self.active.is_empty() || self.holding()) && self.recording.manifest.session.start.compare.is_none()
    }

    /// Q-1767: whether the checkpoints compare the UI layer alone (`compare = "ui"`).
    fn compares_ui(&self) -> bool {
        matches!(self.recording.manifest.session.start.compare, Some(Compare::Ui))
    }

    /// Q-1767 (REF-034): whether the frame at this tick (after [`Self::observe`]) needs the run's UI coverage pass: a
    /// `compare = "ui"` frame is compared or kept. Other runs never render it.
    pub fn wants_ui_coverage(&self) -> bool {
        (!self.active.is_empty() || self.holding()) && self.compares_ui()
    }

    pub fn frame(&mut self, tick: u64, run: Run<'_>) -> Result<()> {
        let Run {
            image,
            categories,
            ui_coverage,
            windows,
            logs,
            vary,
        } = run;
        if self.holding() {
            self.held = Some(Held {
                tick,
                image: image.clone(),
                categories: categories.cloned(),
                ui_coverage: ui_coverage.cloned(),
                windows: windows.to_vec(),
                logs: logs.to_vec(),
                vary: vary.to_vec(),
            });
        }
        for (_, checkpoint) in self.motion.iter().filter(|(range, _)| range.contains(&tick)) {
            let path = self
                .out
                .join(checkpoint)
                .join("run")
                .join(format!("frame-{tick:05}.png"));
            images::write_png(&path, image)?;
        }
        let mut done = vec![];
        for id in self.active.iter().copied().collect::<Vec<_>>() {
            if self.compare(id, tick, run)? {
                done.push(id);
            }
        }
        for id in done {
            self.active.remove(&id);
        }
        Ok(())
    }

    /// Compares sample `id` with the run's frame at `tick`, keeping the best; at the end of its range writes its
    /// artifacts and returns `true`.
    fn compare(&mut self, id: usize, tick: u64, run: Run<'_>) -> Result<bool> {
        let Run {
            image,
            categories,
            ui_coverage,
            windows,
            logs,
            vary,
        } = run;
        let compares_ui = self.compares_ui();
        let sample = self.samples.get_mut(id).ok_or("missing due report sample")?;
        // Q-1769, Q-1771: the windows the recorded frame shows: `recording.json`'s list for the frame, else
        // `capture.toml`'s list for every frame, else (`None`) the run's own.
        let recorded = self
            .recorded_windows
            .as_ref()
            .and_then(|listed| listed.get(&sample.frame.file))
            .or(self.capture_windows.as_ref())
            .map(Vec::as_slice);
        let source = self.recording.folder.join(&sample.frame.file);
        if sample.reference.is_none() {
            sample.reference =
                Some(images::read_png(&source).map_err(|error| {
                    format!("could not read session frame {}: {error}", source.display())
                })?);
        }
        let (reference, alpha) = sample.reference.as_ref().ok_or("missing reference frame")?;
        let mut actual = image.clone();
        if !alpha {
            images::drop_alpha(&mut actual);
        }
        let mut masks: Vec<_> = sample.masks.iter().map(|&(rect, _)| rect).collect();
        // REF-032 (Q-1965): the log windows' line area is masked unless the capture scores it, and then masks the
        // scroll track as the checkpoint's own masks over the lines do.
        let log_text = if matches!(self.recording.manifest.log_text, Some(LogText::Scored)) {
            Vec::new()
        } else {
            log_text_masks([reference.width, reference.height], logs)
        };
        masks.extend(log_text.iter().map(|&(rect, _)| rect));
        // REF-032 (Q-1884): the checkpoint's own masks over a log window's lines mask its scroll track, in every
        // compare mode.
        let log_scroll = log_scroll_masks([reference.width, reference.height], &masks, logs);
        masks.extend(log_scroll.iter().map(|&(rect, _)| rect));
        masks.extend(vary.iter().copied());
        let checkpoint = self
            .checkpoints
            .get(sample.checkpoint)
            .ok_or("missing due checkpoint")?;
        // Q-1767, Q-1769: a `compare = "ui"` frame scores only the run's UI pixels with alpha at least 0.9, so it needs
        // the coverage pass.
        let ui = if compares_ui {
            masks.extend(world_masks([reference.width, reference.height], windows));
            let coverage = ui_coverage.ok_or_else(|| {
                format!(
                    "checkpoint {:?} compares the UI layer (compare = \"ui\"), but the replay produced no UI coverage \
                     pass to mask the world seen through its windows (Q-1767)",
                    checkpoint.name
                )
            })?;
            Some(UiLayer::new(
                coverage,
                [reference.width, reference.height],
                windows,
                recorded,
            )?)
        } else {
            None
        };
        let (total, regions) = score(
            reference,
            &actual,
            categories,
            &masks,
            windows,
            ui.as_ref(),
            &self.tolerance,
        )?;
        let artifacts = if checkpoint.kind == "motion" {
            format!("frame-{id:05}")
        } else {
            ".".into()
        };
        let compared = Compared {
            file: sample.frame.file.clone(),
            stock_time: sample.frame.t,
            run_time: tick as f64 / self.rate,
            windows: windows.to_vec(),
            masks: masks.iter().map(|mask| mask.0).collect(),
            mask_reasons: sample
                .masks
                .iter()
                .filter_map(|&(rect, reason)| {
                    Some(MaskReason {
                        rect: rect.0,
                        reason: reason?.into(),
                        window: None,
                        pixels: None,
                    })
                })
                .chain(log_text.iter().map(|&(rect, window)| MaskReason {
                    rect: rect.0,
                    reason: LOG_TEXT.into(),
                    window: Some(window.into()),
                    pixels: None,
                }))
                .chain(log_scroll.iter().map(|&(rect, window)| MaskReason {
                    rect: rect.0,
                    reason: LOG_SCROLL.into(),
                    window: Some(window.into()),
                    pixels: None,
                }))
                .chain(vary.iter().map(|rect| MaskReason {
                    rect: rect.0,
                    reason: VITALS_VARY.into(),
                    window: None,
                    pixels: None,
                }))
                .chain(
                    ui.iter()
                        .flat_map(|ui| windows.iter().zip(&ui.windows))
                        .filter(|(_, layer)| layer.see_through() > 0)
                        .map(|(window, layer)| MaskReason {
                            rect: layer.rect,
                            reason: UI_SEE_THROUGH.into(),
                            window: Some(window.name.clone()),
                            pixels: Some(layer.see_through()),
                        }),
                )
                .collect(),
            artifacts,
            total,
            regions,
        };
        let mut candidate = Candidate {
            compared,
            image: actual,
            categories: None,
            ui_coverage: None,
        };
        if sample
            .best
            .as_ref()
            .is_none_or(|best| candidate.rank() < best.rank())
        {
            candidate.categories = categories.cloned();
            candidate.ui_coverage = ui.as_ref().map(|ui| ui.coverage.clone());
            sample.best = Some(candidate);
        }
        if sample.range.as_ref().is_some_and(|range| *range.end() == tick) {
            let checkpoint = self
                .checkpoints
                .get_mut(sample.checkpoint)
                .ok_or("missing due checkpoint")?;
            let best = sample.best.take().ok_or("no aligned frames")?;
            let out = self.out.join(checkpoint.name);
            let out = if checkpoint.kind == "motion" {
                out.join(&best.compared.artifacts)
            } else {
                out
            };
            let masks: Vec<_> = best.compared.masks.iter().copied().map(Rect).collect();
            images::write_artifacts(&out, &source, reference, &best.image, &masks).map_err(|error| {
                format!("could not write session artifacts in {}: {error}", out.display())
            })?;
            write_categories(
                &out,
                &best.image,
                best.categories.as_ref(),
                &masks,
                &best.compared.windows,
                best.ui_coverage.as_ref(),
            )?;
            if let Some(coverage) = &best.ui_coverage {
                write_ui_coverage(&out, coverage)?;
            }
            sample.reference = None;
            checkpoint.frames.push(best.compared);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn finish(mut self, notes: &[String], interruption: Option<&str>) -> Result<bool> {
        let mut largest = vec![];
        let mut passed = self.pending.is_empty() && !self.has_scheduled_frames() && interruption.is_none();
        for checkpoint in &mut self.checkpoints {
            checkpoint
                .frames
                .sort_by(|a, b| a.stock_time.total_cmp(&b.stock_time));
            let unresolved = self.pending.iter().chain(self.due.values().flatten()).any(|&i| {
                self.samples
                    .get(i)
                    .and_then(|s| self.recording.checkpoints.get(s.checkpoint))
                    .is_some_and(|source| source.name == checkpoint.name)
            });
            let mut worst = BTreeMap::<String, (&str, Score)>::new();
            let mut compared = false;
            let mut failed = unresolved;
            let mut ui_missing = false;
            for frame in &checkpoint.frames {
                compared |= frame.total.pixels > 0;
                ui_missing |= frame
                    .regions
                    .values()
                    .any(|score| score.failure == Some(UI_MISSING));
                failed |= !frame.total.passed || frame.regions.values().any(|score| !score.passed);
                for (region, score) in &frame.regions {
                    let entry = worst
                        .entry(region.clone())
                        .or_insert((&frame.file, score.clone()));
                    if (entry.1.passed && !score.passed)
                        || (entry.1.passed == score.passed && score.score > entry.1.score)
                    {
                        *entry = (&frame.file, score.clone());
                    }
                }
            }
            checkpoint.reason = if unresolved {
                Some("replay ended before all aligned frames were compared")
            } else if ui_missing {
                Some(
                    "UI_MISSING: a window the recorded frame shows is not open in the run, or under 5% of its \
                     rectangle has UI coverage (Q-1769)",
                )
            } else if !compared && checkpoint.frames.is_empty() && !checkpoint.skipped_frames.is_empty() {
                Some("frame milestone not reached")
            } else if !compared {
                Some("all pixels are masked")
            } else {
                None
            };
            checkpoint.status = if failed {
                "failed"
            } else if compared {
                "passed"
            } else {
                "not_compared"
            };
            passed &= !failed;
            json(&self.out.join(checkpoint.name).join("scores.json"), checkpoint)?;
            largest.extend(worst.into_iter().map(|(region, (frame, score))| Ranked {
                checkpoint: checkpoint.name,
                region,
                frame: frame.into(),
                step: checkpoint.step.clone(),
                score,
            }));
        }
        rank(&mut largest);
        for entry in largest.iter().filter(|entry| !entry.score.passed) {
            let step = entry.step.as_ref().map_or_else(
                || "start".into(),
                |step| format!("step {} ({:?})", step.index, step.action),
            );
            let failure = entry
                .score
                .failure
                .map_or_else(String::new, |failure| format!(" {failure}"));
            println!(
                "FAIL {} / {} / {} score {:.6}{failure} after {step}",
                self.recording.manifest.name(),
                entry.checkpoint,
                entry.region,
                entry.score.score
            );
        }
        json(
            &self.out.join("summary.json"),
            &serde_json::json!({
                "passed": passed,
                "setup_notes": notes,
                "interruption": interruption,
                "tolerance": self.tolerance,
                "checkpoints": self.checkpoints,
                "largest_differences": largest,
            }),
        )?;
        Ok(passed)
    }
}

/// REF-033 and REF-034 (Q-1746): for a frame on the session's clock, the `arrive` step its time counts from (the
/// last one after its checkpoint's step and at or before its time), or, for a motion frame before an arrival its
/// checkpoint spans, the `arrive` step it waits for.
fn arrival_clock(
    recording: &Recording,
    checkpoint: &Checkpoint,
    frame: &Frame,
) -> (Option<usize>, Option<usize>) {
    // REF-030 (Q-1847): a still is sampled at its row's `t`; its `settle` adds no delay.
    let time = match checkpoint.kind {
        Kind::Still => checkpoint.t,
        Kind::Motion => frame.t.max(checkpoint.t),
    };
    let arrives = recording
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| matches!(step.action, model::Action::Arrive { .. }));
    let end = checkpoint.t + checkpoint.settle;
    if checkpoint.kind == Kind::Motion
        && let Some((step, _)) = arrives
            .clone()
            .find(|(_, step)| time < step.t && checkpoint.t < step.t && step.t <= end)
    {
        return (None, Some(step));
    }
    let anchor = arrives
        .rev()
        .find(|&(index, step)| checkpoint.cause.is_none_or(|cause| index > cause) && step.t <= time)
        .map(|(index, _)| index);
    (anchor, None)
}

fn alignment(
    checkpoint: &Checkpoint,
    frame: &Frame,
    explicit: Option<&At>,
    origin: u64,
    cause: f64,
    rate: f64,
) -> Result<RangeInclusive<u64>> {
    // REF-030 (Q-1847): a still is sampled at its row's `t`; its `settle` adds no delay.
    let run_time = match checkpoint.kind {
        Kind::Still => checkpoint.t,
        Kind::Motion => frame.t.max(checkpoint.t),
    };
    let (dt, within) = explicit.map_or_else(
        || {
            let within = if checkpoint.kind == Kind::Motion && checkpoint.draw_rate < rate {
                1.0 / checkpoint.draw_rate
            } else {
                0.0
            };
            (run_time - cause, within)
        },
        |align| (align.dt, align.within),
    );
    let start = origin as f64 + dt * rate;
    let (first, last) = if within == 0.0 {
        (start.round(), start.round())
    } else {
        ((start - 1e-6).ceil(), (start + within * rate + 1e-6).floor())
    };
    if first < 0.0 || last < first || last > f64::from(MAX_TICKS) {
        return Err(format!("no valid fixed frames for checkpoint {:?}", checkpoint.name).into());
    }
    Ok(first as u64..=last as u64)
}

pub(super) fn json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    serde_json::to_writer_pretty(File::create(path)?, value)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t_ref_02_masks_and_ranks_overlapping_windows_and_world() {
        let reference = RgbaImage {
            width: 4,
            height: 2,
            rgba: [0, 0, 0, 255].repeat(8),
        };
        let mut run = reference.clone();
        run.rgba[0] = 255; // masked
        run.rgba[4] = 100; // stack overlap, front wins
        run.rgba[8] = 15; // back
        let windows = vec![
            Window {
                name: "front".into(),
                rect: [0, 0, 2, 2],
            },
            Window {
                name: "back".into(),
                rect: [1, 0, 3, 2],
            },
        ];
        let (total, scores) = score(
            &reference,
            &run,
            None,
            &[Rect([0, 0, 1, 1])],
            &windows,
            None,
            &Tolerance::default(),
        )
        .unwrap();
        assert_eq!(total.pixels, 7);
        assert_eq!(scores["front"].pixels, 3);
        assert_eq!(scores["back"].pixels, 2);
        assert!(scores["unclassified"].passed);
        assert!(!scores["front"].passed);
        let mut entries: Vec<_> = scores
            .into_iter()
            .map(|(region, score)| Ranked {
                region,
                score,
                checkpoint: "walk",
                frame: "fixture".into(),
                step: None,
            })
            .collect();
        rank(&mut entries);
        assert_eq!(
            entries.into_iter().map(|entry| entry.region).collect::<Vec<_>>(),
            ["back", "front", "unclassified"]
        );
    }

    #[test]
    fn t_ref_02_slow_motion_uses_a_forward_alignment_window() {
        let mut checkpoint = Checkpoint {
            name: "walk".into(),
            t: 2.0,
            kind: Kind::Motion,
            settle: 1.0,
            draw_rate: 10.0,
            cause: Some(0),
            image: None,
            state: None,
        };
        let frame = Frame {
            t: 2.05,
            file: "fixture".into(),
        };
        assert_eq!(
            alignment(&checkpoint, &frame, None, 59, 1.95, 30.0).unwrap(),
            62..=65
        );
        // REF-030 (Q-1847): a still is one frame at its row's `t`, 0.05 s after its step; `settle` adds no delay.
        checkpoint.kind = Kind::Still;
        assert_eq!(
            alignment(&checkpoint, &frame, None, 59, 1.95, 30.0).unwrap(),
            61..=61
        );
    }

    /// REF-030 (Q-1847): a still whose state had been at rest for `settle` seconds before its row's `t` is sampled at
    /// that `t`, the captured frame: its reference frame, its run tick and the `arrive` step its time counts from
    /// (none here, as the arrival comes after `t`) all follow `t`, not `t + settle`.
    #[test]
    fn q1847_still_with_settle_is_sampled_at_its_rows_t() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        fs::write(
            dir.join("capture.toml"),
            "id = \"synthetic\"\nkind = \"session\"\n[session]\nrate = 20\nsteps = \"steps.toml\"\n\
             video = \"frames/frame-%05d.png\"\n[session.start]\n\
             character = { race = 1, class = 1, level = 1, zone = 1, position = [5, 0, 5], heading = 0 }\n",
        )
        .unwrap();
        fs::write(
            dir.join("steps.toml"),
            "[[step]]\nt = 0.5\naction = 'mark'\nname = 'rest'\nkind = 'still'\nsettle = 1.0\n\
             [[step]]\nt = 1.0\naction = 'arrive'\nwhat = 'world'\n",
        )
        .unwrap();
        fs::write(
            dir.join("checkpoints.csv"),
            "name,t,frame,kind,settle,draw_rate\nrest,0.5,10,still,1.0,20\n",
        )
        .unwrap();
        fs::write(
            dir.join("frames.csv"),
            "file,t\nframes/frame-00010.png,0.5\nframes/frame-00020.png,1.0\nframes/frame-00030.png,1.5\n",
        )
        .unwrap();
        fs::write(dir.join("traffic.csv"), "t,direction,message,fields,bundled\n").unwrap();
        let recording = Recording::read(dir, false).unwrap();
        let checkpoint = &recording.checkpoints[0];
        assert_eq!(checkpoint.settle, 1.0, "settle is still read");

        let reference = model::reference_frames(&recording.frames, checkpoint).unwrap();
        assert_eq!(reference.len(), 1);
        assert_eq!(reference[0].file, "frames/frame-00010.png");
        assert_eq!(arrival_clock(&recording, checkpoint, &reference[0]), (None, None));
        assert_eq!(
            alignment(checkpoint, &reference[0], None, 0, 0.0, 20.0).unwrap(),
            10..=10
        );

        // The replay compares the still from tick 10, its row's `t`, though the run never arrives.
        let out = tempfile::tempdir().unwrap();
        let mut report = Report::new(&recording, out.path()).unwrap();
        let compared: Vec<_> = (0..40)
            .filter(|&tick| report.observe("world", &[], tick).unwrap())
            .collect();
        assert_eq!(compared.first(), Some(&10), "{compared:?}");
        assert_eq!(
            report
                .samples
                .iter()
                .map(|sample| sample.range.clone())
                .collect::<Vec<_>>(),
            [Some(10..=10)]
        );
    }

    #[test]
    fn t_ref_02_only_timed_stills_ask_for_a_world_at_rest() {
        // One synthetic session per checkpoint, at 20 frames per second.
        let session = |row: &str, align: &str| {
            let folder = tempfile::tempdir().unwrap();
            let dir = folder.path();
            let name = row.split(',').next().unwrap();
            let t = row.split(',').nth(1).unwrap();
            fs::write(
                dir.join("capture.toml"),
                format!(
                    "id = \"synthetic\"\nkind = \"session\"\n{align}\n[session]\nrate = 20\nsteps = \"steps.toml\"\n\
                     video = \"frames/frame-%05d.png\"\n[session.start]\n\
                     character = {{ race = 1, class = 1, level = 1, zone = 1, position = [5, 0, 5], heading = 0 }}\n"
                ),
            )
            .unwrap();
            fs::write(
                dir.join("checkpoints.csv"),
                format!("name,t,frame,kind,settle,draw_rate\n{row}\n"),
            )
            .unwrap();
            fs::write(
                dir.join("steps.toml"),
                format!("[[step]]\nt = {t}\naction = 'mark'\nname = '{name}'\n"),
            )
            .unwrap();
            fs::write(
                dir.join("frames.csv"),
                "file,t\nframes/frame-00010.png,0.5\nframes/frame-00020.png,1.0\nframes/frame-00022.png,1.1\n\
                 frames/frame-00030.png,1.5\n",
            )
            .unwrap();
            fs::write(dir.join("traffic.csv"), "t,direction,message,fields,bundled\n").unwrap();
            let recording = Recording::read(dir, false).unwrap();
            (folder, recording)
        };
        // Each tick's (compared, timed still); the loading screen first shows at tick 30.
        let run = |recording: &Recording| {
            let out = tempfile::tempdir().unwrap();
            let mut report = Report::new(recording, out.path()).unwrap();
            (0..40)
                .map(|tick| {
                    let screen = if tick < 30 { "world" } else { "loading" };
                    let compared = report.observe(screen, &[], tick).unwrap();
                    (compared, report.compares_timed_still())
                })
                .collect::<Vec<_>>()
        };
        let ticks = |states: &[(bool, bool)], wanted: (bool, bool)| {
            states
                .iter()
                .enumerate()
                .filter(|&(_, &state)| state == wanted)
                .map(|(tick, _)| tick)
                .collect::<Vec<_>>()
        };

        // A still on the session clock is compared at its mark (tick 10) and asks for the world at rest.
        let (_folder, still) = session("rest,0.5,10,still,0,20", "");
        let states = run(&still);
        assert_eq!(ticks(&states, (true, true)), (10..40).collect::<Vec<_>>());
        assert_eq!(ticks(&states, (false, false)), (0..10).collect::<Vec<_>>());

        // A motion checkpoint is compared from its mark (tick 20) but keeps the session's time.
        let (_folder, motion) = session("walk,1.0,20,motion,0.2,20", "");
        let states = run(&motion);
        assert_eq!(ticks(&states, (true, false)), (20..40).collect::<Vec<_>>());
        assert!(ticks(&states, (true, true)).is_empty());

        // A still with its own alignment follows its event (here the loading screen), never the world.
        let (_folder, aligned) = session(
            "door,1.5,30,still,0,20",
            "[[checkpoint]]\nname = \"door\"\nmask = []\nalign = { event = \"screen:loading\", dt = 0.0 }",
        );
        let states = run(&aligned);
        assert_eq!(ticks(&states, (true, false)), (30..40).collect::<Vec<_>>());
        assert!(ticks(&states, (true, true)).is_empty());
    }

    /// REF-033 and REF-034 (Q-1746): in a motion checkpoint spanning an `arrive` step, the recorded frames before
    /// its `t` are compared with the run's last frame before its own arrival and noted as waiting; the frames from
    /// `t` on, and later checkpoints, count from the run's arrival.
    #[test]
    fn q1746_motion_checkpoint_across_an_arrival_waits_then_aligns() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        fs::create_dir_all(dir.join("frames")).unwrap();
        fs::write(
            dir.join("capture.toml"),
            "id = \"synthetic\"\nkind = \"session\"\n[session]\nrate = 20\nsteps = \"steps.toml\"\n\
             video = \"frames/frame-%05d.png\"\n[session.start]\n\
             character = { race = 1, class = 1, level = 1, zone = 1, position = [5, 0, 5], heading = 0 }\n",
        )
        .unwrap();
        fs::write(
            dir.join("steps.toml"),
            "[[step]]\nt = 0.1\naction = 'key'\nname = 'Return'\n\
             [[step]]\nt = 4.8\naction = 'mark'\nname = 'login'\nkind = 'motion'\nsettle = 0.4\n\
             [[step]]\nt = 5.0\naction = 'arrive'\nwhat = 'world'\n\
             [[step]]\nt = 6.0\naction = 'mark'\nname = 'after'\n",
        )
        .unwrap();
        fs::write(
            dir.join("checkpoints.csv"),
            "name,t,frame,kind,settle,draw_rate\nlogin,4.8,96,motion,0.4,20\nafter,6.0,120,still,0,20\n",
        )
        .unwrap();
        let mut csv = String::from("file,t\n");
        for t in [4.8, 4.9, 5.0, 5.1, 5.2, 6.0] {
            let file = format!("frames/frame-{:05}.png", (t * 20.0_f64).round() as u32);
            csv += &format!("{file},{t}\n");
            image::RgbaImage::from_pixel(4, 2, image::Rgba([0, 0, 0, 255]))
                .save(dir.join(file))
                .unwrap();
        }
        fs::write(dir.join("frames.csv"), csv).unwrap();
        fs::write(dir.join("traffic.csv"), "t,direction,message,fields,bundled\n").unwrap();
        let recording = Recording::read(dir, false).unwrap();

        // `key` and `arrival` are the ticks at which the run plays the key and draws its first world frame.
        let replay = |key: Option<u64>, arrival: u64| {
            let out = tempfile::tempdir().unwrap();
            let mut report = Report::new(&recording, out.path()).unwrap();
            for tick in 0..80 {
                if Some(tick) == key {
                    report.action(0, tick);
                }
                if tick == arrival {
                    report.arrive(2, tick).unwrap();
                }
                if report.observe("world", &[], tick).unwrap() {
                    let image = RgbaImage {
                        width: 4,
                        height: 2,
                        rgba: [0, 0, 0, 255].repeat(8),
                    };
                    let run = Run {
                        image: &image,
                        categories: None,
                        ui_coverage: None,
                        windows: &[],
                        logs: &[],
                        vary: &[],
                    };
                    report.frame(tick, run).unwrap();
                }
            }
            assert!(report.finish(&[], None).unwrap());
            let summary: serde_json::Value =
                serde_json::from_slice(&fs::read(out.path().join("summary.json")).unwrap()).unwrap();
            let checkpoints = summary["checkpoints"].as_array().unwrap().clone();
            let times: Vec<Vec<(f64, f64)>> = checkpoints
                .iter()
                .map(|checkpoint| {
                    checkpoint["frames"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|frame| {
                            let time = |key: &str| (frame[key].as_f64().unwrap() * 1e6).round() / 1e6;
                            (time("stock_time"), time("run_time"))
                        })
                        .collect()
                })
                .collect();
            (checkpoints, times)
        };

        // The run plays the key at tick 3 and arrives at tick 12 (0.6 s), long before the recording's 5 s.
        let (checkpoints, times) = replay(Some(3), 12);
        assert_eq!(
            times[0],
            [(4.8, 0.55), (4.9, 0.55), (5.0, 0.6), (5.1, 0.7), (5.2, 0.8)]
        );
        assert_eq!(times[1], [(6.0, 1.6)]);
        let waiting = &checkpoints[0]["waiting"];
        assert_eq!(
            (waiting["recorded_from"].as_f64(), waiting["recorded_to"].as_f64()),
            (Some(4.8), Some(4.9)),
            "{waiting}"
        );
        assert_eq!(waiting["run_time"].as_f64(), Some(0.55));
        let note = waiting["note"].as_str().unwrap();
        assert!(
            note.contains("from 4.8 s to 4.9 s wait for the world arrival at 5 s (step 3)"),
            "{note}"
        );
        assert!(checkpoints[1]["waiting"].is_null());

        // A run that drew nothing before its arrival compares the waiting frames with its arrival frame.
        let (checkpoints, times) = replay(None, 0);
        assert_eq!(
            times[0],
            [(4.8, 0.0), (4.9, 0.0), (5.0, 0.0), (5.1, 0.1), (5.2, 0.2)]
        );
        assert_eq!(times[1], [(6.0, 1.0)]);
        let note = checkpoints[0]["waiting"]["note"].as_str().unwrap();
        assert!(note.contains("the run's arrival frame"), "{note}");
    }

    /// A 4 × 2 UI coverage image from its alpha bytes, row by row.
    fn q1767_coverage(alpha: [u8; 8]) -> UiCoverageImage {
        UiCoverageImage {
            size: cs_platform::window::PixelSize::new(4, 2),
            alpha: alpha.to_vec(),
        }
    }

    fn q1767_window() -> Vec<Window> {
        vec![Window {
            name: "panel".into(),
            rect: [0, 0, 4, 2],
        }]
    }

    fn q1767_black() -> RgbaImage {
        RgbaImage {
            width: 4,
            height: 2,
            rgba: [0, 0, 0, 255].repeat(8),
        }
    }

    /// Q-1767, Q-1769 (REF-034): inside a window, a `compare = "ui"` frame does not score the pixels the run's UI
    /// leaves see-through (alpha below 0.9), so the world showing there passes; a difference on the scored UI pixels
    /// still fails.
    #[test]
    fn q1767_see_through_window_pixels_are_not_scored() -> Result<()> {
        let windows = q1767_window();
        // Six of the eight pixels are UI with alpha at least 0.9; the last two of the bottom row show the world.
        let coverage = q1767_coverage([255, 255, 255, 255, 240, 230, 229, 0]);
        let ui = UiLayer::new(&coverage, [4, 2], &windows, None)?;
        assert_eq!(
            ui.windows,
            [WindowCoverage {
                rect: [0, 0, 4, 2],
                pixels: 8,
                scored: 6,
                covered: 7,
            }]
        );
        let reference = q1767_black();
        let mut run = reference.clone();
        // The world seen through the window differs.
        run.rgba[6 * 4] = 200;
        run.rgba[7 * 4 + 1] = 200;
        let tolerance = Tolerance::default();
        let (total, regions) = score(&reference, &run, None, &[], &windows, Some(&ui), &tolerance)?;
        let panel = regions.get("panel").ok_or("no panel region")?;
        assert_eq!((total.pixels, panel.pixels), (6, 6));
        assert!(total.passed && panel.passed);
        assert_eq!(
            (panel.opaque, panel.covered, panel.open, panel.failure),
            (Some(0.75), Some(0.875), Some(true), None)
        );

        // A UI difference on an opaque pixel fails.
        run.rgba[1] = 200;
        let (total, regions) = score(&reference, &run, None, &[], &windows, Some(&ui), &tolerance)?;
        assert!(!total.passed);
        assert!(!regions.get("panel").ok_or("no panel region")?.passed);
        Ok(())
    }

    /// A `width` × `height` UI coverage image from its alpha bytes, row by row.
    fn q1769_coverage(width: u32, height: u32, alpha: Vec<u8>) -> UiCoverageImage {
        assert_eq!(alpha.len(), (width * height) as usize);
        UiCoverageImage {
            size: cs_platform::window::PixelSize::new(width, height),
            alpha,
        }
    }

    fn q1769_black(width: u32, height: u32) -> RgbaImage {
        RgbaImage {
            width,
            height,
            rgba: [0, 0, 0, 255].repeat((width * height) as usize),
        }
    }

    /// Scores `run` against `reference` under `compare = "ui"` with the run's `windows` and coverage, and the
    /// windows the recorded frame shows.
    fn q1769_score(
        reference: &RgbaImage,
        run: &RgbaImage,
        coverage: &UiCoverageImage,
        windows: &[Window],
        recorded: Option<&[Window]>,
    ) -> Result<(Score, BTreeMap<String, Score>)> {
        let ui = UiLayer::new(coverage, [reference.width, reference.height], windows, recorded)?;
        score(
            reference,
            run,
            None,
            &[],
            windows,
            Some(&ui),
            &Tolerance::default(),
        )
    }

    /// Q-1769 (REF-034): pixels with run UI alpha at least 0.9 (coverage byte 230 and up) are scored; at 229 they
    /// are masked `UI_SEE_THROUGH`, so a difference there passes.
    #[test]
    fn q1769_pixels_from_ui_alpha_0_9_are_scored() -> Result<()> {
        let windows = q1767_window();
        let reference = q1767_black();
        // Alpha 0.9 exactly falls between bytes 229 and 230.
        let coverage = q1767_coverage([255, 255, 255, 255, 255, 255, 230, 229]);
        let mut run = reference.clone();
        // The world differs under the pixel at 229: masked, it passes.
        run.rgba[7 * 4] = 200;
        let (total, regions) = q1769_score(&reference, &run, &coverage, &windows, None)?;
        let panel = regions.get("panel").ok_or("no panel region")?;
        assert_eq!((total.pixels, panel.pixels), (7, 7));
        assert!(total.passed && panel.passed);
        assert_eq!(panel.opaque, Some(0.875));

        // The same difference under the pixel at 230 is scored and fails, as does one under alpha 1.
        for pixel in [6, 0] {
            let mut run = reference.clone();
            run.rgba[pixel * 4] = 200;
            let (total, regions) = q1769_score(&reference, &run, &coverage, &windows, None)?;
            let panel = regions.get("panel").ok_or("no panel region")?;
            assert!(!total.passed && !panel.passed, "pixel {pixel}");
            assert_eq!(panel.failure, None, "pixel {pixel}");
        }
        Ok(())
    }

    /// Q-1769 (REF-034): a translucent window (alpha 0.5 throughout) is masked whole but has coverage, so it does
    /// not fail as `UI_MISSING` (with no pixel scored it has no region); a window with no coverage at all does, and
    /// keeps its region though every pixel is masked.
    #[test]
    fn q1769_translucent_window_passes_and_an_empty_one_fails_ui_missing() -> Result<()> {
        let windows = q1767_window();
        let reference = q1767_black();
        let mut run = reference.clone();
        // The world seen through the translucent body differs everywhere.
        for pixel in run.rgba.as_chunks_mut::<4>().0 {
            pixel[0] = 200;
        }
        for (alpha, missing) in [([128; 8], false), ([1; 8], false), ([0; 8], true)] {
            let coverage = q1767_coverage(alpha);
            let (total, regions) = q1769_score(&reference, &run, &coverage, &windows, None)?;
            assert_eq!(total.pixels, 0, "{alpha:?}");
            assert!(total.passed, "{alpha:?}");
            let Some(panel) = regions.get("panel") else {
                assert!(!missing, "a missing window keeps its region");
                continue;
            };
            assert!(missing, "{alpha:?}");
            assert_eq!(
                (
                    panel.passed,
                    panel.failure,
                    panel.opaque,
                    panel.covered,
                    panel.open
                ),
                (false, Some(UI_MISSING), Some(0.0), Some(0.0), Some(true)),
                "{alpha:?}"
            );
        }
        Ok(())
    }

    /// Q-1769 (REF-034): a window fails as `UI_MISSING` when under 5% of its rectangle has any coverage: of 40
    /// pixels, one at alpha 1 and one at alpha just above 0 (exactly 5%) pass, the alpha-1 pixel alone fails. The
    /// alpha-1 pixel is scored, so the window keeps its region either way.
    #[test]
    fn q1769_window_under_5_percent_covered_fails_ui_missing() -> Result<()> {
        let windows = vec![Window {
            name: "panel".into(),
            rect: [0, 0, 10, 4],
        }];
        let reference = q1769_black(10, 4);
        for (covered, missing) in [(&[255, 1][..], false), (&[255], true), (&[255, 1, 1, 1], false)] {
            let mut alpha = vec![0; 40];
            alpha[..covered.len()].copy_from_slice(covered);
            let coverage = q1769_coverage(10, 4, alpha);
            let (_, regions) = q1769_score(&reference, &reference, &coverage, &windows, None)?;
            let panel = regions.get("panel").ok_or("a scored window keeps its region")?;
            assert_eq!(panel.pixels, 1, "{covered:?}");
            assert_eq!(panel.passed, !missing, "{covered:?}");
            assert_eq!(panel.failure, missing.then_some(UI_MISSING), "{covered:?}");
            assert_eq!(panel.covered, Some(covered.len() as f64 / 40.0), "{covered:?}");
        }
        Ok(())
    }

    /// Q-1769 (REF-034): a window the recorded frame shows that the run does not have open fails as `UI_MISSING`
    /// with `open = false`, though no run pixel belongs to it; a run window the recorded frame does not show is not
    /// `UI_MISSING`, however little it covers; windows match by name.
    #[test]
    fn q1769_window_the_recorded_frame_shows_and_the_run_does_not_open_fails_ui_missing() -> Result<()> {
        let reference = q1767_black();
        let coverage = q1767_coverage([255; 8]);
        let run = q1767_window();
        let bag = Window {
            name: "bag".into(),
            rect: [0, 0, 2, 2],
        };
        let recorded = [run[0].clone(), bag.clone()];
        let (total, regions) = q1769_score(&reference, &reference, &coverage, &run, Some(&recorded))?;
        let missing = regions.get("bag").ok_or("a closed window has its region")?;
        assert_eq!(
            (missing.pixels, missing.passed, missing.failure, missing.open),
            (0, false, Some(UI_MISSING), Some(false))
        );
        assert_eq!((missing.opaque, missing.covered), (None, None));
        let panel = regions.get("panel").ok_or("no panel region")?;
        assert_eq!((panel.passed, panel.open), (true, Some(true)));
        assert!(total.passed);

        // The recorded frame shows only the panel; the run's extra, empty bag window is scored but not missing.
        let windows = [run[0].clone(), bag];
        let coverage = q1767_coverage([0, 0, 255, 255, 0, 0, 255, 255]);
        let (_, regions) = q1769_score(&reference, &reference, &coverage, &windows, Some(&run))?;
        let extra = regions.get("bag");
        assert!(
            extra.is_none_or(|bag| bag.failure.is_none() && bag.passed),
            "{:?}",
            extra.map(|bag| bag.open)
        );
        assert_eq!(regions.get("panel").and_then(|panel| panel.failure), None);
        Ok(())
    }

    /// Q-1767 (REF-034): without `compare = "ui"` nothing changes: no coverage is asked for and every window pixel
    /// is scored.
    #[test]
    fn q1767_non_ui_compare_is_unchanged() -> Result<()> {
        let windows = q1767_window();
        let reference = q1767_black();
        let mut run = reference.clone();
        run.rgba[7 * 4] = 200;
        let (total, regions) = score(&reference, &run, None, &[], &windows, None, &Tolerance::default())?;
        let panel = regions.get("panel").ok_or("no panel region")?;
        assert_eq!((total.pixels, panel.pixels), (8, 8));
        assert!(!panel.passed);
        assert_eq!((panel.opaque, panel.failure), (None, None));

        let (_folder, recording) = q1767_session("")?;
        let out = tempfile::tempdir()?;
        let mut report = Report::new(&recording, out.path())?;
        for tick in 0..12 {
            if report.observe("world", &windows, tick)? {
                assert!(!report.wants_ui_coverage());
                let run = Run {
                    image: &run,
                    categories: None,
                    ui_coverage: None,
                    windows: &windows,
                    logs: &[],
                    vary: &[],
                };
                report.frame(tick, run)?;
            }
        }
        assert!(!report.finish(&[], None)?);
        let scores: serde_json::Value =
            serde_json::from_slice(&fs::read(out.path().join("rest/scores.json"))?)?;
        let frame = &scores["frames"][0];
        assert!(frame["mask_reasons"].is_null(), "{frame}");
        assert_eq!(frame["regions"]["panel"]["pixels"].as_u64(), Some(8), "{frame}");
        Ok(())
    }

    /// An 8 × 6 frame with two log windows side by side, `chat` (x 0 to 4) and `info_box` (x 4 to 8). Each has its
    /// lines in its first three columns and its scroll bar in the last: the up button in the top row, the track in
    /// rows 1 to 4 and the down button in the bottom row.
    fn q1884_windows() -> (Vec<Window>, Vec<LogWindow>) {
        let windows = ["chat", "info_box"]
            .into_iter()
            .zip([0, 4])
            .map(|(name, x)| Window {
                name: name.into(),
                rect: [x, 0, x + 4, 6],
            })
            .collect();
        let logs = ["chat", "info_box"]
            .into_iter()
            .zip([0, 4])
            .map(|(name, x)| LogWindow {
                name: name.into(),
                lines: [x, 0, x + 3, 6],
                track: [x + 3, 1, x + 4, 5],
            })
            .collect();
        (windows, logs)
    }

    /// The pixel index of (`x`, `y`) in an 8-wide frame.
    fn q1884_pixel(x: usize, y: usize) -> usize {
        (y * 8 + x) * 4
    }

    /// The `LOG_SCROLL` masks added (rectangle and window) and whether each window region passed.
    type Q1884Scored = (Vec<([u32; 4], String)>, BTreeMap<String, bool>);

    /// Scores `run` against a black 8 × 6 frame with the checkpoint's `masks` and the log windows' `LOG_SCROLL`
    /// masks, without the UI layer (any compare mode); returns the masks added and each window region's result.
    fn q1884_score(
        run: &RgbaImage,
        masks: &[Rect],
        windows: &[Window],
        logs: &[LogWindow],
    ) -> Result<Q1884Scored> {
        let reference = q1769_black(8, 6);
        let scrolls: Vec<_> = log_scroll_masks([8, 6], masks, logs)
            .into_iter()
            .map(|(rect, name)| (rect.0, name.to_owned()))
            .collect();
        let mut all = masks.to_vec();
        all.extend(scrolls.iter().map(|&(rect, _)| Rect(rect)));
        let (_, regions) = score(&reference, run, None, &all, windows, None, &Tolerance::default())?;
        let passed = regions
            .into_iter()
            .filter(|(name, _)| windows.iter().any(|window| window.name == *name))
            .map(|(name, score)| (name, score.passed))
            .collect();
        Ok((scrolls, passed))
    }

    /// REF-032 (Q-1884): a checkpoint mask over a log window's lines masks that window's scroll track as
    /// `LOG_SCROLL`, so a difference only in the track passes; a difference in the up or down button still fails.
    #[test]
    fn q1884_masked_log_lines_mask_the_scroll_track() -> Result<()> {
        let (windows, logs) = q1884_windows();
        let logs = &logs[..1];
        let windows = &windows[..1];
        // An other-player mask over one of the chat's lines.
        let masks = [Rect([1, 2, 1, 1])];
        let mut run = q1769_black(8, 6);
        for y in 1..5 {
            run.rgba[q1884_pixel(3, y)] = 200;
        }
        let (scrolls, passed) = q1884_score(&run, &masks, windows, logs)?;
        assert_eq!(scrolls, [([3, 1, 1, 4], "chat".to_owned())]);
        assert!(passed["chat"]);
        // The up and down buttons stay scored.
        for y in [0, 5] {
            let mut run = run.clone();
            run.rgba[q1884_pixel(3, y)] = 200;
            let (_, passed) = q1884_score(&run, &masks, windows, logs)?;
            assert!(!passed["chat"], "button row {y}");
        }
        Ok(())
    }

    /// REF-032 (Q-1884): with no mask on a log window's lines its track is not masked, so a track difference fails,
    /// whether the checkpoint has no mask or one elsewhere in the frame.
    #[test]
    fn q1884_unmasked_log_lines_keep_the_track_scored() -> Result<()> {
        let (windows, logs) = q1884_windows();
        let (windows, logs) = (&windows[..1], &logs[..1]);
        let mut run = q1769_black(8, 6);
        run.rgba[q1884_pixel(3, 2)] = 200;
        // A mask on the up button or beside the window does not cover the lines.
        for masks in [vec![], vec![Rect([3, 0, 1, 1])], vec![Rect([4, 0, 4, 6])]] {
            let (scrolls, passed) = q1884_score(&run, &masks, windows, logs)?;
            assert_eq!(scrolls, [], "{masks:?}");
            assert!(!passed["chat"], "{masks:?}");
        }
        Ok(())
    }

    /// REF-032 (Q-1884): of two log windows, only the one whose lines a mask covers gets its track masked.
    #[test]
    fn q1884_only_the_window_with_masked_lines_gets_the_track_mask() -> Result<()> {
        let (windows, logs) = q1884_windows();
        let mut run = q1769_black(8, 6);
        for x in [3, 7] {
            run.rgba[q1884_pixel(x, 3)] = 200;
        }
        // The mask covers the information box's lines.
        let (scrolls, passed) = q1884_score(&run, &[Rect([5, 4, 1, 2])], &windows, &logs)?;
        assert_eq!(scrolls, [([7, 1, 1, 4], "info_box".to_owned())]);
        assert_eq!(
            passed,
            BTreeMap::from([("chat".to_owned(), false), ("info_box".to_owned(), true)])
        );
        Ok(())
    }

    /// REF-032 (Q-1884): the report adds the `LOG_SCROLL` mask in every compare mode, lists it in `mask_reasons`
    /// with its window and in the frame's masks, and scores the track when no checkpoint mask covers the lines.
    #[test]
    fn q1884_report_lists_log_scroll_masks() -> Result<()> {
        let windows = q1767_window();
        // A 4 × 2 frame: the lines in the first three columns, the track the last.
        let logs = [LogWindow {
            name: "panel".into(),
            lines: [0, 0, 3, 2],
            track: [3, 0, 4, 2],
        }];
        let mut image = q1767_black();
        image.rgba[7 * 4] = 200;
        let coverage = q1767_coverage([255; 8]);
        for start in ["", "compare = 'ui'\n"] {
            for (mask, listed) in [("[1, 1, 1, 1]", true), ("[3, 0, 1, 1]", false)] {
                // Q-1965: a capture that scores its log text keeps Q-1884's rule.
                let (folder, _) = q1771_session("log_text = 'scored'\n", start)?;
                fs::write(
                    folder.path().join("steps.toml"),
                    format!(
                        "[[mask]]\nrect = {mask}\nreason = 'other player'\n\
                         [[step]]\nt = 0.5\naction = 'mark'\nname = 'rest'\n"
                    ),
                )?;
                let recording = Recording::read(folder.path(), false)?;
                let out = tempfile::tempdir()?;
                let mut report = Report::new(&recording, out.path())?;
                for tick in 0..12 {
                    if report.observe("world", &windows, tick)? {
                        let run = Run {
                            image: &image,
                            categories: None,
                            ui_coverage: report.wants_ui_coverage().then_some(&coverage),
                            windows: &windows,
                            logs: &logs,
                            vary: &[],
                        };
                        report.frame(tick, run)?;
                    }
                }
                assert_eq!(report.finish(&[], None)?, listed, "{start:?} {mask}");
                let scores: serde_json::Value =
                    serde_json::from_slice(&fs::read(out.path().join("rest/scores.json"))?)?;
                let frame = &scores["frames"][0];
                let reasons: Vec<_> = frame["mask_reasons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|reason| reason["reason"] == LOG_SCROLL)
                    .collect();
                if listed {
                    assert_eq!(
                        reasons,
                        [
                            &serde_json::json!({"rect": [3, 0, 1, 2], "reason": "LOG_SCROLL", "window": "panel"})
                        ],
                        "{start:?} {frame}"
                    );
                    assert!(
                        frame["masks"]
                            .as_array()
                            .is_some_and(|masks| masks.contains(&serde_json::json!([3, 0, 1, 2]))),
                        "{frame}"
                    );
                } else {
                    assert!(reasons.is_empty(), "{start:?} {frame}");
                }
            }
        }
        Ok(())
    }

    /// REF-032 (Q-1965): without `log_text = "scored"` the report masks each log window's line area as `LOG_TEXT`
    /// and its scroll track as `LOG_SCROLL`, in every compare mode, so text and thumb differences pass; with it both
    /// are scored and the same frame fails.
    #[test]
    fn q1965_report_masks_log_text_unless_the_capture_scores_it() -> Result<()> {
        let windows = q1767_window();
        // A 4 × 2 frame: the lines in the first three columns, the track the last.
        let logs = [LogWindow {
            name: "panel".into(),
            lines: [0, 0, 3, 2],
            track: [3, 0, 4, 2],
        }];
        let mut image = q1767_black();
        // One differing pixel in the lines (column 1, row 0) and one in the track (column 3, row 1).
        image.rgba[4] = 200;
        image.rgba[7 * 4] = 200;
        let coverage = q1767_coverage([255; 8]);
        for start in ["", "compare = 'ui'\n"] {
            for (root, masked) in [("", true), ("log_text = 'scored'\n", false)] {
                let (folder, _) = q1771_session(root, start)?;
                let recording = Recording::read(folder.path(), false)?;
                let out = tempfile::tempdir()?;
                let mut report = Report::new(&recording, out.path())?;
                for tick in 0..12 {
                    if report.observe("world", &windows, tick)? {
                        let run = Run {
                            image: &image,
                            categories: None,
                            ui_coverage: report.wants_ui_coverage().then_some(&coverage),
                            windows: &windows,
                            logs: &logs,
                            vary: &[],
                        };
                        report.frame(tick, run)?;
                    }
                }
                assert_eq!(report.finish(&[], None)?, masked, "{start:?} {root:?}");
                let scores: serde_json::Value =
                    serde_json::from_slice(&fs::read(out.path().join("rest/scores.json"))?)?;
                let frame = &scores["frames"][0];
                let reasons: Vec<_> = frame["mask_reasons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|reason| reason["reason"] == LOG_TEXT || reason["reason"] == LOG_SCROLL)
                    .cloned()
                    .collect();
                let expected = if masked {
                    vec![
                        serde_json::json!({"rect": [0, 0, 3, 2], "reason": "LOG_TEXT", "window": "panel"}),
                        serde_json::json!({"rect": [3, 0, 1, 2], "reason": "LOG_SCROLL", "window": "panel"}),
                    ]
                } else {
                    Vec::new()
                };
                assert_eq!(reasons, expected, "{start:?} {root:?} {frame}");
            }
        }
        Ok(())
    }

    /// REF-004 (Q-1960): a session capture may name its client; the runner reads it, and the replay's manifest
    /// accepts it.
    #[test]
    fn ref_004_session_captures_may_name_their_client() -> Result<()> {
        q1771_session("client = 'client-1298'\n", "")?;
        Ok(())
    }

    /// A synthetic session at 20 frames per second with one still, `rest`, compared at tick 10 against a black
    /// 4 × 2 frame; `start` adds lines to `[session.start]`.
    fn q1767_session(start: &str) -> Result<(tempfile::TempDir, Recording)> {
        q1771_session("", start)
    }

    /// [`q1767_session`] with `root` keys at the top of its `capture.toml`.
    fn q1771_session(root: &str, start: &str) -> Result<(tempfile::TempDir, Recording)> {
        let folder = tempfile::tempdir()?;
        let dir = folder.path();
        fs::create_dir_all(dir.join("frames"))?;
        fs::write(
            dir.join("capture.toml"),
            format!(
                "{root}id = \"synthetic\"\nkind = \"session\"\n[session]\nrate = 20\nsteps = \"steps.toml\"\n\
                 video = \"frames/frame-%05d.png\"\n[session.start]\n{start}\
                 character = {{ race = 1, class = 1, level = 1, zone = 1, position = [5, 0, 5], heading = 0 }}\n"
            ),
        )?;
        fs::write(
            dir.join("checkpoints.csv"),
            "name,t,frame,kind,settle,draw_rate\nrest,0.5,10,still,0,20\n",
        )?;
        fs::write(
            dir.join("steps.toml"),
            "[[step]]\nt = 0.5\naction = 'mark'\nname = 'rest'\n",
        )?;
        fs::write(dir.join("frames.csv"), "file,t\nframes/frame-00010.png,0.5\n")?;
        image::RgbaImage::from_pixel(4, 2, image::Rgba([0, 0, 0, 255]))
            .save(dir.join("frames/frame-00010.png"))?;
        fs::write(dir.join("traffic.csv"), "t,direction,message,fields,bundled\n")?;
        let recording = Recording::read(dir, false)?;
        Ok((folder, recording))
    }

    /// Q-1767 (REF-034): a `compare = "ui"` session asks for the coverage pass only for the frames it compares,
    /// lists the see-through mask per window with its reason and pixel count, names `UI_MISSING` in the region,
    /// the checkpoint and the summary, and fails loudly without the coverage pass.
    #[test]
    fn q1767_ui_compare_reports_see_through_masks_and_ui_missing() -> Result<()> {
        let (_folder, recording) = q1767_session("compare = 'ui'\n")?;
        let windows = q1767_window();
        let image = q1767_black();
        let replay = |alpha: Option<[u8; 8]>| -> Result<(bool, tempfile::TempDir, Vec<u64>)> {
            let out = tempfile::tempdir()?;
            let mut report = Report::new(&recording, out.path())?;
            let coverage = alpha.map(q1767_coverage);
            let mut asked = vec![];
            for tick in 0..12 {
                if report.observe("world", &windows, tick)? {
                    if report.wants_ui_coverage() {
                        asked.push(tick);
                    }
                    let run = Run {
                        image: &image,
                        categories: None,
                        ui_coverage: coverage.as_ref(),
                        windows: &windows,
                        logs: &[],
                        vary: &[],
                    };
                    report.frame(tick, run)?;
                }
            }
            Ok((report.finish(&[], None)?, out, asked))
        };
        let read =
            |path: PathBuf| -> Result<serde_json::Value> { Ok(serde_json::from_slice(&fs::read(path)?)?) };

        // Six of eight opaque: the two see-through pixels are masked and listed; the checkpoint passes.
        let (passed, out, asked) = replay(Some([255, 255, 255, 255, 255, 255, 0, 0]))?;
        assert!(passed);
        assert_eq!(asked, [10]);
        let scores = read(out.path().join("rest/scores.json"))?;
        let frame = &scores["frames"][0];
        assert_eq!(
            frame["mask_reasons"],
            serde_json::json!([{
                "rect": [0, 0, 4, 2],
                "reason": "UI_SEE_THROUGH",
                "window": "panel",
                "pixels": 2
            }]),
            "{frame}"
        );
        assert_eq!(frame["regions"]["panel"]["pixels"].as_u64(), Some(6), "{frame}");
        assert!(out.path().join("rest/ui_coverage.png").is_file());

        // Three of eight opaque and the rest translucent: not missing, the checkpoint passes (Q-1769).
        let (passed, ..) = replay(Some([255, 255, 255, 128, 128, 128, 128, 128]))?;
        assert!(passed);

        // No coverage at all: UI_MISSING fails the checkpoint and shows in the summary.
        let (passed, out, _) = replay(Some([0; 8]))?;
        assert!(!passed);
        let scores = read(out.path().join("rest/scores.json"))?;
        assert_eq!(scores["status"], "failed", "{scores}");
        assert!(
            scores["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with(UI_MISSING)),
            "{scores}"
        );
        assert_eq!(
            scores["frames"][0]["regions"]["panel"]["failure"], UI_MISSING,
            "{scores}"
        );
        let summary = read(out.path().join("summary.json"))?;
        let largest = &summary["largest_differences"][0];
        assert_eq!(largest["region"], "panel", "{summary}");
        assert_eq!(largest["failure"], UI_MISSING, "{summary}");

        // Without the coverage pass the frame is not scored unmasked: the replay fails with the reason.
        let error = replay(None)
            .err()
            .ok_or("a ui frame without coverage must fail")?;
        assert!(error.to_string().contains("no UI coverage pass"), "{error}");
        Ok(())
    }

    /// Q-1769 (REF-034): a `compare = "ui"` report takes the windows each recorded frame shows from the recording's
    /// `recording.json`: a listed window the run does not have open fails the checkpoint as `UI_MISSING` with
    /// `open = false`; the run opening it passes. A frame the file does not list falls back to the run's windows.
    #[test]
    fn q1769_report_fails_a_recorded_window_the_run_does_not_open() -> Result<()> {
        let (folder, recording) = q1767_session("compare = 'ui'\n")?;
        let listed = |frame: &str| {
            serde_json::json!({
                "setup_notes": [],
                "windows": {
                    frame: [
                        { "name": "panel", "rect": [0, 0, 4, 2] },
                        { "name": "bag", "rect": [0, 0, 2, 1] },
                    ]
                }
            })
        };
        let image = q1767_black();
        let coverage = q1767_coverage([255; 8]);
        let replay = |windows: &[Window]| -> Result<(bool, serde_json::Value)> {
            let out = tempfile::tempdir()?;
            let mut report = Report::new(&recording, out.path())?;
            for tick in 0..12 {
                if report.observe("world", windows, tick)? {
                    let run = Run {
                        image: &image,
                        categories: None,
                        ui_coverage: Some(&coverage),
                        windows,
                        logs: &[],
                        vary: &[],
                    };
                    report.frame(tick, run)?;
                }
            }
            let passed = report.finish(&[], None)?;
            Ok((
                passed,
                serde_json::from_slice(&fs::read(out.path().join("rest/scores.json"))?)?,
            ))
        };
        let panel = q1767_window();
        let both = [
            panel[0].clone(),
            Window {
                name: "bag".into(),
                rect: [0, 0, 2, 1],
            },
        ];

        json(
            &folder.path().join("recording.json"),
            &listed("frames/frame-00010.png"),
        )?;
        let (passed, scores) = replay(&panel)?;
        assert!(!passed);
        let bag = &scores["frames"][0]["regions"]["bag"];
        assert_eq!(bag["failure"], UI_MISSING, "{scores}");
        assert_eq!(bag["open"], false, "{scores}");
        assert!(
            scores["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with(UI_MISSING)),
            "{scores}"
        );
        assert_eq!(scores["frames"][0]["regions"]["panel"]["open"], true, "{scores}");
        let (passed, scores) = replay(&both)?;
        assert!(passed, "{scores}");

        // A recording that does not list this frame: the run's windows stand in, and the panel alone passes.
        json(
            &folder.path().join("recording.json"),
            &listed("frames/frame-00011.png"),
        )?;
        let (passed, scores) = replay(&panel)?;
        assert!(passed, "{scores}");
        Ok(())
    }

    /// Q-1771 (REF-034): a `compare = "ui"` report takes the windows a frame shows from `capture.toml`'s `windows`
    /// when `recording.json` does not list the frame: a listed window the run does not have open fails as
    /// `UI_MISSING` with `open = false`, a listed window the run covers under 5% fails too, and a run window the
    /// list leaves out is not missing. `recording.json`'s list for a frame takes precedence; without either list the
    /// run's windows stand in.
    #[test]
    fn q1771_report_takes_the_capture_windows_where_recording_json_does_not_list_the_frame() -> Result<()> {
        let image = q1767_black();
        // The left half is covered; `bag` is the uncovered right half.
        let coverage = q1767_coverage([255, 255, 0, 0, 255, 255, 0, 0]);
        let replay = |recording: &Recording, windows: &[Window]| -> Result<(bool, serde_json::Value)> {
            let out = tempfile::tempdir()?;
            let mut report = Report::new(recording, out.path())?;
            for tick in 0..12 {
                if report.observe("world", windows, tick)? {
                    let run = Run {
                        image: &image,
                        categories: None,
                        ui_coverage: Some(&coverage),
                        windows,
                        logs: &[],
                        vary: &[],
                    };
                    report.frame(tick, run)?;
                }
            }
            let passed = report.finish(&[], None)?;
            Ok((
                passed,
                serde_json::from_slice(&fs::read(out.path().join("rest/scores.json"))?)?,
            ))
        };
        let panel = q1767_window();
        let both = [
            panel[0].clone(),
            Window {
                name: "bag".into(),
                rect: [2, 0, 4, 2],
            },
        ];

        // Listed and not open: UI_MISSING with `open = false` and no pixel shares.
        let (folder, recording) = q1771_session("windows = ['panel', 'bag']\n", "compare = 'ui'\n")?;
        let (passed, scores) = replay(&recording, &panel)?;
        assert!(!passed, "{scores}");
        let bag = &scores["frames"][0]["regions"]["bag"];
        assert_eq!(bag["failure"], UI_MISSING, "{scores}");
        assert_eq!(bag["open"], false, "{scores}");
        assert!(bag.get("covered").is_none(), "{scores}");
        assert_eq!(scores["frames"][0]["regions"]["panel"]["open"], true, "{scores}");
        // Listed and open but uncovered: the coverage test still fails it.
        let (passed, scores) = replay(&recording, &both)?;
        assert!(!passed, "{scores}");
        assert_eq!(
            scores["frames"][0]["regions"]["bag"]["failure"], UI_MISSING,
            "{scores}"
        );
        assert_eq!(scores["frames"][0]["regions"]["bag"]["open"], true, "{scores}");

        // recording.json lists this frame with the panel alone: its list wins, and the run's panel passes.
        let listed = |frame: &str| {
            serde_json::json!({
                "setup_notes": [],
                "windows": { frame: [{ "name": "panel", "rect": [0, 0, 4, 2] }] }
            })
        };
        json(
            &folder.path().join("recording.json"),
            &listed("frames/frame-00010.png"),
        )?;
        let (passed, scores) = replay(&recording, &panel)?;
        assert!(passed, "{scores}");
        // recording.json lists another frame only: the capture list applies to this one.
        json(
            &folder.path().join("recording.json"),
            &listed("frames/frame-00011.png"),
        )?;
        let (passed, scores) = replay(&recording, &panel)?;
        assert!(!passed, "{scores}");
        assert_eq!(scores["frames"][0]["regions"]["bag"]["open"], false, "{scores}");

        // The capture lists the panel alone: the run's uncovered bag is not missing.
        let (_folder, recording) = q1771_session("windows = ['panel']\n", "compare = 'ui'\n")?;
        let (passed, scores) = replay(&recording, &both)?;
        assert!(passed, "{scores}");
        assert!(
            scores["frames"][0]["regions"]["bag"].get("failure").is_none(),
            "{scores}"
        );
        // Without a list the run's windows stand in, so its uncovered bag is missing.
        let (_folder, recording) = q1771_session("", "compare = 'ui'\n")?;
        let (passed, scores) = replay(&recording, &both)?;
        assert!(!passed, "{scores}");
        assert_eq!(
            scores["frames"][0]["regions"]["bag"]["failure"], UI_MISSING,
            "{scores}"
        );

        // An empty name is refused when the recording is read.
        let error = q1771_session("windows = ['panel', '']\n", "compare = 'ui'\n")
            .err()
            .ok_or("an empty window name must be refused")?;
        assert!(error.to_string().contains("windows"), "{error}");
        Ok(())
    }
}
