//! Developer facing fit (REF-035, Q-1993): the heading, in 5° steps or those of `--fit-step`, at which the replay
//! draws an NPC most like the recorded frame of a checkpoint, for a start's `[[npc_facing]]`. The pose fit (Q-2029),
//! the cloud phase fit (Q-2037, [`super::cloud`]), the preview phase fit (Q-2040, [`super::preview_phase`]) and the
//! object effect time fit (Q-2071, [`super::object_effect`]) run from here too.
//!
//! Headings are CS radians (ARCH-111, MAP-203): about +Y, heading 0 facing +Z, positive headings turning
//! counter-clockwise seen from above; the convention of a spawn's `heading` and of `[[npc_facing]]`'s.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

use cs_engine::{assets::Result, capture::images};
use cs_render::RgbaImage;
use cs_world::entities::Kind;

use super::{
    super::render::{Renderer, ReportPasses},
    live::Live,
    model::Recording,
};
use crate::front::FrontRuntime;

/// The step between the headings tried, in degrees, without `--fit-step`.
pub(in crate::capture) const STEP_DEGREES: u32 = 5;
/// The pixels added on each side of the region the NPC's renders cover.
const PAD: u32 = 4;
/// The output header's statement of the heading convention.
pub(in crate::capture) const CONVENTION: &str = "headings are CS radians about +Y (ARCH-111, MAP-203): 0 faces +Z, \
     positive turns counter-clockwise seen from above; as a spawn's `heading` and `[[npc_facing]]` use";

/// What a developer fit finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::capture) enum FitKind {
    /// The heading an NPC is drawn at (Q-1993, `--fit-npc-facing`).
    Facing,
    /// The idle clip and frame an NPC is drawn at (Q-2029, `--fit-npc-pose`).
    Pose,
    /// The time of scroll the sky's clouds are drawn at (Q-2037, `--fit-cloud-phase`).
    CloudPhase,
    /// The time the inventory preview's `idle` clip is drawn at (Q-2040, `--fit-preview-phase`).
    PreviewPhase,
    /// The time every object effect stands at at the session's t = 0 (Q-2071, `--fit-object-effect-time`).
    ObjectEffectTime,
}

/// `--fit-npc-facing <template>[@x,z]` with `--fit-checkpoint <name>` and `--fit-step <degrees>`,
/// `--fit-npc-pose <template>[@x,z]` with `--fit-checkpoint <name>`, `--fit-cloud-phase` or `--fit-preview-phase`
/// with `--fit-checkpoint <name>` and `--fit-step <seconds>`, or `--fit-object-effect-time` with those and
/// `--fit-span <seconds>`.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::capture) struct Request {
    pub kind: FitKind,
    pub template: u32,
    /// The place [x, z] the NPC nearest to is fitted, when several of the template are held.
    pub near: Option<[f32; 2]>,
    /// The checkpoint whose recorded frame is matched; the first checkpoint when absent.
    pub checkpoint: Option<String>,
    /// The step between the headings tried, in degrees ([`STEP_DEGREES`] without `--fit-step`).
    pub step: u32,
    /// Q-2037, Q-2040: the cloud or preview phase fit's step between the times tried, in seconds, from `--fit-step`;
    /// when absent, the sky's `cloud_scroll_step` or one frame of the preview's `idle` clip. Q-2071: the object effect
    /// time fit's, the replay's frame step when absent.
    pub phase_step: Option<f64>,
    /// Q-2071: the object effect time fit's span of times tried, in seconds, from `--fit-span`; when absent,
    /// [`super::object_effect::DEFAULT_SPAN`].
    pub span: Option<f64>,
}

impl Request {
    /// `--fit-npc-facing <template>[@x,z]`.
    pub fn parse(target: &str, checkpoint: Option<String>) -> std::result::Result<Self, String> {
        Self::parse_kind(FitKind::Facing, target, checkpoint)
    }

