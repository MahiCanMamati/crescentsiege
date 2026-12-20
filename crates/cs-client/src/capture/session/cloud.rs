//! Q-2037 (REF-033, REF-035): the capture's `[[cloud_phase]]` pins, which draw the sky's clouds at a checkpoint's
//! compared frame with the offsets of a fitted time of scroll, and the developer cloud phase fit that finds that time.
//!
//! The clouds' offsets oₖ grow by `cloud_scroll`[k] × the time the sky has ticked (ENV-043), which differs between
//! recordings by load times. A pin of `seconds` draws them at oₖ = `cloud_scroll`[k] × `seconds`, each component
//! reduced by 10 while above 10, whatever the sky's own accumulator holds.

use std::{fmt::Write as _, path::Path};

use cs_engine::{
    assets::Result,
    capture::{
        images,
        model::{CloudPhase, unknown_cloud_phase},
    },
};
use cs_render::RgbaImage;

use super::{
    super::render::{Renderer, ReportPasses},
    fit::{self, Fit, Region},
    live::Live,
    model::Recording,
};

/// The pixels added on each side of the region the clouds' draws cover.
const PAD: u32 = 4;
/// The most decimal places a `cloud_scroll` component is read as an exact decimal with.
const PLACES: u32 = 6;
/// The most candidates one fit draws.
const MAX_CANDIDATES: usize = 1_000_000;
/// The candidates drawn first to find the region the clouds' draws cover.
const SAMPLES: usize = 16;

/// One `[[cloud_phase]]` entry as the replay holds it: its checkpoint, its seconds, and whether the frame the report
/// compares for it has been drawn.
#[derive(Clone, Debug, PartialEq)]
struct Pin {
    checkpoint: String,
    seconds: f64,
    shown: bool,
}

/// Q-2037: the capture's `[[cloud_phase]]` pins.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct CloudPins {
    pins: Vec<Pin>,
}

impl CloudPins {
    pub fn of(recording: &Recording) -> Self {
        Self {
            pins: recording
                .manifest
                .cloud_phase
                .iter()
                .map(|entry| Pin {
                    checkpoint: entry.checkpoint.clone(),
                    seconds: entry.seconds,
                    shown: false,
                })
                .collect(),
        }
    }

    /// The pins (checkpoint, seconds) whose checkpoint `compared` says the report compares in the frame about to be
    /// drawn, each once: the first frame compared for it. Later frames of the checkpoint (a motion range) scroll on
    /// from the pinned offsets.
    pub fn due(&mut self, compared: impl Fn(&str) -> bool) -> Vec<(String, f64)> {
        self.pins
            .iter_mut()
            .filter(|pin| !pin.shown && compared(&pin.checkpoint))
            .map(|pin| {
                pin.shown = true;
                (pin.checkpoint.clone(), pin.seconds)
            })
            .collect()
    }

    /// The pin of `checkpoint`'s seconds, if any.
    pub fn seconds(&self, checkpoint: &str) -> Option<f64> {
        self.pins
            .iter()
            .find(|pin| pin.checkpoint == checkpoint)
            .map(|pin| pin.seconds)
    }
}

/// The time after which the clouds' pattern repeats, and how it was found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::capture) enum Period {
    /// The smallest s > 0 at which every `cloud_scroll` component × s is a whole number of UV units: each component
    /// read as an exact decimal of at most [`PLACES`] places, so the period is at most 10^[`PLACES`] s.
    Whole(f64),
    /// ENV-043's wrap period, 10 / the smallest nonzero component's magnitude: a component is not such a decimal.
    Wrap(f64),
    /// Every component is 0: the clouds do not scroll.
    Still,
}

impl Period {
    /// The period in seconds; 0 for clouds that do not scroll.
    pub fn seconds(self) -> f64 {
        match self {
            Self::Whole(seconds) | Self::Wrap(seconds) => seconds,
            Self::Still => 0.0,
        }
    }

    /// The output's statement of the period.
    pub fn describe(self) -> String {
        match self {
            Self::Whole(seconds) => format!(
                "period: {seconds} s, the smallest time after which every cloud_scroll component × the time is a \
                 whole number of UV units (texture coordinates repeat every UV unit)"
            ),
            Self::Wrap(seconds) => format!(
                "period: {seconds} s, ENV-043's wrap period (10 / the smallest nonzero cloud_scroll component): a \
                 component is not an exact decimal of at most {PLACES} places"
            ),
            Self::Still => "period: none, every cloud_scroll component is 0: the clouds do not scroll".into(),
        }
    }
}

