//! Q-2029 (REF-033): the start's `[[npc_pose]]` entries, the measured idle poses of the NPCs whose idle the
//! recording's client drew at random. The replay's setup finds each entry's NPC: a start placement of its template
//! within 0.5 m of its `at`, else its spawn row, as a facing's (Q-1993). Its client pins that NPC's `idle` to the
//! entry's clip from world entry, played alone with no draws, and phased so that the NPC shows the entry's frame in the
//! frame the report compares at the checkpoint. Every other NPC keeps its draws.
//!
//! The developer pose fit (REF-035) finds the clip and frame: in that same compared frame it draws the NPC at every
//! whole frame of each of its idle row's clips and scores each draw against the recorded frame, as the facing fit
//! scores headings. A fitted clip and frame pinned so draws the fit's render of them.

use std::{fmt::Write as _, path::Path};

use cs_engine::{assets::Result, capture::images};
use cs_formats::character::ClipTable;
use cs_render::RgbaImage;
use cs_server::content::ContentBundle;
use cs_world::{
    animation::Controller,
    entities::{EntityStore, anim::IdlePin},
};

use super::{
    super::render::{Renderer, ReportPasses},
    facing::{MATCH_METRES, Named, named_npc, placed_npcs},
    fit::{self, Fit, Ranking, Region},
    live::Live,
    model::Recording,
    setup::ZoneGround,
    start::Start,
};
use crate::front::FrontRuntime;

/// The pixels added on each side of the region the NPC's draws cover.
const PAD: u32 = 4;

/// What the setup found for the start's entries: the point [x, z] each entry's NPC stands at (its placement's place
/// or its spawn row's fixed point), in entry order, and a setup note per entry.
pub(super) struct Rows {
    pub points: Vec<[f32; 2]>,
    pub notes: Vec<String>,
}

/// The name an entry goes by in notes and errors.
fn entry_name(index: usize, template: u32, [x, z]: [f32; 2]) -> String {
    format!(
        "session.start.npc_pose entry {} (template {template} at [{x}, {z}])",
        index + 1
    )
}

/// Q-2029: matches each `[[npc_pose]]` entry of `start` to the NPC its `at` names ([`named_npc`], Q-2032), as an
/// `[[npc_facing]]` entry is matched: a start placement's NPC placed within 0.5 m of it on `ground` (the start
/// zone's, where the start places NPCs), else the start zone's spawn row of its template whose fixed point is. An
/// entry that matches no such NPC, or more than one, or one an earlier entry poses, is a setup error naming the entry.
/// `None` when the start has no entries.
pub(super) fn npc_poses(
    content: &ContentBundle,
    start: &Start,
    ground: Option<&ZoneGround>,
) -> Result<Option<Rows>> {
    if start.npc_pose.is_empty() {
        return Ok(None);
    }
    let zone = super::server::zone_id(content, &start.character.zone)?;
    let hosted = content
        .hosted_zones
        .get(&zone)
        .ok_or_else(|| format!("session.start.npc_pose: the replay zone {zone} is not hosted (Q-2029)"))?;
    let placed = placed_npcs(start, ground);
    let mut posed: Vec<Named<'_>> = Vec::new();
    let mut points = Vec::new();
    let mut notes = Vec::new();
    for (index, pose) in start.npc_pose.iter().enumerate() {
        let entry = entry_name(index, pose.template, pose.at);
        let named = named_npc(
            &placed,
            (&hosted.data.spawns, zone),
            pose.template,
            pose.at,
            &entry,
            "Q-2029",
        )?;
        let what = named.describe(zone);
        if posed.iter().any(|earlier| earlier.same(&named)) {
            return Err(format!("{entry}: {what} is posed by an earlier entry (Q-2029)").into());
        }
        let checkpoint = pose.checkpoint.as_ref().map_or_else(
            || "the capture's first checkpoint".to_owned(),
            |name| format!("checkpoint {name:?}"),
        );
        notes.push(format!(
            "{entry}: {what} plays clip {} of its idle binding alone, with no draws, showing frame {} in the frame \
             compared at {checkpoint} (Q-2029)",
            pose.clip, pose.frame
        ));
        points.push(named.point());
        posed.push(named);
    }
    Ok(Some(Rows { points, notes }))
}