    /// The fit's option: `--fit-npc-facing` or `--fit-npc-pose`.
    pub fn flag(&self) -> &'static str {
        self.kind.flag()
    }

    /// `--fit-npc-facing` or `--fit-npc-pose` (`kind`) `<template>[@x,z]`.
    pub fn parse_kind(
        kind: FitKind,
        target: &str,
        checkpoint: Option<String>,
    ) -> std::result::Result<Self, String> {
        let usage = || format!("{} needs <template>[@x,z], not {target:?}", kind.flag());
        let (template, near) = match target.split_once('@') {
            Some((template, near)) => (template, Some(near)),
            None => (target, None),
        };
        let template = template.trim().parse::<u32>().map_err(|_| usage())?;
        let near = near
            .map(|near| {
                let (x, z) = near.split_once(',')?;
                let [x, z] = [x, z].map(|value| value.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
                Some([x?, z?])
            })
            .map(|near| near.ok_or_else(usage))
            .transpose()?;
        if checkpoint.as_deref().is_some_and(str::is_empty) {
            return Err("--fit-checkpoint needs a checkpoint name".into());
        }
        Ok(Self {
            kind,
            template,
            near,
            checkpoint,
            step: STEP_DEGREES,
            phase_step: None,
            span: None,
        })
    }

    /// Q-2037: `--fit-cloud-phase`, at `checkpoint` or the first.
    pub fn cloud(checkpoint: Option<String>) -> std::result::Result<Self, String> {
        Self::phase(FitKind::CloudPhase, checkpoint)
    }

    /// Q-2040: `--fit-preview-phase`, at `checkpoint` or the first.
    pub fn preview(checkpoint: Option<String>) -> std::result::Result<Self, String> {
        Self::phase(FitKind::PreviewPhase, checkpoint)
    }

    /// Q-2071: `--fit-object-effect-time`, at `checkpoint` or the first.
    pub fn object_effect_time(checkpoint: Option<String>) -> std::result::Result<Self, String> {
        Self::phase(FitKind::ObjectEffectTime, checkpoint)
    }

    /// A phase fit (`kind`), at `checkpoint` or the first.
    fn phase(kind: FitKind, checkpoint: Option<String>) -> std::result::Result<Self, String> {
        if checkpoint.as_deref().is_some_and(str::is_empty) {
            return Err("--fit-checkpoint needs a checkpoint name".into());
        }
        Ok(Self {
            kind,
            template: 0,
            near: None,
            checkpoint,
            step: STEP_DEGREES,
            phase_step: None,
            span: None,
        })
    }

    /// Q-2037: `--fit-step <seconds>` of the cloud phase fit: a finite, positive number of seconds.
    pub fn cloud_step(text: &str) -> std::result::Result<f64, String> {
        Self::seconds_step(FitKind::CloudPhase, text)
    }

    /// Q-2040: `--fit-step <seconds>` of the preview phase fit: a finite, positive number of seconds.
    pub fn preview_step(text: &str) -> std::result::Result<f64, String> {
        Self::seconds_step(FitKind::PreviewPhase, text)
    }

    /// Q-2071: `--fit-step <seconds>` of the object effect time fit: a finite, positive number of seconds.
    pub fn object_effect_step(text: &str) -> std::result::Result<f64, String> {
        Self::seconds_step(FitKind::ObjectEffectTime, text)
    }

    /// Q-2071: `--fit-span <seconds>` of the object effect time fit: a finite, positive number of seconds.
    pub fn span(text: &str) -> std::result::Result<f64, String> {
        Self::seconds(FitKind::ObjectEffectTime, "--fit-span", text)
    }

    /// Q-2037, Q-2040: `--fit-step <seconds>` of the phase fit `kind`: a finite, positive number of seconds.
    fn seconds_step(kind: FitKind, text: &str) -> std::result::Result<f64, String> {
        Self::seconds(kind, "--fit-step", text)
    }

    /// The value of `option` with the fit `kind`: a finite, positive number of seconds.
    fn seconds(kind: FitKind, option: &str, text: &str) -> std::result::Result<f64, String> {
        text.trim()
            .parse::<f64>()
            .ok()
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            .ok_or_else(|| {
                format!(
                    "{option} with {} needs a positive number of seconds, not {text:?}",
                    kind.flag()
                )
            })
    }

    /// `--fit-step <degrees>`: a whole number of degrees from 1 to 90 that divides 360, so the headings tried stay a
    /// grid from 0°.
    pub fn step(text: &str) -> std::result::Result<u32, String> {
        text.trim()
            .parse::<u32>()
            .ok()
            .filter(|step| (1..=90).contains(step) && 360 % step == 0)
            .ok_or_else(|| {
                format!(
                    "--fit-step needs a whole number of degrees from 1 to 90 that divides 360, not {text:?}"
                )
            })
    }
}

impl FitKind {
    /// The fit's option.
    pub fn flag(self) -> &'static str {
        match self {
            Self::Facing => "--fit-npc-facing",
            Self::Pose => "--fit-npc-pose",
            Self::CloudPhase => "--fit-cloud-phase",
            Self::PreviewPhase => "--fit-preview-phase",
            Self::ObjectEffectTime => "--fit-object-effect-time",
        }
    }

    /// The fit's name in messages.
    pub fn name(self) -> &'static str {
        match self {
            Self::Facing => "facing fit",
            Self::Pose => "pose fit",
            Self::CloudPhase => "cloud phase fit",
            Self::PreviewPhase => "preview phase fit",
            Self::ObjectEffectTime => "object effect time fit",
        }
    }
}

/// The headings tried at `step` degrees: 0°, `step`°, …, up to 360° less a step, each with its CS radians.
pub(in crate::capture) fn headings(step: u32) -> impl Iterator<Item = (u32, f64)> {
    (0..360)
        .step_by(step as usize)
        .map(|degrees| (degrees, f64::from(degrees).to_radians()))
}

