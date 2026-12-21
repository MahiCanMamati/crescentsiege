//! Q-2071 (REF-030 `[session.start]`, REF-035): the start's `object_effect_time`, every object effect's time (WRN-052)
//! at the session's t = 0, and the developer object effect time fit that measures it.
//!
//! An object effect runs from its zone's load, so its time at t = 0 grows with however long the setup ran. With
//! `object_effect_time = s` the replay builds every object effect loaded at t = 0 again from its start and runs it
//! s seconds then, whatever `objects.effect_clock` says; from there the replay's frames run it as the game does. The
//! fit draws a checkpoint's frame with the effects as each candidate s would leave them there.

use std::{collections::BTreeMap, path::Path};

use cs_engine::{assets::Result, capture::images};
use cs_render::RgbaImage;

use super::{
    super::render::ReportPasses,
    cloud::{CloudRanking, places},
    fit::{self, Fit, Region},
    live::Live,
    preview_phase::Spread,
    start::Start,
};

/// The span of times tried, in seconds, without `--fit-span`.
pub(in crate::capture) const DEFAULT_SPAN: f64 = 60.0;
/// The most candidates one fit draws.
const MAX_CANDIDATES: usize = 100_000;
/// The candidates drawn first to find the region the effects' draws cover.
const SAMPLES: usize = 16;
/// The pixels added on each side of the region the effects' draws cover.
const PAD: u32 = 4;

/// Q-2071: the start's `object_effect_time`, set once at the session's t = 0, and the clocks of the object effects
/// running just after that moment, which the fit measures from.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct StartEffects {
    /// The start's `object_effect_time`, until the replay has set it.
    time: Option<f32>,
    /// The start's `object_effect_time`, as stated.
    stated: Option<f32>,
    /// Each object effect running just after t = 0 (by its object's index) and its clock then; `None` until then.
    clocks: Option<Vec<(usize, f32)>>,
}

impl StartEffects {
    /// The start's `object_effect_time`; none for a run without a recording (the smoke run).
    pub fn of(start: Option<&Start>) -> Self {
        let time = start.and_then(|start| start.object_effect_time);
        Self {
            time,
            stated: time,
            clocks: None,
        }
    }

    /// The start's `object_effect_time`, as stated.
    pub fn stated(&self) -> Option<f32> {
        self.stated
    }

    /// The object effects running just after t = 0 and their clocks then; `None` before t = 0's fix.
    pub fn clocks(&self) -> Option<&[(usize, f32)]> {
        self.clocks.as_deref()
    }

    /// Run on each tick the replay is in the world with its setup done, after the tick's world update and before its
    /// frame is drawn, as `cloud_offset` is set. On the first one with a zone entered (its t = 0), `set` sets the
    /// start's time, if any, on every object effect running (each built again and run that time) and gives their
    /// clocks after; it gives `None`, setting nothing, while no zone is entered, which leaves the fix for a later tick.
    /// Later ticks change nothing, so object effects that load after t = 0 (another zone) start at 0.
    pub fn fix(&mut self, set: impl FnOnce(Option<f32>) -> Result<Option<Vec<(usize, f32)>>>) -> Result<()> {
        if self.clocks.is_some() {
            return Ok(());
        }
        if let Some(clocks) = set(self.time)? {
            self.time = None;
            self.clocks = Some(clocks);
        }
        Ok(())
    }
}

/// Q-2071: the times tried: 0, `step`, 2 × `step`, … up to `span` (`span` itself when it is a whole number of steps).
pub(in crate::capture) fn candidates(span: f64, step: f64) -> std::result::Result<Vec<f64>, String> {
    if !step.is_finite() || step <= 0.0 {
        return Err(format!(
            "the object effect time fit needs a positive step, not {step}"
        ));
    }
    if !span.is_finite() || span <= 0.0 {
        return Err(format!(
            "the object effect time fit needs a positive span, not {span}"
        ));
    }
    // A span that is a whole number of steps holds that many after 0; float error is not a step.
    let count = (span / step * (1.0 + 1e-12)).floor() + 1.0;
    if count > MAX_CANDIDATES as f64 {
        return Err(format!(
            "the object effect time fit's {span} s span holds {count} steps of {step} s, more than {MAX_CANDIDATES}: \
             give a larger --fit-step or a smaller --fit-span"
        ));
    }
    Ok((0..count as usize).map(|index| index as f64 * step).collect())
}