/// One pin the replay's client holds: an `[[npc_pose]]` entry with its NPC's place and its checkpoint's time.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::capture) struct Pin {
    /// The entry's name in notes and errors.
    pub name: String,
    pub template: u32,
    /// The NPC's place [x, z]: its spawn row's fixed point where the replay's setup found it, else the entry's `at`.
    pub point: [f32; 2],
    /// The index into the clip list of the NPC's `idle` binding row.
    pub variant: u16,
    /// The frame shown at the checkpoint, counted from the clip's first frame.
    pub frame: f32,
    /// The checkpoint's name.
    pub checkpoint: String,
    /// The checkpoint's recorded time.
    pub t: f64,
}

/// A pin with the NPC it holds and the tick its checkpoint is compared at.
#[derive(Debug)]
struct Held {
    pin: Pin,
    /// The tick the report compares the checkpoint's first frame at, once it has scheduled it; until then the
    /// checkpoint's time on the replay's clock, once the clock places it.
    due: Option<u64>,
    /// Whether `due` is the report's: the tick it compares the checkpoint at.
    compared: bool,
    /// The NPC pinned, while the store holds it.
    id: Option<u32>,
    /// Whether the NPC's look was checked against the pin.
    checked: bool,
    /// Whether the NPC's pose at the checkpoint was noted.
    noted: bool,
}

/// Q-2029: the replay's pins and where its clock stands.
#[derive(Debug)]
pub(in crate::capture) struct Poses {
    held: Vec<Held>,
    /// The replay's current tick, once its timeline runs.
    tick: Option<u64>,
    /// The session rate, ticks per second.
    rate: f64,
}

impl Poses {
    pub fn new(pins: Vec<Pin>, rate: f64) -> Self {
        Self {
            held: pins
                .into_iter()
                .map(|pin| Held {
                    pin,
                    due: None,
                    compared: false,
                    id: None,
                    checked: false,
                    noted: false,
                })
                .collect(),
            tick: None,
            rate,
        }
    }

    /// The pins of `recording`'s start: each entry with the place `points` gives it (the setup's spawn rows, by entry)
    /// or its own `at`, and its checkpoint, the capture's first when it names none. A checkpoint the capture does not
    /// have is a setup error. `None` when the start has no entries.
    pub(super) fn of(recording: &Recording, points: Option<&[[f32; 2]]>) -> Result<Option<Self>> {
        let start = &recording.manifest.session.start;
        if start.npc_pose.is_empty() {
            return Ok(None);
        }
        let mut pins = Vec::new();
        for (index, pose) in start.npc_pose.iter().enumerate() {
            let name = entry_name(index, pose.template, pose.at);
            let checkpoint = match &pose.checkpoint {
                Some(wanted) => recording
                    .checkpoints
                    .iter()
                    .find(|checkpoint| checkpoint.name == *wanted)
                    .ok_or_else(|| {
                        format!("{name}: {wanted:?} is not a checkpoint of the capture (Q-2029)")
                    })?,
                None => recording
                    .checkpoints
                    .first()
                    .ok_or_else(|| format!("{name}: the capture has no checkpoint (Q-2029)"))?,
            };
            pins.push(Pin {
                name,
                template: pose.template,
                point: points
                    .and_then(|points| points.get(index))
                    .copied()
                    .unwrap_or(pose.at),
                variant: pose.clip,
                frame: pose.frame,
                checkpoint: checkpoint.name.clone(),
                t: checkpoint.t,
            });
        }
        Ok(Some(Self::new(pins, recording.manifest.session.rate)))
    }

    /// The replay's timeline stands at `tick`. `compared` gives the tick the report compares a checkpoint's first
    /// frame at, by name, once it has scheduled it (the frame a checkpoint aligned to an event or an arrival is
    /// compared in may fall off its time); `nominal` gives a recorded time's tick on the replay's clock, `None` while
    /// it waits for an arrival, for a checkpoint the report has not scheduled yet.
    pub fn schedule(
        &mut self,
        tick: u64,
        compared: impl Fn(&str) -> Option<u64>,
        nominal: impl Fn(f64) -> Option<u64>,
    ) {
        self.tick = Some(tick);
        for held in &mut self.held {
            let reported = compared(&held.pin.checkpoint);
            held.compared = reported.is_some();
            held.due = reported.or_else(|| nominal(held.pin.t));
        }
    }