/// A pixel rectangle: `x`, `y` its first column and row, `width` × `height` its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::capture) struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Region {
    /// The smallest region holding `self` (when any) and every pixel at which `image` differs from `base` in a colour
    /// channel; `None` when neither has a pixel. Images of different sizes add nothing.
    pub fn grow(this: Option<Self>, base: &RgbaImage, image: &RgbaImage) -> Option<Self> {
        let mut bounds = this.map(|region| {
            [
                region.x,
                region.y,
                region.x + region.width - 1,
                region.y + region.height - 1,
            ]
        });
        if [base.width, base.height] == [image.width, image.height] {
            let width = base.width as usize;
            let pixels = base
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(image.rgba.as_chunks::<4>().0);
            for (index, (a, b)) in pixels.enumerate() {
                if a[..3] != b[..3] {
                    let [x, y] = [(index % width) as u32, (index / width) as u32];
                    bounds = Some(bounds.map_or([x, y, x, y], |[x0, y0, x1, y1]| {
                        [x0.min(x), y0.min(y), x1.max(x), y1.max(y)]
                    }));
                }
            }
        }
        bounds.map(|[x0, y0, x1, y1]| Self {
            x: x0,
            y: y0,
            width: x1 - x0 + 1,
            height: y1 - y0 + 1,
        })
    }

    /// The region grown by `pad` pixels on each side, within a `width` × `height` image.
    pub fn padded(self, pad: u32, width: u32, height: u32) -> Self {
        let x = self.x.saturating_sub(pad);
        let y = self.y.saturating_sub(pad);
        let right = (self.x + self.width).saturating_add(pad).min(width);
        let bottom = (self.y + self.height).saturating_add(pad).min(height);
        Self {
            x,
            y,
            width: right.saturating_sub(x),
            height: bottom.saturating_sub(y),
        }
    }

    /// Each row of the region, as (row, first column).
    fn rows(self) -> impl Iterator<Item = (usize, usize)> {
        let x = self.x as usize;
        (self.y..self.y + self.height).map(move |y| (y as usize, x))
    }
}

/// The mean absolute difference per colour channel (RGB, 0 to 255) between `a` and `b` over `region`; lower is
/// closer. Alpha is not compared, as a recorded frame's carries nothing (REF-034, Q-1970).
pub(in crate::capture) fn score(a: &RgbaImage, b: &RgbaImage, region: Region) -> Result<f64> {
    if [a.width, a.height] != [b.width, b.height] {
        return Err(format!(
            "the recorded frame is {} × {}, the run's {} × {}",
            b.width, b.height, a.width, a.height
        )
        .into());
    }
    if region.width == 0
        || region.height == 0
        || region.x + region.width > a.width
        || region.y + region.height > a.height
    {
        return Err("the fit region is empty or outside the frame".into());
    }
    let mut sum = 0_u64;
    for (y, x) in region.rows() {
        let start = (y * a.width as usize + x) * 4;
        let end = start + region.width as usize * 4;
        let (Some(a), Some(b)) = (a.rgba.get(start..end), b.rgba.get(start..end)) else {
            return Err("the fit region is outside the frame".into());
        };
        for (a, b) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
            for channel in 0..3 {
                if let (Some(&a), Some(&b)) = (a.get(channel), b.get(channel)) {
                    sum += u64::from(a.abs_diff(b));
                }
            }
        }
    }
    Ok(sum as f64 / (f64::from(region.width) * f64::from(region.height) * 3.0))
}

/// The best and second-best scored headings (degrees, score): the lowest scores, the smaller heading first on a tie.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::capture) struct Ranking {
    pub best: (u32, f64),
    pub second: Option<(u32, f64)>,
}

impl Ranking {
    pub fn of(scores: &[(u32, f64)]) -> Option<Self> {
        let mut sorted = scores.to_vec();
        sorted.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let mut sorted = sorted.into_iter();
        Some(Self {
            best: sorted.next()?,
            second: sorted.next(),
        })
    }

    /// How much worse the second-best score is than the best.
    pub fn margin(self) -> Option<f64> {
        self.second.map(|(_, second)| second - self.best.1)
    }

    /// The output's final line.
    pub fn line(self) -> String {
        let (degrees, score) = self.best;
        let mut line = format!(
            "best: {degrees} {:.6} score {score:.4}",
            f64::from(degrees).to_radians()
        );
        if let (Some((degrees, score)), Some(margin)) = (self.second, self.margin()) {
            let _ = write!(
                line,
                " second: {degrees} {:.6} score {score:.4} margin {margin:.4}",
                f64::from(degrees).to_radians()
            );
        }
        line
    }
}

/// The entities of `entities` (ID, kind, template and displayed [x, z]) that are NPCs or monsters of `template`.
pub(in crate::capture) fn of_template(
    entities: impl IntoIterator<Item = (u32, Kind, u32, [f32; 2])>,
    template: u32,
) -> Vec<(u32, [f32; 2])> {
    entities
        .into_iter()
        .filter(|&(_, kind, of, _)| kind.is_npc() && of == template)
        .map(|(id, _, _, at)| (id, at))
        .collect()
}

/// The NPC fitted of `held` (each NPC of `template` with its [x, z]): the one nearest `near`, the lower ID on a tie;
/// without `near`, the only one.
pub(in crate::capture) fn pick(
    template: u32,
    held: &[(u32, [f32; 2])],
    near: Option<[f32; 2]>,
) -> std::result::Result<u32, String> {
    pick_for(FitKind::Facing.flag(), template, held, near)
}