/// Q-2071: what the fit ranks, as the cloud phase fit's [`CloudRanking`], over a span that does not wrap: the best
/// that is not the best's neighbour is the best more than one candidate from it.
pub(in crate::capture) fn ranking(scores: &[f64]) -> Option<CloudRanking> {
    let mut sorted: Vec<(usize, f64)> = scores.iter().copied().enumerate().collect();
    sorted.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    let best = *sorted.first()?;
    Some(CloudRanking {
        best,
        second: sorted.get(1).copied(),
        apart: sorted
            .iter()
            .copied()
            .find(|(index, _)| index.abs_diff(best.0) > 1),
    })
}

/// Q-2071: how long each object effect running at t = 0 (`at_start`, by object index, with its clock just after t =
/// 0) has run since, from its clock `now`: the time it runs past a candidate's start time to the checkpoint. An effect
/// no longer running is left out. Also how many of `now`'s effects started after t = 0, which the fit leaves alone.
pub(in crate::capture) fn run_since_start(
    at_start: &[(usize, f32)],
    now: &[(usize, f32)],
) -> (BTreeMap<usize, f32>, usize) {
    let start: BTreeMap<usize, f32> = at_start.iter().copied().collect();
    let mut later = 0;
    let mut since = BTreeMap::new();
    for &(index, clock) in now {
        match start.get(&index) {
            Some(&then) => {
                since.insert(index, (clock - then).max(0.0));
            }
            None => later += 1,
        }
    }
    (since, later)
}

/// What [`sweep`] found: the region scored, each candidate's score, the best draw, and whether the frame drawn again
/// at the first candidate afterwards is that candidate's first draw.
struct Sweep {
    region: Region,
    scores: Vec<f64>,
    best: RgbaImage,
    repeatable: bool,
}

/// How [`sweep`] sets the object effects: as a candidate's start time leaves them at the checkpoint (`Restart`), or
/// the given seconds further on (`Advance`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Set {
    Restart(f64),
    Advance(f64),
}

/// Draws the compared frame with `draw_at` (which sets the object effects as [`Set`] says, then draws the frame as it
/// stands, the front's state and clocks unchanged) at each time of `seconds`, and scores each draw against `reference`
/// over the region the effects' draws cover (every pixel at which one of [`SAMPLES`] candidates spread over `seconds`
/// draws differently from the first, padded by [`PAD`] pixels). Each sampled candidate is set from its start; the
/// sweep sets the first and then runs the effects on by each step. `None` when no sampled candidate draws the frame
/// differently.
fn sweep(
    draw_at: &mut dyn FnMut(Set) -> Result<RgbaImage>,
    reference: &RgbaImage,
    seconds: &[f64],
) -> Result<Option<Sweep>> {
    let samples = seconds.len().min(SAMPLES);
    let mut region = None;
    let mut base = None::<RgbaImage>;
    let spread = (0..samples).filter_map(|sample| seconds.get(sample * seconds.len() / samples));
    for time in spread {
        let image = draw_at(Set::Restart(*time))?;
        match &base {
            Some(base) => region = Region::grow(region, base, &image),
            None => base = Some(image),
        }
    }
    let Some(base) = base else {
        return Ok(None);
    };
    let Some(region) = region.map(|region| region.padded(PAD, base.width, base.height)) else {
        return Ok(None);
    };
    let mut scores = Vec::with_capacity(seconds.len());
    let mut best = None::<(f64, RgbaImage)>;
    let mut first = None::<RgbaImage>;
    let mut previous = None::<f64>;
    for &time in seconds {
        let set = match previous {
            Some(previous) => Set::Advance(time - previous),
            None => Set::Restart(time),
        };
        previous = Some(time);
        let image = draw_at(set)?;
        let scored = fit::score(&image, reference, region)?;
        scores.push(scored);
        if first.is_none() {
            first = Some(image.clone());
        }
        if best.as_ref().is_none_or(|(best, _)| scored < *best) {
            best = Some((scored, image));
        }
    }
    let first = first.ok_or("no object effect time was drawn")?;
    let again = match seconds.first() {
        Some(&time) => draw_at(Set::Restart(time))?,
        None => first.clone(),
    };
    let (_, best) = best.ok_or("no object effect time was drawn")?;
    Ok(Some(Sweep {
        region,
        scores,
        best,
        repeatable: again.rgba == first.rgba,
    }))
}