    /// Before the client's world update: pins each entry's NPC, binding it first when the store holds one of its
    /// template within 0.5 m of its place. The pin shows the entry's frame at the front time that falls on the tick
    /// its checkpoint is compared at, counted from the front time now at the current tick (so a timeline held while
    /// the client steps holds the NPC's frame too); it is unphased until that tick is known. Once the NPC's look is
    /// loaded it is checked against the pin ([`check`]); two NPCs at the place are a setup error.
    pub fn apply(&mut self, front: &mut FrontRuntime) -> Result<()> {
        let now = front.front_time().now;
        let Some(store) = front.world_entities_mut() else {
            for held in &mut self.held {
                held.id = None;
                held.checked = false;
            }
            return Ok(());
        };
        for held in &mut self.held {
            if held.id.is_some_and(|id| store.get(id).is_none()) {
                held.id = None;
                held.checked = false;
            }
            let pin = held.pin.clone();
            if held.id.is_none() {
                let [x, z] = pin.point;
                let near: Vec<u32> = store
                    .entities()
                    .filter(|entity| {
                        let place = entity.motion.displayed.position;
                        entity.kind.is_npc()
                            && entity.template == pin.template
                            && (place.x - x).hypot(place.z - z) <= MATCH_METRES
                    })
                    .map(|entity| entity.id)
                    .collect();
                held.id = match near[..] {
                    [] => continue,
                    [id] => Some(id),
                    _ => {
                        return Err(format!(
                            "{}: NPCs {near:?} of template {} stand within {MATCH_METRES} m of [{x}, {z}]; an entry \
                             must name one (Q-2029)",
                            pin.name, pin.template
                        )
                        .into());
                    }
                };
            }
            let Some(id) = held.id else { continue };
            if !held.checked
                && let Some((table, clips)) = store.idle_clips(id)
            {
                check(&pin, &table, &clips)?;
                held.checked = true;
            }
            let at = match (self.tick, held.due) {
                (Some(tick), Some(due)) => Some(now + (due as f64 - tick as f64) / self.rate),
                _ => None,
            };
            store.pin_idle(
                id,
                Some(IdlePin {
                    variant: pin.variant,
                    frame: pin.frame,
                    at,
                }),
            );
        }
        Ok(())
    }

    /// At `tick`, after the client's world update and once the report has scheduled the frames it compares then
    /// ([`Self::schedule`]): the main controller each pinned NPC whose checkpoint is compared at `tick` is drawn with,
    /// by NPC: its clip at the entry's frame, as the world update shows it when the pin was phased to this tick
    /// before it. A report that learns only now that it compares the checkpoint here (an event the update itself
    /// raised) thus still draws the entry's frame. `main` gives an NPC's main controller as last updated; an NPC not
    /// yet playing its pinned clip is left as it is.
    pub fn show(
        &self,
        tick: u64,
        store: Option<&EntityStore>,
        main: impl Fn(u32) -> Option<Controller>,
    ) -> Vec<(u32, Controller)> {
        let Some(store) = store else {
            return Vec::new();
        };
        self.held
            .iter()
            .filter(|held| held.compared && held.due == Some(tick))
            .filter_map(|held| {
                let id = held.id?;
                let (table, clips) = store.idle_clips(id)?;
                let index = (*clips.get(usize::from(held.pin.variant))?)?;
                let mut main = main(id)?;
                if main.clip != index {
                    return None;
                }
                let pin = IdlePin {
                    variant: held.pin.variant,
                    frame: held.pin.frame,
                    at: Some(0.0),
                };
                main.frame = pin.timeline_frame(table.get(index)?, 0.0)?;
                main.blend = None;
                main.pausing = false;
                Some((id, main))
            })
            .collect()
    }