/// [`pick`] for the fit whose option is `flag`.
pub(in crate::capture) fn pick_for(
    flag: &str,
    template: u32,
    held: &[(u32, [f32; 2])],
    near: Option<[f32; 2]>,
) -> std::result::Result<u32, String> {
    let places = || {
        held.iter()
            .map(|(id, [x, z])| format!("{id} at {x},{z}"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    match (held, near) {
        ([], _) => Err(format!("no NPC of template {template} is held")),
        ([(id, _)], None) => Ok(*id),
        (_, None) => Err(format!(
            "{} NPCs of template {template} are held ({}): give {flag} {template}@x,z",
            held.len(),
            places()
        )),
        (_, Some([x, z])) => held
            .iter()
            .map(|&(id, [ex, ez])| (id, (ex - x).hypot(ez - z)))
            .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)))
            .map(|(id, _)| id)
            .ok_or_else(|| format!("no NPC of template {template} is held")),
    }
}

/// The side-by-side crop: `region` of `left` beside `region` of `right`, with a 2-pixel black gap between them.
pub(in crate::capture) fn side_by_side(left: &RgbaImage, right: &RgbaImage, region: Region) -> RgbaImage {
    const GAP: u32 = 2;
    let width = region.width * 2 + GAP;
    let mut rgba = vec![0; (width * region.height * 4) as usize];
    for (row, (y, x)) in region.rows().enumerate() {
        for (column, image) in [(0, left), (region.width + GAP, right)] {
            let start = (y * image.width as usize + x) * 4;
            let to = (row * width as usize + column as usize) * 4;
            let length = region.width as usize * 4;
            if let (Some(from), Some(to)) = (
                image.rgba.get(start..start + length),
                rgba.get_mut(to..to + length),
            ) {
                to.copy_from_slice(from);
            }
        }
    }
    for [_, _, _, alpha] in rgba.as_chunks_mut::<4>().0 {
        *alpha = 255;
    }
    RgbaImage {
        width,
        height: region.height,
        rgba,
    }
}

/// The fit a replay runs at its checkpoint's frame, and whether it has run.
#[derive(Debug)]
pub(super) struct Fit {
    request: Request,
    /// The checkpoint whose recorded frame is matched.
    pub checkpoint: String,
    /// The folder the best render and the crop are written to.
    out: PathBuf,
    pub done: bool,
    /// Q-2029: the start's `[[npc_facing]]` entries (template and `at`), which the pose fit notes its NPC's facing
    /// from.
    pub faced: Vec<(u32, [f32; 2])>,
}