/// Runs the object effect time fit `fit` on the session frame `live` stands at, drawn at `time` and compared with the
/// recorded `frame`: draws it with every object effect running since t = 0 as `object_effect_time` = 0, the step,
/// twice the step, … up to the span would leave it there (restarted at that time plus the time it has run since t =
/// 0, by `objects.effect_clock`), prints each time's score, the best, the runner-up and the spread, and writes the best
/// draw and the crop. The fit ends the replay, so the effects are left as the last draw set them.
pub(super) fn run_fit(live: &mut Live<'_>, fit: &Fit, time: f64, frame: &Path) -> Result<()> {
    let checkpoint = &fit.checkpoint;
    let frame_step = live.frame_step();
    let stated = live.start_effects().stated();
    let at_start = live.start_effects().clocks().map(<[_]>::to_vec).ok_or_else(|| {
        format!(
            "checkpoint {checkpoint:?} ({time} s): the replay was never in a zone at its t = 0, so no object effect \
             time can be fitted"
        )
    })?;
    let now = live
        .renderer
        .scene
        .session_object_effect_clocks()
        .ok_or_else(|| format!("checkpoint {checkpoint:?} ({time} s) shows no zone to fit"))?;
    let (since, later) = run_since_start(&at_start, &now);
    if since.is_empty() {
        return Err(format!(
            "checkpoint {checkpoint:?} ({time} s): no object effect has run since t = 0 ({later} started after it)"
        )
        .into());
    }
    let (step, step_source) = match fit.request().phase_step {
        Some(step) => (step, "--fit-step"),
        None => (frame_step, "the replay's frame step"),
    };
    let (span, span_source) = match fit.request().span {
        Some(span) => (span, "--fit-span"),
        None => (DEFAULT_SPAN, "the default"),
    };
    let seconds = candidates(span, step)?;
    let places = places(step);
    let (reference, _) = images::read_png(frame)
        .map_err(|error| format!("could not read the recorded frame {}: {error}", frame.display()))?;
    let update = frame_step as f32;
    let started = std::time::Instant::now();
    let mut drawn = 0_usize;
    let front = &mut live.front;
    let renderer = &mut live.renderer;
    let mut draw_at = |set: Set| -> Result<RgbaImage> {
        let shown = match set {
            Set::Restart(start) => renderer.scene.session_object_effect_times(
                |index| since.get(&index).map(|ran| start as f32 + ran),
                update,
            )?,
            Set::Advance(seconds) => renderer.scene.session_advance_object_effects(
                |index| since.contains_key(&index),
                seconds as f32,
                update,
            )?,
        };
        if !shown {
            return Err("the object effect time fit's checkpoint no longer shows a zone".into());
        }
        drawn += 1;
        Ok(renderer
            .frame_with_categories(front, None, time, time, false, ReportPasses::default())?
            .image)
    };
    let Sweep {
        region,
        scores,
        best,
        repeatable,
    } = sweep(&mut draw_at, &reference, &seconds)?.ok_or_else(|| {
        format!(
            "checkpoint {checkpoint:?} ({time} s): no object effect time draws the frame differently (no object \
             effect in view)"
        )
    })?;
    let elapsed = started.elapsed().as_secs_f64();
    let ranking = ranking(&scores).ok_or("no object effect time was scored")?;
    let spread = Spread::of(&scores).ok_or("no object effect time was scored")?;
    let best_file = fit.out().join("fit-object-effect-time-best.png");
    let crop_file = fit.out().join("fit-object-effect-time-crop.png");
    images::write_png(&best_file, &best)?;
    images::write_png(&crop_file, &fit::side_by_side(&reference, &best, region))?;
    for line in header(&Header {
        checkpoint,
        time,
        frame,
        stated,
        fitted: since.len(),
        later,
        update: frame_step,
        step: (step, step_source),
        span: (span, span_source),
        candidates: seconds.len(),
        region,
        repeatable,
    }) {
        println!("{line}");
    }
    println!("seconds score");
    for (time, scored) in seconds.iter().zip(&scores) {
        println!("{time:.places$} {scored:.4}");
    }
    println!(
        "speed: {drawn} frames drawn in {elapsed:.3} s, {:.1} candidates per second (each redraws the whole frame)",
        seconds.len() as f64 / elapsed.max(f64::EPSILON)
    );
    println!("best render: {}", best_file.display());
    println!("crop (recording | best): {}", crop_file.display());
    println!("{}", spread.line(ranking));
    println!("{}", ranking.line(&seconds, places));
    Ok(())
}