    /// The NPC each pin holds, with the pin, for the developer pose fit.
    pub fn bound(&self) -> impl Iterator<Item = (&Pin, Option<u32>)> {
        self.held.iter().map(|held| (&held.pin, held.id))
    }

    /// At `tick`, after the client's world update and [`Self::show`]: a note for each pin whose checkpoint is compared
    /// at it, giving the clip and frame its NPC shows (`main`, its drawn main controller), or that no NPC was pinned.
    pub fn observe(
        &mut self,
        tick: u64,
        store: Option<&EntityStore>,
        main: impl Fn(u32) -> Option<Controller>,
    ) -> Vec<String> {
        let mut notes = Vec::new();
        for held in &mut self.held {
            if held.noted || !held.compared || held.due != Some(tick) {
                continue;
            }
            held.noted = true;
            let pin = &held.pin;
            let at = format!("checkpoint {:?} ({} s)", pin.checkpoint, tick as f64 / self.rate);
            let shown = held.id.and_then(|id| {
                let (table, clips) = store?.idle_clips(id)?;
                let main = main(id)?;
                let clip = table.get(main.clip)?;
                let variant = clips
                    .iter()
                    .position(|&clip| clip == Some(main.clip))
                    .map_or_else(|| "no clip".to_owned(), |variant| format!("clip {variant}"));
                Some(format!(
                    "{}: NPC {id} shows {variant} of its idle binding (table clip {}, {:?}) at frame {} (timeline \
                     frame {}) at {at} (Q-2029)",
                    pin.name,
                    main.clip,
                    clip.name,
                    main.frame - clip.start,
                    main.frame
                ))
            });
            notes.push(shown.unwrap_or_else(|| {
                format!(
                    "{}: no NPC of template {} with a loaded look was held within {MATCH_METRES} m of its place at \
                     {at}; the pin did not apply (Q-2029)",
                    pin.name, pin.template
                )
            }));
        }
        notes
    }
}

/// The frames a clip spans from its first: its end less its start, none for a clip whose end does not follow it.
fn length(table: &ClipTable, clip: usize) -> Option<f32> {
    table.get(clip).map(|clip| (clip.end - clip.start).max(0.0))
}

/// Q-2029: the pin against its NPC's look: its `clip` index is within the idle binding row's clips (`clips`, each its
/// index in `table` where the table has it), that clip is in the table, and its `frame` within the clip's frames. Any
/// other is a setup error naming the entry.
pub(in crate::capture) fn check(pin: &Pin, table: &ClipTable, clips: &[Option<usize>]) -> Result<()> {
    let name = &pin.name;
    let variant = pin.variant;
    let clip = match clips.get(usize::from(variant)) {
        None => {
            return Err(format!(
                "{name}: clip {variant} is beyond the {} clips of the NPC's idle binding (Q-2029)",
                clips.len()
            )
            .into());
        }
        Some(None) => {
            return Err(format!(
                "{name}: clip {variant} of the NPC's idle binding is not in its look's clip table (Q-2029)"
            )
            .into());
        }
        Some(&Some(clip)) => clip,
    };
    let frames = length(table, clip).ok_or("the idle clip left the table")?;
    if pin.frame > frames {
        return Err(format!(
            "{name}: frame {} is beyond the {frames} frames of clip {variant} of the NPC's idle binding (Q-2029)",
            pin.frame
        )
        .into());
    }
    Ok(())
}

/// One draw the pose fit scores: the index into the idle binding row's clips, the clip's index in the table and the
/// whole frame from its first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::capture) struct Candidate {
    pub variant: u16,
    pub clip: usize,
    pub frame: u32,
}

/// The pose fit's draws: every whole frame of each clip of the idle binding row (`clips`) that `table` has, in row
/// order.
pub(in crate::capture) fn candidates(table: &ClipTable, clips: &[Option<usize>]) -> Vec<Candidate> {
    clips
        .iter()
        .enumerate()
        .filter_map(|(variant, clip)| Some((u16::try_from(variant).ok()?, (*clip)?)))
        .filter_map(|(variant, clip)| Some((variant, clip, length(table, clip)?)))
        .flat_map(|(variant, clip, frames)| {
            (0..=frames.floor() as u32).map(move |frame| Candidate { variant, clip, frame })
        })
        .collect()
}