impl Fit {
    pub fn new(request: &Request, recording: &Recording, out: &Path) -> Result<Self> {
        let names = || {
            recording
                .checkpoints
                .iter()
                .map(|checkpoint| format!("{:?}", checkpoint.name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let checkpoint = match &request.checkpoint {
            Some(name) => recording
                .checkpoints
                .iter()
                .find(|checkpoint| checkpoint.name == *name)
                .ok_or_else(|| {
                    format!(
                        "--fit-checkpoint {name:?} is not a checkpoint of the capture ({})",
                        names()
                    )
                })?,
            None => recording
                .checkpoints
                .first()
                .ok_or_else(|| format!("the capture has no checkpoint for the {}", request.kind.name()))?,
        };
        Ok(Self {
            request: request.clone(),
            checkpoint: checkpoint.name.clone(),
            out: out.to_owned(),
            done: false,
            faced: recording
                .manifest
                .session
                .start
                .npc_facing
                .iter()
                .map(|facing| (facing.template, facing.at))
                .collect(),
        })
    }

    /// The fit's request.
    pub fn request(&self) -> &Request {
        &self.request
    }

    /// The folder the best render and the crop are written to.
    pub fn out(&self) -> &Path {
        &self.out
    }

    /// The replay's outcome with the fit: it has run, or the checkpoint was never compared.
    pub fn finish(&self) -> Result<bool> {
        if self.done {
            Ok(true)
        } else {
            Err(format!(
                "the {}'s checkpoint {:?} was never compared, so nothing was fitted",
                self.request.kind.name(),
                self.checkpoint
            )
            .into())
        }
    }
}

/// What [`sweep`] found: the region scored, each heading's score, the best draw and the heading the character was
/// drawn at before.
pub(in crate::capture) struct Sweep {
    pub region: Region,
    pub scores: Vec<(u32, f64)>,
    pub best: RgbaImage,
    pub drawn: f32,
    /// Whether the frame drawn again at the character's own heading afterwards is the frame first drawn.
    pub repeatable: bool,
}

/// Draws the frame `front` stands at, at `time`, with the character `id` at each heading of [`headings`] at `step`
/// degrees, and scores
/// each draw against `reference` over the region the character's draws cover (every pixel any heading's draw changes,
/// padded by [`PAD`] pixels). Only the character's drawn heading changes, and it is drawn at its own heading again
/// afterwards. `None` when no heading draws the frame differently.
pub(in crate::capture) fn sweep(
    front: &mut FrontRuntime,
    renderer: &mut Renderer,
    id: u32,
    time: f64,
    reference: &RgbaImage,
    step: u32,
) -> Result<Option<Sweep>> {
    let mut draw = |heading: Option<f32>| -> Result<(RgbaImage, Option<f32>)> {
        let drawn = match heading {
            Some(heading) => Some(
                renderer
                    .scene
                    .session_draw_heading(id, heading)
                    .ok_or_else(|| format!("character {id} is not drawn, so it cannot be turned"))?,
            ),
            None => None,
        };
        let image = renderer
            .frame_with_categories(front, None, time, time, false, ReportPasses::default())?
            .image;
        Ok((image, drawn))
    };
    let (first, _) = draw(None)?;
    let mut drawn = None;
    let mut region = None;
    let mut base = None::<RgbaImage>;
    for (_, radians) in headings(step) {
        let (image, before) = draw(Some(radians as f32))?;
        drawn = drawn.or(before);
        match &base {
            Some(base) => region = Region::grow(region, base, &image),
            None => base = Some(image),
        }
    }
    let drawn = drawn.ok_or("no heading was drawn")?;
    let Some(region) = region.map(|region| region.padded(PAD, first.width, first.height)) else {
        draw(Some(drawn))?;
        return Ok(None);
    };
    let mut scores = Vec::new();
    let mut best = None::<(f64, RgbaImage)>;
    for (degrees, radians) in headings(step) {
        let (image, _) = draw(Some(radians as f32))?;
        let scored = score(&image, reference, region)?;
        scores.push((degrees, scored));
        if best.as_ref().is_none_or(|(best, _)| scored < *best) {
            best = Some((scored, image));
        }
    }
    let (again, _) = draw(Some(drawn))?;
    let (_, best) = best.ok_or("no heading was drawn")?;
    Ok(Some(Sweep {
        region,
        scores,
        best,
        drawn,
        repeatable: again.rgba == first.rgba,
    }))
}

/// Runs `fit` on the frame `live` stands at, drawn at `time` and compared with the recorded `frame`. The facing fit
/// ([`run_facing`]), the pose fit ([`super::pose::run_fit`]), the cloud phase fit ([`super::cloud::run_fit`]), the
/// preview phase fit ([`super::preview_phase::run_fit`]) or the object effect time fit
/// ([`super::object_effect::run_fit`]).
pub(super) fn run(live: &mut Live<'_>, fit: &Fit, time: f64, frame: &Path) -> Result<()> {
    match fit.request.kind {
        FitKind::Facing => run_facing(live, fit, time, frame),
        FitKind::Pose => super::pose::run_fit(live, fit, time, frame),
        FitKind::CloudPhase => super::cloud::run_fit(live, fit, time, frame),
        FitKind::PreviewPhase => super::preview_phase::run_fit(live, fit, time, frame),
        FitKind::ObjectEffectTime => super::object_effect::run_fit(live, fit, time, frame),
    }
}

/// Runs the facing fit `fit` on the frame `live` stands at, drawn at `time` and compared with the recorded `frame`:
/// finds the NPC, [`sweep`]s its heading, prints each heading's score and the best, and writes the best draw and the
/// crop.
fn run_facing(live: &mut Live<'_>, fit: &Fit, time: f64, frame: &Path) -> Result<()> {
    let Request {
        template, near, step, ..
    } = fit.request;
    let store = live
        .front
        .world_entities()
        .ok_or("the facing fit's checkpoint shows no world")?;
    let held = of_template(
        store.entities().map(|entity| {
            let place = entity.motion.displayed.position;
            (entity.id, entity.kind, entity.template, [place.x, place.z])
        }),
        template,
    );
    let id = pick(template, &held, near)?;
    let entity = store.get(id).ok_or("the fitted NPC left")?;
    let place = entity.motion.displayed.position;
    let turns = entity.traits.turns;
    let not_in_view = format!(
        "NPC {id} of template {template} at {},{} is not in view at checkpoint {:?} ({time} s)",
        place.x, place.z, fit.checkpoint
    );
    if live.renderer.scene.session_entity_point(entity).is_none() {
        return Err(not_in_view.into());
    }
    let (reference, _) = images::read_png(frame)
        .map_err(|error| format!("could not read the recorded frame {}: {error}", frame.display()))?;
    let Sweep {
        region,
        scores,
        best,
        drawn,
        repeatable,
    } = sweep(&mut live.front, &mut live.renderer, id, time, &reference, step)?
        .ok_or_else(|| format!("{not_in_view}: no heading draws it differently"))?;
    let ranking = Ranking::of(&scores).ok_or("no heading was scored")?;
    let best_file = fit.out.join(format!("fit-npc-facing-{template}-best.png"));
    let crop_file = fit.out.join(format!("fit-npc-facing-{template}-crop.png"));
    images::write_png(&best_file, &best)?;
    images::write_png(&crop_file, &side_by_side(&reference, &best, region))?;
    println!(
        "facing fit (Q-1993): NPC {id} of template {template} at {},{}, drawn by the replay at {drawn:.6}; \
         checkpoint {:?} at {time} s, recorded frame {}",
        place.x,
        place.z,
        fit.checkpoint,
        frame.display()
    );
    println!("{CONVENTION}");
    println!(
        "region: x {} to {}, y {} to {} ({} × {} px): the pixels any heading's draw changes, padded by {PAD} px; \
         score: mean absolute difference per RGB channel (0 to 255) over the region, lower is better",
        region.x,
        region.x + region.width - 1,
        region.y,
        region.y + region.height - 1,
        region.width,
        region.height
    );
    if !turns {
        println!("note: the template's looks row does not turn (MAP-231)");
    }
    if !repeatable {
        println!(
            "note: the frame drawn again at the NPC's own heading is not its first draw: scores carry noise"
        );
    }
    println!("degrees radians score");
    for (degrees, scored) in &scores {
        println!("{degrees:>3} {:.6} {scored:.4}", f64::from(*degrees).to_radians());
    }
    println!("best render: {}", best_file.display());
    println!("crop (recording | best): {}", crop_file.display());
    println!("{}", ranking.line());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32, fill: [u8; 4]) -> RgbaImage {
        RgbaImage {
            width,
            height,
            rgba: fill.repeat((width * height) as usize),
        }
    }

    fn set(image: &mut RgbaImage, [x, y]: [u32; 2], pixel: [u8; 4]) {
        let start = ((y * image.width + x) * 4) as usize;
        image.rgba[start..start + 4].copy_from_slice(&pixel);
    }

    /// Q-1993: the fit tries 72 headings, 0° to 355° in 5° steps, each in CS radians.
    #[test]
    fn q1993_headings_are_72_five_degree_steps_in_radians() {
        let all: Vec<_> = headings(STEP_DEGREES).collect();
        assert_eq!(all.len(), 72);
        assert_eq!(all[0], (0, 0.0));
        assert_eq!(all[1].0, 5);
        assert!((all[1].1 - 5.0_f64.to_radians()).abs() < 1e-12);
        assert_eq!(all[71].0, 355);
        assert_eq!(format!("{:.6}", all[18].1), "1.570796");
    }

    /// Q-1993: `--fit-step 1` tries 360 headings, 0° to 359° in 1° steps; `--fit-step 90` the four quarters. Each
    /// stays on the grid from 0°.
    #[test]
    fn q1993_fit_step_sets_the_heading_grid() {
        let all: Vec<_> = headings(1).collect();
        assert_eq!(all.len(), 360);
        assert_eq!((all[0].0, all[1].0, all[359].0), (0, 1, 359));
        assert!((all[90].1 - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
        let quarters: Vec<_> = headings(90).map(|(degrees, _)| degrees).collect();
        assert_eq!(quarters, [0, 90, 180, 270]);
    }

    /// Q-1993: `--fit-step` takes a whole number of degrees from 1 to 90 that divides 360.
    #[test]
    fn q1993_fit_step_is_a_whole_divisor_of_360_up_to_90() {
        for (text, step) in [("1", 1), ("5", 5), (" 15 ", 15), ("45", 45), ("90", 90)] {
            assert_eq!(Request::step(text), Ok(step), "{text:?}");
        }
        for bad in ["0", "7", "120", "180", "360", "-5", "2.5", "five", ""] {
            assert_eq!(
                Request::step(bad),
                Err(format!(
                    "--fit-step needs a whole number of degrees from 1 to 90 that divides 360, not {bad:?}"
                )),
                "{bad:?}"
            );
        }
    }

    /// Q-1993: `--fit-npc-facing <template>[@x,z]` and `--fit-checkpoint`.
    #[test]
    fn q1993_parses_the_template_and_its_place() {
        assert_eq!(
            Request::parse("7", None).unwrap(),
            Request {
                kind: FitKind::Facing,
                template: 7,
                near: None,
                checkpoint: None,
                step: STEP_DEGREES,
                phase_step: None,
                span: None,
            }
        );
        assert_eq!(
            Request::parse("12@-10.5,30", Some("arrival".into())).unwrap(),
            Request {
                kind: FitKind::Facing,
                template: 12,
                near: Some([-10.5, 30.0]),
                checkpoint: Some("arrival".into()),
                step: STEP_DEGREES,
                phase_step: None,
                span: None,
            }
        );
        for bad in ["", "x", "7@", "7@1", "7@1,z", "7@1,inf", "-1", "7@1,2,3"] {
            assert!(Request::parse(bad, None).is_err(), "{bad:?}");
        }
        assert!(Request::parse("7", Some(String::new())).is_err());
    }

    /// Q-2029: `--fit-npc-pose <template>[@x,z]` and `--fit-checkpoint`, read as the facing fit's; its errors name its
    /// own option.
    #[test]
    fn q2029_parses_the_pose_fits_template_and_place() {
        assert_eq!(
            Request::parse_kind(FitKind::Pose, "12@-10.5,30", Some("shop".into())).unwrap(),
            Request {
                kind: FitKind::Pose,
                template: 12,
                near: Some([-10.5, 30.0]),
                checkpoint: Some("shop".into()),
                step: STEP_DEGREES,
                phase_step: None,
                span: None,
            }
        );
        assert_eq!(
            Request::parse_kind(FitKind::Pose, "seven", None),
            Err("--fit-npc-pose needs <template>[@x,z], not \"seven\"".into())
        );
        assert_eq!(
            pick_for("--fit-npc-pose", 7, &[(1, [0.0, 0.0]), (2, [1.0, 1.0])], None),
            Err("2 NPCs of template 7 are held (1 at 0,0; 2 at 1,1): give --fit-npc-pose 7@x,z".into())
        );
    }

    /// Q-2037: `--fit-cloud-phase` takes `--fit-checkpoint` as the NPC fits do; its `--fit-step` is a positive number
    /// of seconds.
    #[test]
    fn q2037_parses_the_cloud_phase_fits_checkpoint_and_step() {
        assert_eq!(
            Request::cloud(Some("select".into())).unwrap(),
            Request {
                kind: FitKind::CloudPhase,
                template: 0,
                near: None,
                checkpoint: Some("select".into()),
                step: STEP_DEGREES,
                phase_step: None,
                span: None,
            }
        );
        assert_eq!(Request::cloud(None).unwrap().flag(), "--fit-cloud-phase");
        assert!(Request::cloud(Some(String::new())).is_err());
        for (text, step) in [("0.05", 0.05), (" 1 ", 1.0), ("2.5", 2.5), ("1e-3", 0.001)] {
            assert_eq!(Request::cloud_step(text), Ok(step), "{text:?}");
        }
        for bad in ["0", "-0.05", "inf", "NaN", "five", ""] {
            assert_eq!(
                Request::cloud_step(bad),
                Err(format!(
                    "--fit-step with --fit-cloud-phase needs a positive number of seconds, not {bad:?}"
                )),
                "{bad:?}"
            );
        }
    }

    /// Q-2040: `--fit-preview-phase` takes `--fit-checkpoint` as the other fits do; its `--fit-step` is a positive
    /// number of seconds, as the cloud phase fit's.
    #[test]
    fn q2040_parses_the_preview_phase_fits_checkpoint_and_step() {
        assert_eq!(
            Request::preview(Some("inventory".into())).unwrap(),
            Request {
                kind: FitKind::PreviewPhase,
                template: 0,
                near: None,
                checkpoint: Some("inventory".into()),
                step: STEP_DEGREES,
                phase_step: None,
                span: None,
            }
        );
        assert_eq!(Request::preview(None).unwrap().flag(), "--fit-preview-phase");
        assert_eq!(FitKind::PreviewPhase.name(), "preview phase fit");
        assert!(Request::preview(Some(String::new())).is_err());
        assert_eq!(Request::preview_step("0.025"), Ok(0.025));
        for bad in ["0", "-1", "inf", "x"] {
            assert_eq!(
                Request::preview_step(bad),
                Err(format!(
                    "--fit-step with --fit-preview-phase needs a positive number of seconds, not {bad:?}"
                )),
                "{bad:?}"
            );
        }
    }

    /// Q-2071: `--fit-object-effect-time` takes `--fit-checkpoint` as the other fits do; its `--fit-step` and
    /// `--fit-span` are positive numbers of seconds.
    #[test]
    fn q2071_parses_the_object_effect_time_fits_checkpoint_step_and_span() {
        assert_eq!(
            Request::object_effect_time(Some("forge".into())).unwrap(),
            Request {
                kind: FitKind::ObjectEffectTime,
                template: 0,
                near: None,
                checkpoint: Some("forge".into()),
                step: STEP_DEGREES,
                phase_step: None,
                span: None,
            }
        );
        assert_eq!(
            Request::object_effect_time(None).unwrap().flag(),
            "--fit-object-effect-time"
        );
        assert_eq!(FitKind::ObjectEffectTime.name(), "object effect time fit");
        assert!(Request::object_effect_time(Some(String::new())).is_err());
        assert_eq!(Request::object_effect_step("0.05"), Ok(0.05));
        assert_eq!(Request::span(" 90 "), Ok(90.0));
        assert_eq!(Request::span("12.5"), Ok(12.5));
        for bad in ["0", "-1", "inf", "NaN", "x", ""] {
            assert_eq!(
                Request::object_effect_step(bad),
                Err(format!(
                    "--fit-step with --fit-object-effect-time needs a positive number of seconds, not {bad:?}"
                )),
                "{bad:?}"
            );
            assert_eq!(
                Request::span(bad),
                Err(format!(
                    "--fit-span with --fit-object-effect-time needs a positive number of seconds, not {bad:?}"
                )),
                "{bad:?}"
            );
        }
    }

    /// Q-1993: the region is every pixel at which a draw differs from the first, in any colour channel.
    #[test]
    fn q1993_region_takes_in_every_changed_pixel() {
        let base = image(10, 8, [10, 20, 30, 255]);
        let mut one = base.clone();
        set(&mut one, [2, 3], [11, 20, 30, 255]);
        let mut two = base.clone();
        set(&mut two, [6, 1], [10, 20, 31, 255]);
        // Alpha alone is no change.
        set(&mut two, [9, 7], [10, 20, 30, 0]);
        assert_eq!(Region::grow(None, &base, &base), None);
        let region = Region::grow(None, &base, &one);
        assert_eq!(
            region,
            Some(Region {
                x: 2,
                y: 3,
                width: 1,
                height: 1
            })
        );
        assert_eq!(
            Region::grow(region, &base, &two),
            Some(Region {
                x: 2,
                y: 1,
                width: 5,
                height: 3
            })
        );
        let region = Region::grow(region, &base, &two).unwrap();
        assert_eq!(
            region.padded(4, 10, 8),
            Region {
                x: 0,
                y: 0,
                width: 10,
                height: 8
            }
        );
        assert_eq!(
            region.padded(1, 10, 8),
            Region {
                x: 1,
                y: 0,
                width: 7,
                height: 5
            }
        );
    }

    /// Q-1993: the score is the mean absolute difference per RGB channel over the region alone.
    #[test]
    fn q1993_score_is_the_mean_channel_difference_over_the_region() {
        let a = image(4, 4, [100, 100, 100, 255]);
        let mut b = image(4, 4, [100, 100, 100, 0]);
        // Inside the region: 30 + 0 + 6 over 2 pixels × 3 channels.
        set(&mut b, [1, 1], [70, 100, 106, 0]);
        // Outside it.
        set(&mut b, [3, 3], [0, 0, 0, 0]);
        let region = Region {
            x: 1,
            y: 1,
            width: 2,
            height: 1,
        };
        assert!((score(&a, &b, region).unwrap() - 6.0).abs() < 1e-12);
        assert_eq!(
            score(
                &a,
                &a,
                Region {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4
                }
            )
            .unwrap(),
            0.0
        );
        assert!(score(&a, &image(4, 3, [0; 4]), region).is_err());
        assert!(
            score(
                &a,
                &b,
                Region {
                    x: 3,
                    y: 0,
                    width: 2,
                    height: 1
                }
            )
            .is_err()
        );
    }

    /// Q-1993: the best is the lowest score, the second the next, the margin their difference.
    #[test]
    fn q1993_ranks_the_best_and_second_best_headings() {
        let ranking = Ranking::of(&[(0, 9.0), (5, 2.5), (10, 4.0), (15, 2.5), (20, 3.0)]).unwrap();
        assert_eq!(ranking.best, (5, 2.5));
        assert_eq!(ranking.second, Some((15, 2.5)));
        assert_eq!(ranking.margin(), Some(0.0));
        let ranking = Ranking::of(&[(0, 9.0), (90, 1.0), (180, 3.5)]).unwrap();
        assert_eq!(ranking.best, (90, 1.0));
        assert_eq!(ranking.second, Some((180, 3.5)));
        assert_eq!(
            ranking.line(),
            "best: 90 1.570796 score 1.0000 second: 180 3.141593 score 3.5000 margin 2.5000"
        );
        assert_eq!(Ranking::of(&[]), None);
    }

    /// Q-1993: the fitted NPC is of the template, an NPC or monster, the nearest to the place given; without a place,
    /// the only one.
    #[test]
    fn q1993_picks_the_npc_of_the_template_nearest_the_place() {
        let held = of_template(
            [
                (1, Kind::Npc, 7, [0.0, 0.0]),
                (2, Kind::Monster, 7, [10.0, 10.0]),
                (3, Kind::Npc, 8, [1.0, 1.0]),
                (4, Kind::Player, 7, [2.0, 2.0]),
                (5, Kind::Item, 7, [3.0, 3.0]),
            ],
            7,
        );
        assert_eq!(held, [(1, [0.0, 0.0]), (2, [10.0, 10.0])]);
        assert_eq!(pick(7, &held, Some([9.0, 8.0])), Ok(2));
        assert_eq!(pick(7, &held, Some([1.0, -1.0])), Ok(1));
        assert!(pick(7, &held, None).is_err());
        assert_eq!(pick(7, &held[..1], None), Ok(1));
        assert!(pick(9, &[], Some([0.0, 0.0])).is_err());
    }

    /// Q-1993: the crop sets the region of the recording beside the region of the best draw.
    #[test]
    fn q1993_crop_sets_the_recording_beside_the_best_draw() {
        let mut left = image(5, 4, [1, 1, 1, 0]);
        let mut right = image(5, 4, [2, 2, 2, 255]);
        set(&mut left, [1, 2], [9, 9, 9, 0]);
        set(&mut right, [2, 2], [8, 8, 8, 255]);
        let region = Region {
            x: 1,
            y: 2,
            width: 2,
            height: 1,
        };
        let crop = side_by_side(&left, &right, region);
        assert_eq!([crop.width, crop.height], [6, 1]);
        assert_eq!(
            crop.rgba,
            [
                [9, 9, 9, 255],
                [1, 1, 1, 255],
                [0, 0, 0, 255],
                [0, 0, 0, 255],
                [2, 2, 2, 255],
                [8, 8, 8, 255]
            ]
            .concat()
        );
    }
}