/// A component's magnitude as a reduced fraction (numerator, denominator), read from the shortest decimal that gives
/// back its value; `None` for a value with more than [`PLACES`] decimal places or not finite.
fn decimal(rate: f32) -> Option<(u128, u128)> {
    if !rate.is_finite() {
        return None;
    }
    let text = rate.abs().to_string();
    let (whole, places) = text.split_once('.').unwrap_or((&text, ""));
    if places.len() > PLACES as usize || !whole.bytes().chain(places.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let denominator = 10_u128.pow(places.len() as u32);
    let numerator = format!("{whole}{places}").parse::<u128>().ok()?;
    let divisor = gcd(numerator, denominator);
    Some((numerator / divisor, denominator / divisor))
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Q-2037: the time after which clouds scrolling at `scroll` (UV units per second) show the same pattern again. The
/// texture coordinates repeat every UV unit, so the pattern repeats after the smallest s > 0 at which every component
/// × s is whole: with each nonzero component |pₖ/qₖ| in lowest terms, s = lcm(qₖ) / gcd(pₖ).
pub(in crate::capture) fn period(scroll: [[f32; 2]; 2]) -> Period {
    let rates: Vec<f32> = scroll.into_iter().flatten().filter(|rate| *rate != 0.0).collect();
    let Some(smallest) = rates.iter().map(|rate| f64::from(rate.abs())).reduce(f64::min) else {
        return Period::Still;
    };
    let wrap = Period::Wrap(10.0 / smallest);
    let mut numerators = 0_u128;
    let mut denominators = 1_u128;
    for rate in &rates {
        let Some((numerator, denominator)) = decimal(*rate) else {
            return wrap;
        };
        numerators = gcd(numerators, numerator);
        let Some(lcm) = (denominators / gcd(denominators, denominator)).checked_mul(denominator) else {
            return wrap;
        };
        denominators = lcm;
    }
    if numerators == 0 {
        return wrap;
    }
    Period::Whole(denominators as f64 / numerators as f64)
}

/// The times tried: 0, `step`, 2 × `step`, … below `period` (one candidate, 0, for clouds that do not scroll).
pub(in crate::capture) fn candidates(period: Period, step: f64) -> std::result::Result<Vec<f64>, String> {
    if !step.is_finite() || step <= 0.0 {
        return Err(format!("the cloud phase fit needs a positive step, not {step}"));
    }
    let count = match period {
        Period::Still => 1.0,
        // A period that is a whole number of steps holds that many; float error is not a step.
        _ => (period.seconds() / step * (1.0 - 1e-12)).ceil().max(1.0),
    };
    if count > MAX_CANDIDATES as f64 {
        return Err(format!(
            "the cloud phase fit's {} s period holds {count} steps of {step} s, more than {MAX_CANDIDATES}: give a \
             larger --fit-step",
            period.seconds()
        ));
    }
    Ok((0..count as usize).map(|index| index as f64 * step).collect())
}

/// Whether candidates `a` and `b` of `count`, around the period, are the same or next to each other.
fn neighbours(a: usize, b: usize, count: usize) -> bool {
    let distance = a.abs_diff(b);
    distance.min(count.saturating_sub(distance)) <= 1
}

/// What the fit ranks: the best candidate, the second best, and the best that is not the best's neighbour, each as
/// (index, score). The lowest scores, the earlier candidate first on a tie.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::capture) struct CloudRanking {
    pub best: (usize, f64),
    pub second: Option<(usize, f64)>,
    pub apart: Option<(usize, f64)>,
}

impl CloudRanking {
    pub fn of(scores: &[f64]) -> Option<Self> {
        let mut sorted: Vec<(usize, f64)> = scores.iter().copied().enumerate().collect();
        sorted.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let best = *sorted.first()?;
        Some(Self {
            best,
            second: sorted.get(1).copied(),
            apart: sorted
                .iter()
                .copied()
                .find(|(index, _)| !neighbours(*index, best.0, scores.len())),
        })
    }

    /// The output's final line, with times from `seconds` printed to `places` decimals: the best, the second best and
    /// its margin (as the facing fit gives it), and the best that is not a neighbour of the best and its margin.
    pub fn line(self, seconds: &[f64], places: usize) -> String {
        let at = |index: usize| seconds.get(index).copied().unwrap_or(f64::NAN);
        let (index, score) = self.best;
        let mut line = format!("best: {:.places$} s score {score:.4}", at(index));
        if let Some((index, second)) = self.second {
            let _ = write!(
                line,
                " second: {:.places$} s score {second:.4} margin {:.4}",
                at(index),
                second - score
            );
        }
        match self.apart {
            Some((index, apart)) => {
                let _ = write!(
                    line,
                    " not a neighbour: {:.places$} s score {apart:.4} margin {:.4}",
                    at(index),
                    apart - score
                );
            }
            None => line.push_str(" not a neighbour: none"),
        }
        line
    }
}

/// The decimal places that print every multiple of `step` (at least 2, at most 9); the preview phase fit's too.
pub(super) fn places(step: f64) -> usize {
    (2..=9)
        .find(|places| {
            let scale = 10_f64.powi(*places as i32);
            ((step * scale).round() / scale - step).abs() <= step * 1e-9
        })
        .unwrap_or(9)
}

/// What [`sweep`] found: the region scored, each candidate's score, the best draw, and whether the frame drawn again
/// at the sky's own offsets afterwards is the frame first drawn.
struct Sweep {
    region: Region,
    scores: Vec<f64>,
    best: RgbaImage,
    repeatable: bool,
}

/// Draws the compared frame with `draw` (which draws it as it stands, the front's state and clocks unchanged), with
/// the drawn sky's clouds at each time of `seconds`, and scores each draw against `reference` over the region the
/// clouds' draws cover (every pixel at which one of [`SAMPLES`] candidates spread over `seconds` draws differently from
/// the first, padded by [`PAD`] pixels). Only the clouds' offsets change between draws; the sky gets its own offsets
/// back afterwards. `None` when no sampled candidate draws the frame differently.
fn sweep(
    renderer: &mut Renderer,
    draw: &mut dyn FnMut(&mut Renderer) -> Result<RgbaImage>,
    reference: &RgbaImage,
    seconds: &[f64],
) -> Result<Option<Sweep>> {
    let own = renderer
        .scene
        .session_sky()
        .map(cs_engine::scene::WorldScene::cloud_offsets)
        .ok_or("the cloud phase fit's checkpoint draws no sky")?;
    let mut draw = |renderer: &mut Renderer, phase: Option<f64>| -> Result<RgbaImage> {
        let set = match phase {
            Some(phase) => renderer.scene.session_cloud_phase(phase).is_some(),
            None => renderer.scene.session_sky_cloud_offsets(own),
        };
        if !set {
            return Err("the cloud phase fit's checkpoint no longer draws a sky".into());
        }
        draw(renderer)
    };
    let first = draw(renderer, None)?;
    let samples = seconds.len().min(SAMPLES);
    let mut region = None;
    let mut base = None::<RgbaImage>;
    let spread = (0..samples).filter_map(|sample| seconds.get(sample * seconds.len() / samples));
    for phase in spread {
        let image = draw(renderer, Some(*phase))?;
        match &base {
            Some(base) => region = Region::grow(region, base, &image),
            None => base = Some(image),
        }
    }
    let Some(region) = region.map(|region| region.padded(PAD, first.width, first.height)) else {
        draw(renderer, None)?;
        return Ok(None);
    };
    let mut scores = Vec::with_capacity(seconds.len());
    let mut best = None::<(f64, RgbaImage)>;
    for phase in seconds {
        let image = draw(renderer, Some(*phase))?;
        let scored = fit::score(&image, reference, region)?;
        scores.push(scored);
        if best.as_ref().is_none_or(|(best, _)| scored < *best) {
            best = Some((scored, image));
        }
    }
    let again = draw(renderer, None)?;
    let (_, best) = best.ok_or("no cloud phase was drawn")?;
    Ok(Some(Sweep {
        region,
        scores,
        best,
        repeatable: again.rgba == first.rgba,
    }))
}

/// The compared frame a cloud phase fit runs on.
pub(in crate::capture) struct FitFrame<'a> {
    /// The checkpoint's name: a session checkpoint, or the stem of a front capture's compared image.
    pub checkpoint: &'a str,
    /// The frame's time on the replay's clock, in seconds, as printed.
    pub time: f64,
    /// The recorded frame.
    pub frame: &'a Path,
    /// The `[[cloud_phase]]` seconds the frame was drawn with, if the capture pins it.
    pub pinned: Option<f64>,
    /// `--fit-step` in seconds, if given.
    pub step: Option<f64>,
    /// The folder the best render and the crop are written to.
    pub out: &'a Path,
}