/// The final line of the pose fit's output, from the ranking of `candidates` by their index.
pub(in crate::capture) fn line(ranking: Ranking, candidates: &[Candidate]) -> String {
    let named = |index: u32| {
        candidates
            .get(index as usize)
            .map_or_else(String::new, |candidate| {
                format!("clip {} frame {}", candidate.variant, candidate.frame)
            })
    };
    let (index, score) = ranking.best;
    let mut line = format!("best: {} score {score:.4}", named(index));
    if let (Some((index, score)), Some(margin)) = (ranking.second, ranking.margin()) {
        let _ = write!(
            line,
            " second: {} score {score:.4} margin {margin:.4}",
            named(index)
        );
    }
    line
}

/// The best-scored candidate of another clip than `ranking`'s best, and how much worse it is.
pub(in crate::capture) fn other_clip(
    ranking: Ranking,
    candidates: &[Candidate],
    scores: &[(u32, f64)],
) -> Option<(Candidate, f64, f64)> {
    let best = candidates.get(ranking.best.0 as usize)?;
    scores
        .iter()
        .filter_map(|&(index, score)| Some((*candidates.get(index as usize)?, score)))
        .filter(|(candidate, _)| candidate.variant != best.variant)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(candidate, score)| (candidate, score, score - ranking.best.1))
}

/// What [`sweep`] found: the region scored, each candidate's score by its index, the best draw, the main controller the
/// NPC was drawn with before, and whether the frame drawn again with it afterwards is the frame first drawn.
pub(in crate::capture) struct Sweep {
    pub region: Region,
    pub scores: Vec<(u32, f64)>,
    pub best: RgbaImage,
    pub drawn: Controller,
    pub repeatable: bool,
}

/// Draws the frame `front` stands at, at `time`, with the character `id` posed at each of `candidates` (its main
/// controller on the candidate's clip and frame, `table`'s timeline frames), and scores each draw against `reference`
/// over the region the draws cover (every pixel any candidate's draw changes, padded by [`PAD`] pixels). Only the
/// character's drawn pose changes, and it is drawn with its own main controller again afterwards. `None` when no
/// candidate draws the frame differently.
pub(in crate::capture) fn sweep(
    front: &mut FrontRuntime,
    renderer: &mut Renderer,
    (id, table): (u32, &ClipTable),
    time: f64,
    reference: &RgbaImage,
    candidates: &[Candidate],
) -> Result<Option<Sweep>> {
    let drawn = renderer
        .scene
        .session_main(id)
        .ok_or_else(|| format!("character {id} has no loaded look, so it cannot be posed"))?;
    let mut draw = |main: Option<Controller>| -> Result<RgbaImage> {
        if let Some(main) = main {
            renderer
                .scene
                .session_draw_main(id, main)
                .ok_or_else(|| format!("character {id} has no loaded look, so it cannot be posed"))??;
        }
        Ok(renderer
            .frame_with_categories(front, None, time, time, false, ReportPasses::default())?
            .image)
    };
    let posed = |candidate: &Candidate| -> Result<Controller> {
        let clip = table
            .get(candidate.clip)
            .ok_or_else(|| format!("clip {} is not in the table", candidate.clip))?;
        let frame = clip.start + candidate.frame as f32;
        Ok(Controller {
            clip: candidate.clip,
            frame,
            previous_frame: frame,
            loop_count: 0,
            once_and_hold: false,
            hold_time: 0.0,
            blend: None,
            pausing: false,
        })
    };
    let first = draw(None)?;
    let mut region = None;
    let mut base = None::<RgbaImage>;
    for candidate in candidates {
        let image = draw(Some(posed(candidate)?))?;
        match &base {
            Some(base) => region = Region::grow(region, base, &image),
            None => base = Some(image),
        }
    }
    let Some(region) = region.map(|region| region.padded(PAD, first.width, first.height)) else {
        draw(Some(drawn))?;
        return Ok(None);
    };
    let mut scores = Vec::new();
    let mut best = None::<(f64, RgbaImage)>;
    for (index, candidate) in candidates.iter().enumerate() {
        let image = draw(Some(posed(candidate)?))?;
        let scored = fit::score(&image, reference, region)?;
        scores.push((u32::try_from(index)?, scored));
        if best.as_ref().is_none_or(|(best, _)| scored < *best) {
            best = Some((scored, image));
        }
    }
    let again = draw(Some(drawn))?;
    let (_, best) = best.ok_or("no pose was drawn")?;
    Ok(Some(Sweep {
        region,
        scores,
        best,
        drawn,
        repeatable: again.rgba == first.rgba,
    }))
}

