//! Q-2040 (REF-033, REF-035): the capture's `[[preview_phase]]` pins, which draw the inventory preview's `idle` clip
//! (IWN-023) at a checkpoint's compared frame at a fitted clip time, and the developer preview phase fit that finds
//! that time.
//!
//! The preview's clip time adds up the frame times of the frames the inventory window is open on (IWN-023), so a long
//! frame (the window's first, a load) makes it differ between recordings. A pin of `seconds` draws the clip at
//! `seconds` wrapped by its length, whatever the clock had added up; the clock goes on from there.

use std::{fmt::Write as _, path::Path};

use cs_engine::{
    assets::Result,
    capture::{
        images,
        model::{PreviewPhase, unknown_preview_phase},
    },
};
use cs_render::RgbaImage;

use super::{
    super::render::{Renderer, ReportPasses},
    cloud::{CloudRanking, frame_name, places},
    fit::{self, Fit, Region},
    live::Live,
    model::Recording,
};
use crate::items::preview::IdleClip;

/// The most candidates one fit draws.
const MAX_CANDIDATES: usize = 100_000;

/// One `[[preview_phase]]` entry as the replay holds it: its checkpoint, its seconds, and whether the frame the report
/// compares for it has been drawn.
#[derive(Clone, Debug, PartialEq)]
struct Pin {
    checkpoint: String,
    seconds: f64,
    shown: bool,
}

/// Q-2040: the capture's `[[preview_phase]]` pins.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PreviewPins {
    pins: Vec<Pin>,
}

impl PreviewPins {
    pub fn of(recording: &Recording) -> Self {
        Self::from_entries(&recording.manifest.preview_phase)
    }