/// What the fit's output states before its scores.
struct Header<'a> {
    checkpoint: &'a str,
    time: f64,
    frame: &'a Path,
    /// The start's `object_effect_time`, if it states one.
    stated: Option<f32>,
    /// The object effects running since t = 0, which the fit sets.
    fitted: usize,
    /// The object effects started after t = 0, which it leaves.
    later: usize,
    /// The longest update the effects are run in: the replay's frame step.
    update: f64,
    step: (f64, &'a str),
    span: (f64, &'a str),
    candidates: usize,
    region: Region,
    repeatable: bool,
}

/// The fit's output lines before its scores.
fn header(at: &Header<'_>) -> Vec<String> {
    let Header {
        checkpoint,
        time,
        frame,
        stated,
        fitted,
        later,
        update,
        step: (step, step_source),
        span: (span, span_source),
        candidates,
        region,
        repeatable,
    } = *at;
    let ran = match stated {
        Some(seconds) => format!("the start's `object_effect_time` of {seconds} s at t = 0"),
        None => "no `object_effect_time`: each from its zone's load".into(),
    };
    let mut lines = vec![
        format!(
            "object effect time fit (Q-2071): checkpoint {checkpoint:?} at {time} s, recorded frame {}; the replay ran \
             its object effects from {ran}",
            frame.display()
        ),
        format!(
            "object effects: {fitted} running since t = 0, each drawn as `object_effect_time = s` leaves it here: \
             built again and run s plus the time it ran from t = 0 to the checkpoint (by objects.effect_clock), in \
             updates of at most {update} s; {later} started after t = 0 left as drawn"
        ),
        format!(
            "step: {step} s ({step_source}); span: {span} s ({span_source}); {candidates} candidates from 0 s"
        ),
        format!(
            "region: x {} to {}, y {} to {} ({} × {} px): the pixels any of {} times spread over the span draws \
             differently, padded by {PAD} px; score: mean absolute difference per RGB channel (0 to 255) over the \
             region, lower is better",
            region.x,
            region.x + region.width - 1,
            region.y,
            region.y + region.height - 1,
            region.width,
            region.height,
            candidates.min(SAMPLES)
        ),
    ];
    if !repeatable {
        lines.push(
            "note: the frame drawn again at the first time is not its first draw: scores carry noise".into(),
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHARACTER: &str =
        "[character]\nrace = 1\nclass = 1\nlevel = 1\nzone = 21\nposition = [0, 0, 0]\nheading = 0\n";

    /// The scene a [`StartEffects::fix`] test sets: whether a zone is entered, the restarts asked for, and the
    /// effects' clocks.
    #[derive(Default)]
    struct Scene {
        entered: bool,
        restarts: Vec<f32>,
        clocks: Vec<(usize, f32)>,
    }

    impl Scene {
        /// One tick's fix of `effects`, as the replay runs it.
        fn tick(&mut self, effects: &mut StartEffects) {
            effects
                .fix(|time| {
                    let scene = self;
                    if !scene.entered {
                        return Ok(None);
                    }
                    if let Some(seconds) = time {
                        scene.restarts.push(seconds);
                        for (_, clock) in &mut scene.clocks {
                            *clock = seconds;
                        }
                    }
                    Ok(Some(scene.clocks.clone()))
                })
                .unwrap();
        }
    }

    /// Q-2071 (REF-030 `[session.start]`): the replay sets the start's `object_effect_time` once, on its first tick
    /// in a zone with its setup done (its t = 0), on every object effect then running, and takes their clocks just
    /// after; later ticks set nothing more. A start without the key sets nothing but still takes the clocks, and a
    /// run without a recording has no time.
    #[test]
    fn q2071_replay_sets_object_effect_time_once_at_t0() {
        let stated: Start =
            super::super::model::parse_toml(format!("object_effect_time = 7.5\n{CHARACTER}").as_bytes())
                .unwrap();
        let mut effects = StartEffects::of(Some(&stated));
        assert_eq!(effects.stated(), Some(7.5));
        let mut scene = Scene {
            entered: false,
            restarts: Vec::new(),
            clocks: vec![(0, 3.25), (4, 1.0)],
        };
        // Not in a zone yet: nothing is set, and no clock taken.
        scene.tick(&mut effects);
        assert!(scene.restarts.is_empty());
        assert_eq!(effects.clocks(), None);
        // t = 0: set once, the clocks taken after.
        scene.entered = true;
        scene.tick(&mut effects);
        assert_eq!(scene.restarts, [7.5]);
        assert_eq!(effects.clocks(), Some(&[(0, 7.5), (4, 7.5)][..]));
        // Later ticks (an effect loaded later among them) set nothing.
        scene.clocks.push((9, 0.0));
        scene.tick(&mut effects);
        assert_eq!(scene.restarts, [7.5]);
        assert_eq!(effects.clocks(), Some(&[(0, 7.5), (4, 7.5)][..]));

        let unstated: Start = super::super::model::parse_toml(CHARACTER.as_bytes()).unwrap();
        let mut effects = StartEffects::of(Some(&unstated));
        let mut scene = Scene {
            entered: true,
            restarts: Vec::new(),
            clocks: vec![(2, 4.5)],
        };
        scene.tick(&mut effects);
        assert!(scene.restarts.is_empty());
        assert_eq!(
            (effects.stated(), effects.clocks()),
            (None, Some(&[(2, 4.5)][..]))
        );
        assert_eq!(StartEffects::of(None).stated(), None);
    }

    /// Q-2071: the fit tries 0, the step, … up to the span, the span itself when it is a whole number of steps.
    #[test]
    fn q2071_candidates_run_from_zero_to_the_span() {
        assert_eq!(candidates(1.0, 0.25).unwrap(), [0.0, 0.25, 0.5, 0.75, 1.0]);
        assert_eq!(candidates(1.1, 0.5).unwrap(), [0.0, 0.5, 1.0]);
        let tenths = candidates(DEFAULT_SPAN, 0.1).unwrap();
        assert_eq!(tenths.len(), 601);
        assert!((tenths[600] - 60.0).abs() < 1e-9);
        assert_eq!(candidates(0.05, 0.1).unwrap(), [0.0]);
        for (span, step) in [
            (1.0, 0.0),
            (1.0, -0.1),
            (1.0, f64::NAN),
            (0.0, 0.1),
            (-1.0, 0.1),
            (f64::INFINITY, 1.0),
        ] {
            assert!(candidates(span, step).is_err(), "{span} s in steps of {step} s");
        }
        assert_eq!(
            candidates(1000.0, 0.001).unwrap_err(),
            "the object effect time fit's 1000 s span holds 1000001 steps of 0.001 s, more than 100000: give a \
             larger --fit-step or a smaller --fit-span"
        );
    }

    /// Q-2071: an effect's time past a candidate is what it ran from t = 0 to the checkpoint; one started after t = 0
    /// is counted and left out, one that stopped is left out.
    #[test]
    fn q2071_run_since_start_is_each_effects_time_from_t0() {
        let (since, later) =
            run_since_start(&[(0, 7.5), (3, 0.0), (5, 2.0)], &[(0, 9.75), (3, 1.5), (8, 0.25)]);
        assert_eq!(since, BTreeMap::from([(0, 2.25), (3, 1.5)]));
        assert_eq!(later, 1);
    }

    /// Q-2071: the ranking is the cloud phase fit's over a span that does not wrap: the last candidate is no neighbour
    /// of the first.
    #[test]
    fn q2071_ranking_does_not_wrap_the_span() {
        let seconds = [0.0, 0.5, 1.0, 1.5, 2.0];
        let ranking = ranking(&[1.0, 3.0, 9.0, 8.0, 2.0]).unwrap();
        assert_eq!(ranking.best, (0, 1.0));
        assert_eq!(ranking.second, Some((4, 2.0)));
        assert_eq!(ranking.apart, Some((4, 2.0)));
        assert_eq!(
            ranking.line(&seconds, 2),
            "best: 0.00 s score 1.0000 second: 2.00 s score 2.0000 margin 1.0000 not a neighbour: 2.00 s score \
             2.0000 margin 1.0000"
        );
        let next = super::ranking(&[4.0, 1.0, 2.0]).unwrap();
        assert_eq!(next.apart, None);
        assert_eq!(super::ranking(&[]), None);
    }

    /// A `width` × `height` image of `fill`, with the pixel at `[x, y]` set to `pixel`.
    fn image(width: u32, height: u32, fill: [u8; 4], at: Option<([u32; 2], [u8; 4])>) -> RgbaImage {
        let mut rgba = fill.repeat((width * height) as usize);
        if let Some(([x, y], pixel)) = at {
            let start = ((y * width + x) * 4) as usize;
            rgba[start..start + 4].copy_from_slice(&pixel);
        }
        RgbaImage { width, height, rgba }
    }

    /// Q-2071: the sweep sets each sampled candidate from its start to find the region, then the first candidate and
    /// each next by its step, scoring each draw over the region; the best is the lowest. A synthetic turning effect: a
    /// pixel whose brightness is its time, matched by the recording at 1.5 s.
    #[test]
    fn q2071_sweep_scores_each_time_over_the_effects_region() {
        let seconds = candidates(3.0, 0.5).unwrap();
        let reference = image(8, 8, [0, 0, 0, 255], Some(([5, 2], [150, 150, 150, 255])));
        let mut sets = Vec::new();
        let mut at = 0.0;
        let mut draw_at = |set: Set| -> Result<RgbaImage> {
            sets.push(set);
            at = match set {
                Set::Restart(time) => time,
                Set::Advance(seconds) => at + seconds,
            };
            let level = (at * 100.0) as u8;
            Ok(image(
                8,
                8,
                [0, 0, 0, 255],
                Some(([5, 2], [level, level, level, 255])),
            ))
        };
        let swept = sweep(&mut draw_at, &reference, &seconds).unwrap().unwrap();
        assert_eq!(
            swept.region,
            Region {
                x: 1,
                y: 0,
                width: 7,
                height: 7
            }
        );
        let best = ranking(&swept.scores).unwrap().best;
        assert_eq!(best.0, 3);
        assert_eq!(swept.scores[best.0], 0.0);
        let pixel = 150.0 * 3.0 / (7.0 * 7.0 * 3.0);
        assert!((swept.scores[0] - pixel).abs() < 1e-9, "{:?}", swept.scores);
        assert!(swept.repeatable);
        assert_eq!(
            sets,
            [
                Set::Restart(0.0),
                Set::Restart(0.5),
                Set::Restart(1.0),
                Set::Restart(1.5),
                Set::Restart(2.0),
                Set::Restart(2.5),
                Set::Restart(3.0),
                Set::Restart(0.0),
                Set::Advance(0.5),
                Set::Advance(0.5),
                Set::Advance(0.5),
                Set::Advance(0.5),
                Set::Advance(0.5),
                Set::Advance(0.5),
                Set::Restart(0.0),
            ]
        );
        // No candidate draws the frame differently: nothing to fit.
        let mut still = |_: Set| -> Result<RgbaImage> { Ok(image(8, 8, [0, 0, 0, 255], None)) };
        assert!(sweep(&mut still, &reference, &seconds).unwrap().is_none());
    }

    /// Q-2071: the output's header names the checkpoint, how the replay ran the effects, the step, span and region, and
    /// notes a sweep that does not repeat.
    #[test]
    fn q2071_header_states_the_fit() {
        let at = Header {
            checkpoint: "forge",
            time: 4.5,
            frame: Path::new("frames/forge.png"),
            stated: None,
            fitted: 3,
            later: 1,
            update: 0.1,
            step: (0.1, "the replay's frame step"),
            span: (60.0, "the default"),
            candidates: 601,
            region: Region {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            },
            repeatable: false,
        };
        assert_eq!(
            header(&at),
            [
                "object effect time fit (Q-2071): checkpoint \"forge\" at 4.5 s, recorded frame frames/forge.png; the \
                 replay ran its object effects from no `object_effect_time`: each from its zone's load",
                "object effects: 3 running since t = 0, each drawn as `object_effect_time = s` leaves it here: built \
                 again and run s plus the time it ran from t = 0 to the checkpoint (by objects.effect_clock), in \
                 updates of at most 0.1 s; 1 started after t = 0 left as drawn",
                "step: 0.1 s (the replay's frame step); span: 60 s (the default); 601 candidates from 0 s",
                "region: x 10 to 39, y 20 to 59 (30 × 40 px): the pixels any of 16 times spread over the span draws \
                 differently, padded by 4 px; score: mean absolute difference per RGB channel (0 to 255) over the \
                 region, lower is better",
                "note: the frame drawn again at the first time is not its first draw: scores carry noise",
            ]
        );
        let stated = Header {
            stated: Some(12.5),
            repeatable: true,
            ..at
        };
        let lines = header(&stated);
        assert_eq!(lines.len(), 4);
        assert!(lines[0].ends_with("from the start's `object_effect_time` of 12.5 s at t = 0"));
    }
}