/// Runs the cloud phase fit on the compared frame `at` describes, which `draw` draws as it stands: draws the clouds at
/// 0, the step, twice the step, … over one period of the pattern ([`period`]), prints each time's score and the best,
/// and writes the best draw and the crop.
pub(in crate::capture) fn fit_frame(
    renderer: &mut Renderer,
    draw: &mut dyn FnMut(&mut Renderer) -> Result<RgbaImage>,
    at: &FitFrame<'_>,
) -> Result<()> {
    let FitFrame {
        checkpoint,
        time,
        frame,
        pinned,
        step,
        out,
    } = *at;
    let sky = renderer
        .scene
        .session_sky()
        .ok_or_else(|| format!("checkpoint {checkpoint:?} ({time} s) draws no sky to fit"))?;
    let ((scroll, scroll_step), drawn) = (sky.cloud_scroll(), sky.cloud_offsets());
    let (step, step_source) = match step {
        Some(step) => (step, "--fit-step"),
        // The f32 step as the decimal it was written as, so the times tried are its whole multiples.
        None => (
            scroll_step.to_string().parse().unwrap_or(f64::from(scroll_step)),
            "the sky's cloud_scroll_step",
        ),
    };
    let period = period(scroll);
    let seconds = candidates(period, step)?;
    let places = places(step);
    let (reference, _) = images::read_png(frame)
        .map_err(|error| format!("could not read the recorded frame {}: {error}", frame.display()))?;
    let Sweep {
        region,
        scores,
        best,
        repeatable,
    } = sweep(renderer, draw, &reference, &seconds)?.ok_or_else(|| {
        format!("checkpoint {checkpoint:?} ({time} s): no cloud phase draws the frame differently (no cloud in view)")
    })?;
    let ranking = CloudRanking::of(&scores).ok_or("no cloud phase was scored")?;
    let best_file = out.join("fit-cloud-phase-best.png");
    let crop_file = out.join("fit-cloud-phase-crop.png");
    images::write_png(&best_file, &best)?;
    images::write_png(&crop_file, &fit::side_by_side(&reference, &best, region))?;
    let pinned = match pinned {
        Some(seconds) => format!("the capture's `[[cloud_phase]]` of {seconds} s"),
        None => "no `[[cloud_phase]]` entry: its own scroll".into(),
    };
    println!(
        "cloud phase fit (Q-2037): checkpoint {checkpoint:?} at {time} s, recorded frame {}; the replay drew the \
         clouds at offsets {drawn:?} ({pinned})",
        frame.display()
    );
    println!(
        "cloud_scroll {scroll:?} UV units per second; offsets oₖ = cloud_scroll[k] × seconds, each component reduced \
         by 10 while above 10 (ENV-043), as `[[cloud_phase]]` uses"
    );
    println!("{}", period.describe());
    println!(
        "step: {step} s ({step_source}); {} candidates from 0 s",
        seconds.len()
    );
    println!(
        "region: x {} to {}, y {} to {} ({} × {} px): the pixels any of {} phases spread over the period draws \
         differently, padded by {PAD} px; score: mean absolute difference per RGB channel (0 to 255) over the region, \
         lower is better",
        region.x,
        region.x + region.width - 1,
        region.y,
        region.y + region.height - 1,
        region.width,
        region.height,
        seconds.len().min(SAMPLES)
    );
    if !repeatable {
        println!(
            "note: the frame drawn again at the sky's own offsets is not its first draw: scores carry noise"
        );
    }
    println!("seconds score");
    for (phase, scored) in seconds.iter().zip(&scores) {
        println!("{phase:.places$} {scored:.4}");
    }
    println!("best render: {}", best_file.display());
    println!("crop (recording | best): {}", crop_file.display());
    println!("{}", ranking.line(&seconds, places));
    Ok(())
}