/// Runs the pose fit `fit` on the frame `live` stands at, drawn at `time` and compared with the recorded `frame`: the
/// frame a pin of the checkpoint shows its frame in. Finds the NPC, [`sweep`]s its idle row's clips and frames, prints
/// each candidate's score and the best, and writes the best draw and the crop.
pub(super) fn run_fit(live: &mut Live<'_>, fit: &Fit, time: f64, frame: &Path) -> Result<()> {
    let request = fit.request();
    let (template, near) = (request.template, request.near);
    let store = live
        .front
        .world_entities()
        .ok_or("the pose fit's checkpoint shows no world")?;
    let held = fit::of_template(
        store.entities().map(|entity| {
            let place = entity.motion.displayed.position;
            (entity.id, entity.kind, entity.template, [place.x, place.z])
        }),
        template,
    );
    let id = fit::pick_for(request.flag(), template, &held, near)?;
    let entity = store.get(id).ok_or("the fitted NPC left")?;
    let place = entity.motion.displayed.position;
    let heading = entity.motion.displayed.heading;
    let not_in_view = format!(
        "NPC {id} of template {template} at {},{} is not in view at checkpoint {:?} ({time} s)",
        place.x, place.z, fit.checkpoint
    );
    if live.renderer.scene.session_entity_point(entity).is_none() {
        return Err(not_in_view.into());
    }
    let (table, clips) = store
        .idle_clips(id)
        .ok_or_else(|| format!("NPC {id} of template {template} has no loaded look with an idle binding"))?;
    let faced = fit
        .faced
        .iter()
        .any(|&(of, [x, z])| of == template && (place.x - x).hypot(place.z - z) <= MATCH_METRES);
    let all = candidates(&table, &clips);
    if all.is_empty() {
        return Err(format!("NPC {id}'s idle binding has no clip in its look's table").into());
    }
    let (reference, _) = images::read_png(frame)
        .map_err(|error| format!("could not read the recorded frame {}: {error}", frame.display()))?;
    let Sweep {
        region,
        scores,
        best,
        drawn,
        repeatable,
    } = sweep(
        &mut live.front,
        &mut live.renderer,
        (id, &table),
        time,
        &reference,
        &all,
    )?
    .ok_or_else(|| format!("{not_in_view}: no pose draws it differently"))?;
    let ranking = Ranking::of(&scores).ok_or("no pose was scored")?;
    let best_file = fit.out().join(format!("fit-npc-pose-{template}-best.png"));
    let crop_file = fit.out().join(format!("fit-npc-pose-{template}-crop.png"));
    images::write_png(&best_file, &best)?;
    images::write_png(&crop_file, &fit::side_by_side(&reference, &best, region))?;
    let drawn_start = table.get(drawn.clip).map_or(0.0, |clip| clip.start);
    println!(
        "pose fit (Q-2029): NPC {id} of template {template} at {},{}, drawn by the replay at table clip {} frame {} \
         facing {heading:.6} rad ({}); checkpoint {:?} at {time} s, recorded frame {}",
        place.x,
        place.z,
        drawn.clip,
        drawn.frame - drawn_start,
        if faced {
            "the start's `[[npc_facing]]`"
        } else {
            "no `[[npc_facing]]` entry: its own"
        },
        fit.checkpoint,
        frame.display()
    );
    let rows = clips
        .iter()
        .enumerate()
        .map(
            |(variant, clip)| match clip.and_then(|clip| Some((clip, table.get(clip)?))) {
                Some((index, clip)) => format!(
                    "{variant} = table clip {index} ({:?}, {} frames)",
                    clip.name,
                    (clip.end - clip.start).max(0.0)
                ),
                None => format!("{variant} = not in the look's table"),
            },
        )
        .collect::<Vec<_>>()
        .join("; ");
    println!("idle binding clips: {rows}");
    println!(
        "`clip` is the index into the idle binding's clips and `frame` a whole frame from the clip's first, as \
         `[[npc_pose]]` uses"
    );
    println!(
        "region: x {} to {}, y {} to {} ({} × {} px): the pixels any pose's draw changes, padded by {PAD} px; \
         score: mean absolute difference per RGB channel (0 to 255) over the region, lower is better",
        region.x,
        region.x + region.width - 1,
        region.y,
        region.y + region.height - 1,
        region.width,
        region.height
    );
    if live.renderer.scene.session_main(id) != Some(drawn) {
        println!("note: the NPC's main controller did not come back as drawn");
    }
    if !repeatable {
        println!(
            "note: the frame drawn again in the NPC's own pose is not its first draw: scores carry noise"
        );
    }
    // Q-2029: a pin of the template holds the NPC its place finds, which the fit is to find too.
    for (pin, bound) in live
        .poses()
        .into_iter()
        .flat_map(Poses::bound)
        .filter(|(pin, _)| pin.template == template)
    {
        match bound {
            Some(bound) if bound == id => println!("note: {} pins this NPC", pin.name),
            Some(bound) => println!("note: {} pins NPC {bound}, not the NPC fitted", pin.name),
            None => println!("note: {} holds no NPC", pin.name),
        }
    }
    println!("clip frame score");
    for (index, scored) in &scores {
        if let Some(candidate) = all.get(*index as usize) {
            println!("{:>4} {:>5} {scored:.4}", candidate.variant, candidate.frame);
        }
    }
    println!("best render: {}", best_file.display());
    println!("crop (recording | best): {}", crop_file.display());
    if let Some((candidate, score, margin)) = other_clip(ranking, &all, &scores) {
        println!(
            "best of another clip: clip {} frame {} score {score:.4} margin {margin:.4}",
            candidate.variant, candidate.frame
        );
    }
    println!("{}", line(ranking, &all));
    Ok(())
}