    fn from_entries(entries: &[PreviewPhase]) -> Self {
        Self {
            pins: entries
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
    /// drawn, each once: the first frame compared for it. Later frames of the checkpoint (a motion range) play on from
    /// the pinned time.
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

/// Q-2040: a front capture's `[[preview_phase]]` entries against its compared images `files`, in order: the pinned
/// seconds of each image (named by file stem, [`frame_name`]), or the error naming the first entry that names no image.
pub(in crate::capture) fn front_pins(
    entries: &[PreviewPhase],
    files: &[&str],
) -> std::result::Result<Vec<Option<f64>>, String> {
    let names: Vec<&str> = files.iter().map(|file| frame_name(file)).collect();
    unknown_preview_phase(entries, |name| names.contains(&name)).map_err(|error| {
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

/// Q-2040: the fit's step without `--fit-step`: one frame of the clip, 1 ÷ its rate, so the times tried are the clip's
/// keys (whole frames from its first); 1 s for a clip that does not advance, which has one time to try.
pub(in crate::capture) fn default_step(clip: IdleClip) -> f64 {
    let rate = f64::from(clip.rate);
    if rate > 0.0 && rate.is_finite() {
        1.0 / rate
    } else {
        1.0
    }
}

/// The times tried: 0, `step`, 2 × `step`, … below `length`, the clip's length in seconds (one candidate, 0, for a
/// clip that does not advance).
pub(in crate::capture) fn candidates(length: f64, step: f64) -> std::result::Result<Vec<f64>, String> {
    if !step.is_finite() || step <= 0.0 {
        return Err(format!("the preview phase fit needs a positive step, not {step}"));
    }
    if !length.is_finite() || length < 0.0 {
        return Err(format!(
            "the preview phase fit's clip length {length} s is not a length"
        ));
    }
    // A length that is a whole number of steps holds that many; float error is not a step.
    let count = (length / step * (1.0 - 1e-12)).ceil().max(1.0);
    if count > MAX_CANDIDATES as f64 {
        return Err(format!(
            "the preview phase fit's {length} s clip holds {count} steps of {step} s, more than {MAX_CANDIDATES}: \
             give a larger --fit-step"
        ));
    }
    Ok((0..count as usize).map(|index| index as f64 * step).collect())
}

/// Q-2040: the region the fit scores: the inventory's `area_char` control rect `[left, top, right, bottom]` (IWN-023,
/// the area the model is drawn into) within a `width` × `height` frame; `None` when nothing of it is on the frame.
pub(in crate::capture) fn area_region(area: [i32; 4], width: u32, height: u32) -> Option<Region> {
    let [left, top, right, bottom] = area;
    let clamp = |value: i32, limit: u32| value.clamp(0, i32::try_from(limit).unwrap_or(i32::MAX)) as u32;
    let (x0, y0, x1, y1) = (
        clamp(left, width),
        clamp(top, height),
        clamp(right, width),
        clamp(bottom, height),
    );
    (x1 > x0 && y1 > y0).then_some(Region {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

/// How far apart the fit's scores lie: the lowest, the highest and their mean.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::capture) struct Spread {
    pub lowest: f64,
    pub highest: f64,
    pub mean: f64,
}

impl Spread {
    pub fn of(scores: &[f64]) -> Option<Self> {
        let lowest = scores.iter().copied().reduce(f64::min)?;
        let highest = scores.iter().copied().reduce(f64::max)?;
        Some(Self {
            lowest,
            highest,
            mean: scores.iter().sum::<f64>() / scores.len() as f64,
        })
    }

    /// The output's spread line: the scores' range, and the margin of `ranking`'s best to its best non-neighbour as a
    /// share of that range (a clear fit's is large; a flat one's, where every time draws much the same, small).
    pub fn line(self, ranking: CloudRanking) -> String {
        let range = self.highest - self.lowest;
        let mut line = format!(
            "spread: scores from {:.4} to {:.4} (range {range:.4}, mean {:.4})",
            self.lowest, self.highest, self.mean
        );
        match ranking.apart {
            Some((_, apart)) if range > 0.0 => {
                let _ = write!(
                    line,
                    "; the margin to the best non-neighbour is {:.1}% of the range",
                    (apart - ranking.best.1) / range * 100.0
                );
            }
            Some(_) => line.push_str("; every time scores the same: no fit"),
            None => line.push_str("; no non-neighbour to compare"),
        }
        line
    }
}

/// What [`sweep`] found: each candidate's score, the best draw, and whether the frame drawn again at the clock's own
/// time afterwards is the frame first drawn.
pub(in crate::capture) struct Sweep {
    pub scores: Vec<f64>,
    pub best: RgbaImage,
    pub repeatable: bool,
}

/// Draws the compared frame with `draw_at` (which pins the preview's clock at a time and draws the frame as it
/// stands, the front's state and clocks unchanged) at each time of `seconds`, and scores each draw against `reference`
/// over `region`, the preview's area. The frame is drawn first and last at `own`, the time the clock showed, which it
/// is left at.
pub(in crate::capture) fn sweep(
    draw_at: &mut dyn FnMut(f64) -> Result<RgbaImage>,
    reference: &RgbaImage,
    region: Region,
    seconds: &[f64],
    own: f64,
) -> Result<Sweep> {
    let first = draw_at(own)?;
    let mut scores = Vec::with_capacity(seconds.len());
    let mut best = None::<(f64, RgbaImage)>;
    for phase in seconds {
        let image = draw_at(*phase)?;
        let scored = fit::score(&image, reference, region)?;
        scores.push(scored);
        if best.as_ref().is_none_or(|(best, _)| scored < *best) {
            best = Some((scored, image));
        }
    }
    let again = draw_at(own)?;
    let (_, best) = best.ok_or("no preview phase was drawn")?;
    Ok(Sweep {
        scores,
        best,
        repeatable: again.rgba == first.rgba,
    })
}

/// The compared frame a preview phase fit runs on.
pub(in crate::capture) struct FitFrame<'a> {
    /// The checkpoint's name: a session checkpoint, or the stem of a front capture's compared image.
    pub checkpoint: &'a str,
    /// The frame's time on the replay's clock, in seconds, as printed.
    pub time: f64,
    /// The recorded frame.
    pub frame: &'a Path,
    /// The inventory's `area_char` rect on the screen, `[left, top, right, bottom]`.
    pub area: [i32; 4],
    /// The `[[preview_phase]]` seconds the frame was drawn with, if the capture pins it.
    pub pinned: Option<f64>,
    /// `--fit-step` in seconds, if given.
    pub step: Option<f64>,
    /// The folder the best render and the crop are written to.
    pub out: &'a Path,
}

/// Runs the preview phase fit on the compared frame `at` describes, which `draw` draws as it stands: draws the
/// preview's `idle` clip at 0, the step, twice the step, … over one length of the clip, scores each over the
/// preview's area, prints each time's score, the best, the runner-up and the spread, and writes the best draw and the
/// crop.
pub(in crate::capture) fn fit_frame(
    renderer: &mut Renderer,
    draw: &mut dyn FnMut(&mut Renderer) -> Result<RgbaImage>,
    at: &FitFrame<'_>,
) -> Result<()> {
    let FitFrame {
        checkpoint,
        time,
        frame,
        area,
        pinned,
        step,
        out,
    } = *at;
    // A front capture's fit runs before its image is first drawn: the draw loads the model. Draws do not move the
    // preview's clock, which runs in the update.
    if renderer.scene.session_preview_clip().is_none() {
        draw(renderer)?;
    }
    let clip = renderer.scene.session_preview_clip().ok_or_else(|| {
        format!(
            "checkpoint {checkpoint:?} ({time} s): the inventory preview's model has no `idle` clip to fit"
        )
    })?;
    let own = renderer
        .scene
        .session_preview_seconds()
        .ok_or("the inventory preview has no idle clock")?;
    let (step, step_source) = match step {
        Some(step) => (step, "--fit-step"),
        None => (
            default_step(clip),
            "one frame of the clip (1 ÷ its rate): its keys",
        ),
    };
    let length = clip.seconds();
    let seconds = candidates(length, step)?;
    let places = places(step);
    let (reference, _) = images::read_png(frame)
        .map_err(|error| format!("could not read the recorded frame {}: {error}", frame.display()))?;
    let region = area_region(area, reference.width, reference.height).ok_or_else(|| {
        format!(
            "checkpoint {checkpoint:?} ({time} s): the inventory's area_char {area:?} is not on the frame"
        )
    })?;
    let started = std::time::Instant::now();
    let mut draw_at = |seconds: f64| -> Result<RgbaImage> {
        if !renderer.scene.session_pin_preview(seconds) {
            return Err("the preview phase fit's frame no longer draws the inventory preview".into());
        }
        draw(renderer)
    };
    let Sweep {
        scores,
        best,
        repeatable,
    } = sweep(&mut draw_at, &reference, region, &seconds, own)?;
    let elapsed = started.elapsed().as_secs_f64();
    let ranking = CloudRanking::of(&scores).ok_or("no preview phase was scored")?;
    let spread = Spread::of(&scores).ok_or("no preview phase was scored")?;
    let best_file = out.join("fit-preview-phase-best.png");
    let crop_file = out.join("fit-preview-phase-crop.png");
    images::write_png(&best_file, &best)?;
    images::write_png(&crop_file, &fit::side_by_side(&reference, &best, region))?;
    let pinned = match pinned {
        Some(seconds) => format!("the capture's `[[preview_phase]]` of {seconds} s"),
        None => "no `[[preview_phase]]` entry: its own clock".into(),
    };
    println!(
        "preview phase fit (Q-2040): checkpoint {checkpoint:?} at {time} s, recorded frame {}; the replay drew the \
         inventory preview's idle clip at {own} s ({pinned})",
        frame.display()
    );
    println!(
        "idle clip: frames {} to {} at {} frames per second, {length} s long; a time draws frame start + rate × (time \
         wrapped by the length) (IWN-023), as `[[preview_phase]]` uses",
        clip.start, clip.end, clip.rate
    );
    println!(
        "step: {step} s ({step_source}); {} candidates from 0 s",
        seconds.len()
    );
    println!(
        "region: x {} to {}, y {} to {} ({} × {} px): the inventory's area_char, where the model is drawn; score: \
         mean absolute difference per RGB channel (0 to 255) over the region, lower is better",
        region.x,
        region.x + region.width - 1,
        region.y,
        region.y + region.height - 1,
        region.width,
        region.height,
    );
    if !repeatable {
        println!(
            "note: the frame drawn again at the clock's own time is not its first draw: scores carry noise"
        );
    }
    println!("seconds score");
    for (phase, scored) in seconds.iter().zip(&scores) {
        println!("{phase:.places$} {scored:.4}");
    }
    println!(
        "speed: {} frames drawn in {elapsed:.3} s, {:.1} candidates per second (each redraws the whole frame)",
        seconds.len() + 2,
        seconds.len() as f64 / elapsed.max(f64::EPSILON)
    );
    println!("best render: {}", best_file.display());
    println!("crop (recording | best): {}", crop_file.display());
    println!("{}", spread.line(ranking));
    println!("{}", ranking.line(&seconds, places));
    Ok(())
}

/// Runs the preview phase fit `fit` on the session frame `live` stands at, drawn at `time` and compared with the
/// recorded `frame`: the frame the checkpoint's pin, if any, draws the preview in ([`fit_frame`]).
pub(super) fn run_fit(live: &mut Live<'_>, fit: &Fit, time: f64, frame: &Path) -> Result<()> {
    let area = live
        .front
        .inventory_preview()
        .map(|(rect, _)| rect)
        .ok_or_else(|| {
            format!(
                "checkpoint {:?} ({time} s) draws no inventory preview to fit (the inventory window is closed)",
                fit.checkpoint
            )
        })?;
    let at = FitFrame {
        checkpoint: &fit.checkpoint,
        time,
        frame,
        area,
        pinned: live.preview_pins().seconds(&fit.checkpoint),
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

#[cfg(test)]
mod tests {
    use cs_formats::character::clips::Clip;

    use super::*;
    use crate::items::preview::idle_frame;

    /// A synthetic `idle` clip: frames 10 to 40 at 20 frames a second, 1.5 s long.
    const CLIP: IdleClip = IdleClip {
        start: 10.0,
        end: 40.0,
        rate: 20.0,
    };

    fn clip() -> Clip {
        let mut clip = Clip::new("idle", CLIP.start, CLIP.end);
        clip.rate = CLIP.rate;
        clip
    }

    /// Q-2040: each pin is due once, at the first frame the report compares for its checkpoint.
    #[test]
    fn q2040_preview_pins_are_due_once_at_their_checkpoints_compared_frame() {
        let mut pins = PreviewPins::from_entries(&[
            PreviewPhase {
                checkpoint: "inventory".into(),
                seconds: 1.6,
                notes: None,
            },
            PreviewPhase {
                checkpoint: "equipped".into(),
                seconds: 0.0,
                notes: None,
            },
        ]);
        assert!(pins.due(|_| false).is_empty());
        assert_eq!(
            pins.due(|name| name == "inventory"),
            [("inventory".to_owned(), 1.6)]
        );
        assert!(pins.due(|name| name == "inventory").is_empty());
        assert_eq!(pins.due(|_| true), [("equipped".to_owned(), 0.0)]);
        assert!(pins.due(|_| true).is_empty());
        assert_eq!(pins.seconds("inventory"), Some(1.6));
        assert_eq!(pins.seconds("other"), None);
    }

    /// Q-2040: the fit tries the clip's keys by default (one frame, 1 ÷ its rate, apart) over one length of the clip;
    /// a step that does not divide the length still covers it; a clip that does not advance has one time.
    #[test]
    fn q2040_preview_fit_candidates_cover_one_clip_length_in_frames() {
        assert_eq!(CLIP.seconds(), 1.5);
        assert_eq!(default_step(CLIP), 0.05);
        let all = candidates(CLIP.seconds(), default_step(CLIP)).unwrap();
        assert_eq!(all.len(), 30);
        assert_eq!(all[0], 0.0);
        assert!((all[29] - 1.45).abs() < 1e-12);
        assert_eq!(candidates(1.0, 0.3).unwrap().len(), 4);
        let still = IdleClip { rate: 0.0, ..CLIP };
        assert_eq!(still.seconds(), 0.0);
        assert_eq!(default_step(still), 1.0);
        assert_eq!(candidates(still.seconds(), default_step(still)).unwrap(), [0.0]);
        assert!(candidates(1.5, 0.0).is_err());
        assert!(candidates(1.5, f64::NAN).is_err());
        assert!(candidates(f64::INFINITY, 0.05).is_err());
        assert!(candidates(1.0e4, 1.0e-3).is_err());
    }

    /// Q-2040: the fit scores only the inventory's `area_char` rect, clipped to the frame.
    #[test]
    fn q2040_preview_fit_region_is_the_area_on_the_frame() {
        assert_eq!(
            area_region([75, 65, 125, 115], 1024, 768),
            Some(Region {
                x: 75,
                y: 65,
                width: 50,
                height: 50,
            })
        );
        assert_eq!(
            area_region([-10, 700, 20, 800], 1024, 768),
            Some(Region {
                x: 0,
                y: 700,
                width: 20,
                height: 68,
            })
        );
        assert_eq!(area_region([1100, 0, 1200, 10], 1024, 768), None);
        assert_eq!(area_region([10, 10, 10, 20], 1024, 768), None);
    }

    /// A synthetic frame: a 70 × 30 image whose `AREA` holds a bar at a column set by the clip's frame at `seconds`
    /// ([`idle_frame`]), 2 pixels a frame, and whose other pixels change with every draw (`noise`), as a world behind
    /// the window would.
    fn synthetic_frame(seconds: f64, noise: u8) -> RgbaImage {
        let (width, height) = (70_u32, 30_u32);
        let mut rgba = vec![0_u8; (width * height * 4) as usize];
        let frame = idle_frame(&clip(), seconds);
        // The bar moves across the area's 60 columns as the clip goes from its first frame to its last.
        let bar = 5 + ((frame - CLIP.start) * 2.0).round() as u32;
        for y in 0..height {
            for x in 0..width {
                let index = ((y * width + x) * 4) as usize;
                let inside = (5..65).contains(&x) && (10..20).contains(&y);
                let value = match inside {
                    true if x.abs_diff(bar) <= 1 => 255,
                    true => 0,
                    false => noise.wrapping_mul((x + y) as u8),
                };
                rgba[index..index + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        RgbaImage { width, height, rgba }
    }

    /// The preview's area in [`synthetic_frame`].
    const AREA: [i32; 4] = [5, 10, 65, 20];

    /// Q-2040 (REF-035): on a synthetic recording whose preview shows the clip at a known time past one wrap, the fit
    /// over one clip length at the default step finds that time (wrapped), clearly ahead of the best non-neighbour,
    /// though the frame outside the preview's area differs at every draw; the frame drawn again at the clock's own
    /// time is its first draw.
    #[test]
    fn q2040_preview_fit_finds_a_known_phase_on_a_synthetic_recording() {
        // 2.3 s is 0.8 s into the second loop of the 1.5 s clip: frame 26.
        const KNOWN: f64 = 2.3;
        let reference = synthetic_frame(KNOWN, 7);
        let region = area_region(AREA, reference.width, reference.height).unwrap();
        let seconds = candidates(CLIP.seconds(), default_step(CLIP)).unwrap();
        let mut draws = 0_u8;
        let mut drawn = Vec::new();
        let mut draw_at = |at: f64| -> Result<RgbaImage> {
            draws = draws.wrapping_add(1);
            drawn.push(at);
            Ok(synthetic_frame(at, if at == 0.4 { 3 } else { draws }))
        };
        let swept = sweep(&mut draw_at, &reference, region, &seconds, 0.4).unwrap();
        assert_eq!(drawn.len(), seconds.len() + 2);
        assert_eq!((drawn[0], drawn[drawn.len() - 1]), (0.4, 0.4));
        assert!(swept.repeatable);
        let ranking = CloudRanking::of(&swept.scores).unwrap();
        let best = seconds[ranking.best.0];
        assert!((best - (KNOWN - CLIP.seconds())).abs() < 1e-9, "{best}");
        assert_eq!(ranking.best.1, 0.0);
        let apart = ranking.apart.unwrap().1;
        assert!(apart > 0.0, "{apart}");
        let spread = Spread::of(&swept.scores).unwrap();
        assert_eq!(spread.lowest, 0.0);
        assert!(spread.highest >= apart);
        // The best draw shows the recording's preview area; outside it, the frame differs.
        assert_eq!(fit::score(&swept.best, &reference, region).unwrap(), 0.0);
        let whole = Region {
            x: 0,
            y: 0,
            width: reference.width,
            height: reference.height,
        };
        assert!(fit::score(&swept.best, &reference, whole).unwrap() > 0.0);
    }

    /// Q-2040: the spread line gives the scores' range and the best's margin to its best non-neighbour as a share of
    /// it.
    #[test]
    fn q2040_preview_fit_spread_gives_the_range_and_the_clear_margin() {
        let scores = [5.0, 1.2, 1.0, 1.1, 4.0, 2.0, 6.0, 1.5];
        let ranking = CloudRanking::of(&scores).unwrap();
        let spread = Spread::of(&scores).unwrap();
        assert_eq!(
            spread,
            Spread {
                lowest: 1.0,
                highest: 6.0,
                mean: 21.8 / 8.0,
            }
        );
        assert_eq!(
            spread.line(ranking),
            "spread: scores from 1.0000 to 6.0000 (range 5.0000, mean 2.7250); the margin to the best non-neighbour \
             is 10.0% of the range"
        );
        let flat = [2.0; 4];
        assert!(
            Spread::of(&flat)
                .unwrap()
                .line(CloudRanking::of(&flat).unwrap())
                .ends_with("; every time scores the same: no fit")
        );
        assert_eq!(Spread::of(&[]), None);
    }

    /// Q-2040: a front capture's `[[preview_phase]]` names a compared image by its file stem.
    #[test]
    fn q2040_front_preview_pins_name_compared_images_by_stem() {
        let entries = [PreviewPhase {
            checkpoint: "frame-0036".into(),
            seconds: 0.9,
            notes: None,
        }];
        assert_eq!(
            front_pins(&entries, &["frame-0035.png", "frames/frame-0036.png"]).unwrap(),
            [None, Some(0.9)]
        );
        assert_eq!(
            front_pins(&entries, &["image.png"]).unwrap_err(),
            "preview_phase names unknown checkpoint \"frame-0036\" (Q-2040): a front capture's checkpoints are its \
             compared images, by file stem (image)"
        );
    }

    /// Q-2040 (IWN-023, REF-035), on a GPU: the synthetic hero's `idle` clip (frames 0 to 30 at 30 a second, 1 s) drawn
    /// as an area model by the inventory preview's clock. A recording pinned 7 frames into the clip's second loop is
    /// found by the fit, over one clip length at its default step (one frame), at candidate 7, drawn the same, ahead of
    /// every time that is not its neighbour; the clock's own advance draws what a pin at its time draws; a closed window
    /// leaves the pose; a restart shows the first frame. Prints the candidates drawn per second (the area model alone).
    #[cfg(feature = "gpu")]
    #[test]
    fn q2040_preview_fit_finds_the_pinned_phase_of_a_drawn_model() {
        use std::{
            f32::consts::PI,
            time::{Duration, Instant},
        };

        use cs_engine::{
            assets::{Assets, RuntimeProfile},
            scene::{Object, Preview, SceneRenderer, View, camera::Camera},
        };
        use cs_pack_core::AssetKind;
        use cs_platform::{
            config::{Player, Registry},
            window::PixelSize,
        };
        use cs_profile::engine::{items_ui::PreviewFilter, merchant_profile::PreviewLight};
        use cs_render::{
            GpuDevice, OffscreenTarget,
            settings::{RenderSettings, config_keys},
            ui::UiRenderer,
            wgpu,
        };
        use cs_ui::draw::{UiDrawList, UiFilter, UiQuad, UiTexture};
        use cs_world::movement::Vec3;

        use cs_profile::engine::entities::AnimationKind;
        use cs_world::entities::anim::Bindings;

        use crate::items::preview::{
            IdleBinding, IdleClock, RestartKey, TEXTURE, area_model_ui_view, bindings_with, follow_clock,
        };

        const SIZE: PixelSize = PixelSize::new(64, 96);

        struct Drawer {
            assets: Assets,
            scene: SceneRenderer,
            ui: UiRenderer,
            output: OffscreenTarget,
            view: View,
            /// The model's `idle` clip.
            idle: Option<usize>,
        }

        impl Drawer {
            /// The area model drawn into its own target and composited by the UI over a black window, read back.
            fn draw(
                &mut self,
                clock: &IdleClock,
                object: &mut Object,
                shown: &mut Option<(u64, f64)>,
            ) -> RgbaImage {
                follow_clock(clock, object, self.idle, shown).unwrap();
                let target = self
                    .scene
                    .prepare_lit(SIZE, &self.assets, std::slice::from_mut(object), &self.view)
                    .unwrap()
                    .into_texture();
                let rect = [0.0, 0.0, SIZE.width as f32, SIZE.height as f32];
                let list = UiDrawList {
                    quads: vec![UiQuad {
                        texture: UiTexture::Asset(TEXTURE.into()),
                        rect,
                        uv: rect,
                        colour: 0xFFFF_FFFF,
                        filter: UiFilter::Point,
                    }],
                    ..UiDrawList::default()
                };
                let prepared = self
                    .ui
                    .prepare_with_textures(SIZE, &list, |_| area_model_ui_view(Some(target.clone())).unwrap())
                    .unwrap();
                self.output
                    .render_with_ui(wgpu::Color::BLACK, |_| {}, &prepared)
                    .unwrap();
                self.output.read_back().unwrap()
            }
        }

        let folder = tempfile::tempdir().unwrap();
        cs_testdata::generate(folder.path()).unwrap();
        let resolver = crate::capture::Content::open(folder.path())
            .unwrap()
            .resolver()
            .unwrap();
        let profile = RuntimeProfile::load(&resolver, &[]).unwrap();
        let config = Registry::<Player>::new(config_keys())
            .unwrap()
            .load_with_env(Default::default(), &Default::default(), &[])
            .unwrap();
        let render = RenderSettings::from_config(&config).unwrap();
        let options = render.render_options(profile.render);
        let mut assets = Assets::new(GpuDevice::headless().unwrap(), resolver, profile, &render).unwrap();
        let mut object = Object::from(
            Preview::load(
                &mut assets,
                &"characters/hero/hero.cschr".parse().unwrap(),
                AssetKind::Character,
            )
            .unwrap(),
        );
        // As the preview's load does: the model's textures are ready before it is drawn.
        assets
            .textures
            .finish_pending(cs_engine::assets::LOAD_TIMEOUT)
            .unwrap();
        let Preview::Character(character) = &mut object.preview else {
            panic!("the hero is a character");
        };
        // The hero's cloaks are simulated from the poses drawn before, so a cloak draws differently at one clip time
        // after different histories (the fit notes such a frame as not repeatable); the test fits the body alone.
        character.cloaks = false;
        // The hero has no binding row: its `idle` clip is the clip named `idle` (ENT-056 step 5), the first; a row
        // binding `idle` to `walk` gives `walk`.
        let binding = IdleBinding {
            kind: AnimationKind::Player,
            look: None,
            weapon: "none".into(),
        };
        let idle_index = binding.idle(&mut Bindings::new(None, 0), "hero", character.clips());
        assert_eq!(idle_index, Some(0));
        let bound = "[[binding]]\nkind = ['player']\naction = 'idle'\nclips = ['walk']\n";
        let walk_index = binding.idle(&mut bindings_with(bound), "hero", character.clips());
        assert_eq!(walk_index, character.clips().index_of("walk"));
        assert_ne!(walk_index, idle_index);
        let idle = character.clips().get(idle_index.unwrap()).unwrap();
        let clip = IdleClip {
            start: idle.start,
            end: idle.end,
            rate: idle.rate,
        };
        assert_eq!(clip.seconds(), 1.0);
        let camera = Camera {
            target: Vec3::Y * 0.9,
            distance: 4.0,
            far: 8.0,
            yaw: PI * 0.8,
            pitch: -0.2,
            orthographic_height: Some(2.2),
            ..Camera::default()
        };
        let light = PreviewLight {
            position: [2.0, 3.0, 6.0],
            colour: 0xFFFF_FFFF,
            attenuation: 0.5,
            range: 100.0,
        };
        let mut drawer = Drawer {
            scene: SceneRenderer::new(&assets.gpu, options).unwrap(),
            ui: UiRenderer::new(&assets.gpu, options).unwrap(),
            output: OffscreenTarget::with_device(&assets.gpu, SIZE, options).unwrap(),
            view: View::area_model(
                &camera,
                SIZE,
                Duration::ZERO,
                [0.3; 3],
                light,
                PreviewFilter::Point,
            ),
            assets,
            idle: idle_index,
        };
        let whole = Region {
            x: 0,
            y: 0,
            width: SIZE.width,
            height: SIZE.height,
        };
        let key = RestartKey {
            entries: 1,
            form: None,
        };
        let mut clock = IdleClock::default();
        let mut shown = None;
        clock.tick(key, true, 0.0);

        // The recording: 7 frames into the clip's second loop.
        let known = 1.0 + 7.0 / 30.0;
        clock.pin(known);
        let recording = drawer.draw(&clock, &mut object, &mut shown);
        let seconds = candidates(clip.seconds(), default_step(clip)).unwrap();
        assert_eq!(seconds.len(), 30);
        let started = Instant::now();
        let swept = sweep(
            &mut |at| {
                clock.pin(at);
                Ok(drawer.draw(&clock, &mut object, &mut shown))
            },
            &recording,
            whole,
            &seconds,
            known,
        )
        .unwrap();
        let elapsed = started.elapsed().as_secs_f64();
        eprintln!(
            "q2040 GPU fit: {} candidates ({} draws) of a {}×{} area model in {elapsed:.3} s: {:.1} candidates per \
             second",
            seconds.len(),
            seconds.len() + 2,
            SIZE.width,
            SIZE.height,
            seconds.len() as f64 / elapsed
        );
        assert!(swept.repeatable);
        let ranking = CloudRanking::of(&swept.scores).unwrap();
        let spread = Spread::of(&swept.scores).unwrap();
        eprintln!("{}\n{}", spread.line(ranking), ranking.line(&seconds, 3));
        assert_eq!(ranking.best.0, 7, "{}", ranking.line(&seconds, 3));
        assert!(ranking.best.1 < 0.01, "{}", ranking.line(&seconds, 3));
        let apart = ranking.apart.unwrap().1;
        assert!(apart > ranking.best.1 + 0.05, "{}", ranking.line(&seconds, 3));

        // The clock's own advance by frame times draws what a pin at its time draws.
        clock.pin(0.5);
        drawer.draw(&clock, &mut object, &mut shown);
        for _ in 0..3 {
            clock.tick(key, true, 0.05);
        }
        let advanced = drawer.draw(&clock, &mut object, &mut shown);
        clock.pin(0.65);
        let pinned = drawer.draw(&clock, &mut object, &mut shown);
        let drift = fit::score(&advanced, &pinned, whole).unwrap();
        assert!(drift < 0.01, "{drift}");
        clock.pin(0.5);
        let earlier = drawer.draw(&clock, &mut object, &mut shown);
        assert!(fit::score(&earlier, &pinned, whole).unwrap() > 0.05);
        // A closed window adds no time: the pose stays.
        clock.pin(0.65);
        drawer.draw(&clock, &mut object, &mut shown);
        for _ in 0..5 {
            clock.tick(key, false, 0.05);
        }
        let closed = drawer.draw(&clock, &mut object, &mut shown);
        assert_eq!(closed.rgba, pinned.rgba);
        // A restart (a zone change) shows the clip's first frame.
        clock.tick(RestartKey { entries: 2, ..key }, false, 0.05);
        let restarted = drawer.draw(&clock, &mut object, &mut shown);
        clock.pin(0.0);
        let first = drawer.draw(&clock, &mut object, &mut shown);
        assert_eq!(restarted.rgba, first.rgba);
        assert!(fit::score(&first, &pinned, whole).unwrap() > 0.05);
        // The clock draws the model's bound `idle` clip: bound to `walk`, a pin shows `walk`'s pose, not the clip named
        // `idle`.
        clock.pin(0.3);
        let named = drawer.draw(&clock, &mut object, &mut shown);
        drawer.idle = walk_index;
        clock.pin(0.3);
        let walking = drawer.draw(&clock, &mut object, &mut shown);
        assert!(fit::score(&walking, &named, whole).unwrap() > 0.05);
    }
}