/// Runs the cloud phase fit `fit` on the session frame `live` stands at, drawn at `time` and compared with the
/// recorded `frame`: the frame the checkpoint's pin, if any, draws its clouds in ([`fit_frame`]).
pub(super) fn run_fit(live: &mut Live<'_>, fit: &Fit, time: f64, frame: &Path) -> Result<()> {
    let at = FitFrame {
        checkpoint: &fit.checkpoint,
        time,
        frame,
        pinned: live.cloud_pins().seconds(&fit.checkpoint),
        step: fit.request().phase_step,
        out: fit.out(),
    };
    let front = &mut live.front;
    let mut draw = |renderer: &mut Renderer| -> Result<RgbaImage> {
        Ok(renderer
            .frame_with_categories(front, None, time, time, false, ReportPasses::default())?
            .image)
    };
    fit_frame(&mut live.renderer, &mut draw, &at)
}

/// Q-2037: the stem of a compared image's file, its checkpoint name in a front capture (`image` for `image.png`,
/// `frame-0036` for `frames/frame-0036.png`), as a setup capture names its checkpoints by its images' marks.
pub(in crate::capture) fn frame_name(file: &str) -> &str {
    Path::new(file)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(file)
}

/// Q-2037: a front capture's `[[cloud_phase]]` entries against its compared images `files`, in order: the pinned
/// seconds of each image ([`frame_name`] names it), or the error naming the first entry that names no image.
pub(in crate::capture) fn front_pins(
    entries: &[CloudPhase],
    files: &[&str],
) -> std::result::Result<Vec<Option<f64>>, String> {
    let names: Vec<&str> = files.iter().map(|file| frame_name(file)).collect();
    unknown_cloud_phase(entries, |name| names.contains(&name)).map_err(|error| {
        format!(
            "{error}: a front capture's checkpoints are its compared images, by file stem ({})",
            names.join(", ")
        )
    })?;
    Ok(names
        .iter()
        .map(|name| {
            entries
                .iter()
                .find(|entry| entry.checkpoint == *name)
                .map(|entry| entry.seconds)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use cs_world::environment::cloud_phase_offsets;

    use super::*;

    const DEFAULTS: [[f32; 2]; 2] = [[0.005, 0.015], [0.015, 0.025]];

    /// Q-2037: the cloud pattern repeats after the smallest time at which every `cloud_scroll` component × the time is
    /// whole: 200 s for the default rates; a component that is no short decimal falls back to ENV-043's wrap period;
    /// clouds that do not scroll have none.
    #[test]
    fn q2037_cloud_period_is_the_smallest_whole_uv_time() {
        assert_eq!(period(DEFAULTS), Period::Whole(200.0));
        // 1/40 and 1/16 (UV set 1, v: 0.0625): lcm(40, 16) / gcd(1, 1) = 80; zeros do not count; signs do not.
        assert_eq!(period([[0.025, 0.0], [-0.0625, 0.0]]), Period::Whole(80.0));
        // 3/200 and 9/200: lcm(200, 200) / gcd(3, 9) = 200 / 3.
        assert_eq!(period([[0.015, 0.045], [0.0, 0.0]]), Period::Whole(200.0 / 3.0));
        assert_eq!(period([[0.5, 2.0], [1.0, 0.25]]), Period::Whole(4.0));
        // Seven decimal places: not an exact decimal here; the wrap period, 10 / the smallest magnitude.
        let fine = 0.001_234_5_f32;
        assert_eq!(
            period([[fine, 0.01], [0.0, 0.0]]),
            Period::Wrap(10.0 / f64::from(fine))
        );
        // Six places at most: 7 and 11 millionths repeat after 10^6 s.
        assert_eq!(
            period([[0.000_007, 0.000_011], [0.0, 0.0]]),
            Period::Whole(1_000_000.0)
        );
        assert_eq!(period([[0.0; 2]; 2]), Period::Still);
        assert_eq!(Period::Still.seconds(), 0.0);
        // Every component × the period is whole, so the period's offsets draw what 0 s draws (mod 1 UV).
        for scroll in [
            DEFAULTS,
            [[0.025, 0.0], [0.0625, 0.0]],
            [[0.015, 0.045], [0.0, 0.0]],
        ] {
            let seconds = period(scroll).seconds();
            for (offset, rate) in cloud_phase_offsets(scroll, seconds)
                .into_iter()
                .flatten()
                .zip(scroll.into_iter().flatten())
            {
                assert!((offset - offset.round()).abs() < 1e-5, "{scroll:?}: {offset}");
                assert!(
                    rate == 0.0
                        || (f64::from(rate) * seconds - (f64::from(rate) * seconds).round()).abs() < 1e-5
                );
            }
        }
    }

    /// Q-2037: the fit tries 0, the step, twice the step, … below the period: 4000 times for the default rates at
    /// `cloud_scroll_step` 0.05 s; a step that does not divide the period still covers it.
    #[test]
    fn q2037_cloud_fit_candidates_cover_one_period_in_steps() {
        let all = candidates(Period::Whole(200.0), 0.05).unwrap();
        assert_eq!(all.len(), 4000);
        assert_eq!(all[0], 0.0);
        assert!((all[1] - 0.05).abs() < 1e-12);
        assert!((all[3999] - 199.95).abs() < 1e-9);
        let all = candidates(Period::Whole(1.0), 0.3).unwrap();
        assert_eq!(all.len(), 4);
        assert!((all[3] - 0.9).abs() < 1e-12);
        assert_eq!(candidates(Period::Still, 0.05).unwrap(), [0.0]);
        assert_eq!(candidates(Period::Wrap(2000.0), 1.0).unwrap().len(), 2000);
        assert!(candidates(Period::Whole(200.0), 0.0).is_err());
        assert!(candidates(Period::Whole(200.0), f64::NAN).is_err());
        assert!(candidates(Period::Whole(1.0e6), 1.0e-3).is_err());
    }

    /// Q-2037: the best is the lowest score, the second the next, and the margin that counts is to the best candidate
    /// that is not the best's neighbour, around the period (the last candidate is the first's neighbour).
    #[test]
    fn q2037_cloud_ranking_gives_the_margin_to_the_best_non_neighbour() {
        let scores = [5.0, 1.2, 1.0, 1.1, 4.0, 2.0, 6.0, 1.5];
        let ranking = CloudRanking::of(&scores).unwrap();
        assert_eq!(ranking.best, (2, 1.0));
        assert_eq!(ranking.second, Some((3, 1.1)));
        assert_eq!(ranking.apart, Some((7, 1.5)));
        let seconds: Vec<f64> = (0..8).map(|index| f64::from(index) * 0.05).collect();
        assert_eq!(
            ranking.line(&seconds, 2),
            "best: 0.10 s score 1.0000 second: 0.15 s score 1.1000 margin 0.1000 not a neighbour: 0.35 s score \
             1.5000 margin 0.5000"
        );
        // Around the period: candidate 7 is candidate 0's neighbour.
        let ranking = CloudRanking::of(&[1.0, 3.0, 2.5, 2.0, 1.1]).unwrap();
        assert_eq!(ranking.apart, Some((3, 2.0)));
        let ranking = CloudRanking::of(&[1.0, 2.0, 3.0]).unwrap();
        assert_eq!(ranking.apart, None);
        assert!(
            ranking
                .line(&[0.0, 1.0, 2.0], 2)
                .ends_with(" not a neighbour: none")
        );
        assert_eq!(CloudRanking::of(&[]), None);
        assert_eq!(places(0.05), 2);
        assert_eq!(places(0.125), 3);
        assert_eq!(places(1.0), 2);
    }

    /// Q-2037: each pin is due once, at the first frame the report compares for its checkpoint.
    #[test]
    fn q2037_cloud_pins_are_due_once_at_their_checkpoints_compared_frame() {
        let mut pins = CloudPins {
            pins: vec![
                Pin {
                    checkpoint: "select".into(),
                    seconds: 12.35,
                    shown: false,
                },
                Pin {
                    checkpoint: "create".into(),
                    seconds: 0.0,
                    shown: false,
                },
            ],
        };
        assert!(pins.due(|_| false).is_empty());
        assert_eq!(pins.due(|name| name == "select"), [("select".to_owned(), 12.35)]);
        assert!(pins.due(|name| name == "select").is_empty());
        assert_eq!(pins.due(|_| true), [("create".to_owned(), 0.0)]);
        assert!(pins.due(|_| true).is_empty());
        assert_eq!(pins.seconds("select"), Some(12.35));
        assert_eq!(pins.seconds("other"), None);
    }
}