#[cfg(test)]
mod tests {
    use cs_formats::character::clips::Clip;

    use super::*;

    fn table() -> ClipTable {
        let mut rest = Clip::new("rest", 0.0, 0.0);
        rest.rate = 0.0;
        ClipTable::new(vec![
            Clip::new("stand", 0.0, 3.0),
            Clip::new("look", 3.0, 5.5),
            rest,
            Clip::new("back", 9.0, 8.0),
        ])
        .unwrap()
    }

    fn pin(variant: u16, frame: f32) -> Pin {
        Pin {
            name: "session.start.npc_pose entry 1 (template 7 at [1, 2])".into(),
            template: 7,
            point: [1.0, 2.0],
            variant,
            frame,
            checkpoint: "shop".into(),
            t: 2.5,
        }
    }

    /// Q-2029 (REF-033): a pin's clip must be within its NPC's idle binding row and in the look's table, and its frame
    /// within that clip's frames; anything else is a setup error naming the entry.
    #[test]
    fn q2029_a_pins_clip_beyond_the_idle_binding_is_a_setup_error() {
        let table = table();
        let clips = [Some(0), Some(1), None];
        for (variant, frame) in [(0, 0.0), (0, 3.0), (1, 2.5), (1, 1.25)] {
            assert!(
                check(&pin(variant, frame), &table, &clips).is_ok(),
                "{variant} {frame}"
            );
        }
        for (variant, frame, expected) in [
            (
                3,
                0.0,
                "session.start.npc_pose entry 1 (template 7 at [1, 2]): clip 3 is beyond the 3 clips of the NPC's \
                 idle binding (Q-2029)",
            ),
            (
                2,
                0.0,
                "session.start.npc_pose entry 1 (template 7 at [1, 2]): clip 2 of the NPC's idle binding is not in \
                 its look's clip table (Q-2029)",
            ),
            (
                1,
                2.75,
                "session.start.npc_pose entry 1 (template 7 at [1, 2]): frame 2.75 is beyond the 2.5 frames of clip 1 \
                 of the NPC's idle binding (Q-2029)",
            ),
        ] {
            assert_eq!(
                check(&pin(variant, frame), &table, &clips)
                    .unwrap_err()
                    .to_string(),
                expected
            );
        }
    }

    /// Q-2029 (REF-035): the fit draws every whole frame of each of the idle row's clips in the table, in row order: a
    /// one-frame clip once, a clip whose end precedes its start at its first frame alone; a clip the table lacks not
    /// at all.
    #[test]
    fn q2029_the_fit_tries_every_whole_frame_of_each_idle_clip() {
        let table = table();
        let all = candidates(&table, &[Some(1), None, Some(2), Some(0), Some(3)]);
        let tried: Vec<_> = all
            .iter()
            .map(|candidate| (candidate.variant, candidate.clip, candidate.frame))
            .collect();
        assert_eq!(
            tried,
            [
                (0, 1, 0),
                (0, 1, 1),
                (0, 1, 2),
                (2, 2, 0),
                (3, 0, 0),
                (3, 0, 1),
                (3, 0, 2),
                (3, 0, 3),
                (4, 3, 0)
            ]
        );
    }

    /// Q-2029 (REF-035): the pose fit ranks its candidates as the facing fit ranks headings: the lowest score is the
    /// best, the next the second, with their margin; the best of another clip is named too.
    #[test]
    fn q2029_the_fit_ranks_poses_and_names_the_best_of_another_clip() {
        let all = candidates(&table(), &[Some(1), Some(2), Some(0)]);
        // Clip 0 frames 0 to 2, clip 1 frame 0, clip 2 frames 0 to 3.
        let scores: Vec<(u32, f64)> = [9.0, 4.0, 6.0, 5.5, 8.0, 7.0, 1.0, 1.5]
            .into_iter()
            .enumerate()
            .map(|(index, score)| (index as u32, score))
            .collect();
        let ranking = Ranking::of(&scores).unwrap();
        assert_eq!(ranking.best, (6, 1.0));
        assert_eq!(
            line(ranking, &all),
            "best: clip 2 frame 2 score 1.0000 second: clip 2 frame 3 score 1.5000 margin 0.5000"
        );
        let (candidate, score, margin) = other_clip(ranking, &all, &scores).unwrap();
        assert_eq!(
            (candidate.variant, candidate.frame, score, margin),
            (0, 1, 4.0, 3.0)
        );
        let one = candidates(&table(), &[Some(0)]);
        let alone = [(0, 2.0), (1, 1.0)];
        assert!(other_clip(Ranking::of(&alone).unwrap(), &one, &alone).is_none());
    }

    /// Q-2029 (REF-033): before the replay's clock places the checkpoint, a pin is unphased; once it does, the pin
    /// shows its frame at the front time that falls on the checkpoint's tick, counted from the current tick. Once the
    /// report has scheduled the checkpoint's compared frame, the pin is phased to that frame's tick instead, which an
    /// aligned checkpoint may place off its time.
    #[test]
    fn q2029_a_pin_is_phased_once_the_clock_places_its_checkpoint() {
        let mut poses = Poses::new(vec![pin(1, 2.0)], 20.0);
        assert_eq!((poses.tick, poses.held[0].due), (None, None));
        let nominal = |t: f64| Some((t * 20.0) as u64 + 4);
        poses.schedule(10, |_| None, |_| None);
        assert_eq!((poses.tick, poses.held[0].due), (Some(10), None));
        poses.schedule(12, |_| None, nominal);
        assert_eq!((poses.tick, poses.held[0].due), (Some(12), Some(54)));
        assert!(!poses.held[0].compared, "not yet the report's");
        // Another checkpoint's compared frame leaves the pin on its clock.
        poses.schedule(13, |name| (name == "other").then_some(40), nominal);
        assert_eq!((poses.held[0].due, poses.held[0].compared), (Some(54), false));
        poses.schedule(13, |name| (name == "shop").then_some(55), nominal);
        assert_eq!((poses.tick, poses.held[0].due), (Some(13), Some(55)));
        assert!(poses.held[0].compared);
    }
}
