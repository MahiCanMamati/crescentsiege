//! A load bot's skills (`--skill`, `--heal`, `--skill-tabs`, engine #93): which skill it casts
//! next and how it aims it, whom it heals, how it spends free skill points, and what the server
//! answered. Like the walker ([`crate::walk`]) these are state machines with no I/O and no clock
//! of their own.
//!
//! **Aim** (SKS-032). With the release's skill data ([`read_book`], from the `skills` table the
//! server loads) a cast names what its `aim` wants: a `ground` skill the target's position, a
//! `self` or `around_self` skill nothing (it centres on the bot), any other the target. Without
//! the data a cast names both the target and its position, which every aim but `own_status`
//! takes (a ground cast ignores the target, SKS-032; the others ignore the point).
//!
//! **Pacing.** A skill is cast only when its cooldown key (SKS-037: from the bot's own
//! `SkillFire.cooldown` and from `Cooldowns`) is free and, with the data, the bot's mana covers
//! its `mp_cost`. A refused cast (`SkillFailed`) is not sent again for a back-off that starts at
//! the skill interval and doubles with each refusal in a row, up to [`BACKOFF_LIMIT`]; a cast
//! that fires ends the back-off. No cast is sent while one of the bot's main casts runs
//! (SKS-034) or a request is still unanswered.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use cs_formats::table::{RowRef, Table, Value};
use cs_proto::{CharId, ClientMessage, CooldownKey, EntityId, ServerMessage, SkillPoints, SkillPointsReason};

/// The longest back-off of a skill the server keeps refusing.
pub const BACKOFF_LIMIT: Duration = Duration::from_secs(60);
/// A request with no answer in this time no longer holds the next cast back.
pub const ANSWER_LIMIT: Duration = Duration::from_secs(2);
/// An unanswered request is forgotten after this time.
const FORGET: Duration = Duration::from_secs(10);
/// The time past a main cast's cast time before the bot stops waiting for its fire.
const CAST_SLACK: Duration = Duration::from_secs(1);
/// The most points one `SkillPointSpend` carries (specs/32).
const SPEND_MAX: u16 = 100;

/// How a skill is aimed (SKS-032, the `skills` table's `aim`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aim {
    /// `self`: the cast names nothing.
    Caster,
    Target,
    FriendOrSelf,
    TargetOrSelf,
    PartyPick,
    /// An aim point.
    Ground,
    /// Areas centre on the caster.
    AroundSelf,
    /// One of the caster's own status instances; bots do not cast these.
    OwnStatus,
}

impl Aim {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "self" => Self::Caster,
            "target" => Self::Target,
            "friend_or_self" => Self::FriendOrSelf,
            "target_or_self" => Self::TargetOrSelf,
            "party_pick" => Self::PartyPick,
            "ground" => Self::Ground,
            "around_self" => Self::AroundSelf,
            "own_status" => Self::OwnStatus,
            _ => return None,
        })
    }
}

/// What a bot reads of a skill's row (SKS-001).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillInfo {
    pub aim: Aim,
    pub mp_cost: u32,
    /// Skills sharing a group share one cooldown; 0 = its own (SKS-037).
    pub cooldown_group: u32,
}

/// The skills of a release by ID.
pub type SkillBook = BTreeMap<u32, SkillInfo>;

fn text<'a>(row: &RowRef<'a>, column: &str) -> Option<&'a str> {
    match row.get(column)? {
        Value::Str(text) | Value::Text(text) | Value::Enum { name: text, .. } => Some(text),
        _ => None,
    }
}

fn unsigned(row: &RowRef<'_>, column: &str) -> Option<u32> {
    match row.get(column)? {
        Value::UInt(value) => u32::try_from(value).ok(),
        Value::Int(value) => u32::try_from(value).ok(),
        _ => None,
    }
}

/// The aim, mana cost and cooldown group of every skill of a release's `skills` table. A row
/// whose aim the bot does not know is left out (cast as without data).
pub fn read_book(table: &Table) -> SkillBook {
    table
        .rows()
        .filter_map(|row| {
            let id = unsigned(&row, "id")?;
            let aim = text(&row, "aim").map_or(Some(Aim::Target), Aim::named)?;
            Some((
                id,
                SkillInfo {
                    aim,
                    mp_cost: unsigned(&row, "mp_cost").unwrap_or(0),
                    cooldown_group: unsigned(&row, "cooldown_group").unwrap_or(0),
                },
            ))
        })
        .collect()
}

/// What a cast names, and how its log line names it.
#[derive(Debug, Clone, PartialEq)]
pub struct Aimed {
    pub target: Option<EntityId>,
    pub point: Option<[f32; 3]>,
    pub at: String,
}

/// How a cast of a skill with `info` (`None` without the release's data) is aimed at `target`,
/// at `position`, by the bot `me`.
pub fn aim(info: Option<&SkillInfo>, me: EntityId, target: EntityId, position: [f32; 3]) -> Aimed {
    let named = |target: EntityId| {
        if target == me {
            "self".to_owned()
        } else {
            format!("entity {target}")
        }
    };
    let [x, _, z] = position;
    match info.map(|info| info.aim) {
        None => Aimed {
            target: Some(target),
            point: Some(position),
            at: named(target),
        },
        Some(Aim::Ground) => Aimed {
            target: None,
            point: Some(position),
            at: format!("({x:.1}, {z:.1})"),
        },
        Some(Aim::Caster | Aim::AroundSelf | Aim::OwnStatus) => Aimed {
            target: None,
            point: None,
            at: "self".to_owned(),
        },
        Some(Aim::Target | Aim::FriendOrSelf | Aim::TargetOrSelf | Aim::PartyPick) => Aimed {
            target: Some(target),
            point: None,
            at: named(target),
        },
    }
}

/// A cooldown key (SKS-037).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Skill(u32),
    Group(u32),
}

/// How one skill's casts went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillCount {
    /// `SkillCast`s sent.
    pub casts: u64,
    /// Casts the server fired (`SkillFire`).
    pub fired: u64,
    /// Refusals and interruptions by code (`SkillFailed`'s, or `interrupted <reason>`).
    pub refused: BTreeMap<String, u64>,
}

impl SkillCount {
    /// Adds `other`'s counts.
    pub fn add(&mut self, other: &SkillCount) {
        self.casts += other.casts;
        self.fired += other.fired;
        for (code, count) in &other.refused {
            *self.refused.entry(code.clone()).or_default() += count;
        }
    }
}

/// A cast the server has not finished answering.
#[derive(Debug, Clone, PartialEq)]
struct Pending {
    seq: u16,
    cast: Option<u32>,
    skill: u32,
    at: String,
    sent: Duration,
    answered: bool,
}

/// `CamelCase` as `snake_case`, for codes in log lines.
fn snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else if c != '_' {
            out.push(c);
        }
    }
    out
}

/// A bot's casting: the next skill of a rotation, the cooldowns and back-offs that hold skills
/// back, and the answers to its casts. See the module documentation.
#[derive(Debug, Clone, Default)]
pub struct Caster {
    book: Arc<SkillBook>,
    /// The next index of each rotation: the strike skills, the heals.
    next: [usize; 2],
    cooldowns: BTreeMap<Key, Duration>,
    /// Per skill, refusals in a row and until when it is not sent.
    backoff: BTreeMap<u32, (u32, Duration)>,
    pending: VecDeque<Pending>,
    /// A main cast of the bot runs until then, at the latest (SKS-034).
    casting: Option<(u32, Duration)>,
    counts: BTreeMap<u32, SkillCount>,
    /// Log lines since the last [`Caster::take_log`].
    log: Vec<String>,
}

/// Which rotation a cast is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    Strike,
    Heal,
}

impl Caster {
    pub fn new(book: Arc<SkillBook>) -> Self {
        Self {
            book,
            ..Self::default()
        }
    }

    pub fn book(&self) -> &SkillBook {
        &self.book
    }

    /// The release's data of `skill`, when the bot has it.
    pub fn info(&self, skill: u32) -> Option<&SkillInfo> {
        self.book.get(&skill)
    }

    /// The keys whose cooldown holds `skill` back: its own, and its group's when known.
    fn keys(&self, skill: u32) -> [Option<Key>; 2] {
        let group = self
            .info(skill)
            .map(|info| info.cooldown_group)
            .filter(|&group| group > 0);
        [Some(Key::Skill(skill)), group.map(Key::Group)]
    }

    /// The key a fire of `skill` makes busy (SKS-037).
    fn key(&self, skill: u32) -> Key {
        match self.info(skill).map(|info| info.cooldown_group) {
            Some(group) if group > 0 => Key::Group(group),
            _ => Key::Skill(skill),
        }
    }

    /// Whether `skill` may be cast at `now` with `mp` mana (`None`: unknown): its cooldown key is
    /// free, it is not backing off, and the bot's mana covers its known cost.
    pub fn ready(&self, skill: u32, now: Duration, mp: Option<u32>) -> bool {
        let cooling = self
            .keys(skill)
            .iter()
            .flatten()
            .any(|key| self.cooldowns.get(key).is_some_and(|&until| now < until));
        let backing_off = self.backoff.get(&skill).is_some_and(|&(_, until)| now < until);
        let affordable = match (self.info(skill), mp) {
            (Some(info), Some(mp)) => info.mp_cost <= mp,
            _ => true,
        };
        !cooling && !backing_off && affordable
    }

    /// Whether a main cast runs or a request is unanswered, so no cast is sent now.
    pub fn busy(&self, now: Duration) -> bool {
        self.casting.is_some_and(|(_, until)| now < until)
            || self
                .pending
                .iter()
                .any(|pending| !pending.answered && now.saturating_sub(pending.sent) < ANSWER_LIMIT)
    }

    /// Whether a main cast of the bot runs: it stands still so as not to interrupt it (SKS-035).
    pub fn casting(&self, now: Duration) -> bool {
        self.casting.is_some_and(|(_, until)| now < until)
    }

    /// The next skill of `skills` in turn that is ready at `now`, from where the rotation left
    /// off; the rotation moves past it.
    pub fn next(
        &mut self,
        rotation: Rotation,
        skills: &[u32],
        now: Duration,
        mp: Option<u32>,
    ) -> Option<u32> {
        let slot = rotation as usize;
        let start = self.next.get(slot).copied().unwrap_or_default();
        let count = skills.len();
        let found = (0..count)
            .map(|offset| (start + offset) % count)
            .find(|&index| skills.get(index).is_some_and(|&skill| self.ready(skill, now, mp)))?;
        if let Some(next) = self.next.get_mut(slot) {
            *next = (found + 1) % count;
        }
        skills.get(found).copied()
    }

    /// The bot sent a cast of `skill` numbered `seq`, aimed as `at` says.
    pub fn sent(&mut self, seq: u16, skill: u32, at: String, now: Duration) {
        self.counts.entry(skill).or_default().casts += 1;
        self.pending.push_back(Pending {
            seq,
            cast: None,
            skill,
            at,
            sent: now,
            answered: false,
        });
    }

    /// Frees every back-off: what the character knows has changed (points were spent).
    pub fn forgive(&mut self) {
        self.backoff.clear();
    }

    fn position(&self, matches: impl Fn(&Pending) -> bool) -> Option<usize> {
        self.pending.iter().position(matches)
    }

    fn resolve(&mut self, index: Option<usize>, skill: u32, result: &str) {
        let pending = index.and_then(|index| self.pending.remove(index));
        let line = match &pending {
            Some(pending) => format!("cast {} at {}: {result}", pending.skill, pending.at),
            None => format!("cast {skill}: {result}"),
        };
        if let (Some(pending), Some((cast, _))) = (&pending, self.casting)
            && pending.cast == Some(cast)
        {
            self.casting = None;
        }
        self.log.push(line);
    }

    fn refused(&mut self, skill: u32, code: String, interval: Duration, now: Duration) {
        *self
            .counts
            .entry(skill)
            .or_default()
            .refused
            .entry(code)
            .or_default() += 1;
        let (count, _) = self.backoff.get(&skill).copied().unwrap_or_default();
        let count = count.saturating_add(1);
        let wait = interval
            .saturating_mul(1 << count.saturating_sub(1).min(16))
            .min(BACKOFF_LIMIT);
        self.backoff.insert(skill, (count, now + wait));
    }

    /// Applies a server message about the bot `me`'s casts at `now`; `interval` is the skill
    /// interval, the first back-off. Returns whether the message was the bot's own refusal.
    pub fn apply(
        &mut self,
        me: EntityId,
        message: &ServerMessage,
        interval: Duration,
        now: Duration,
    ) -> bool {
        self.pending
            .retain(|pending| now.saturating_sub(pending.sent) < FORGET);
        match message {
            ServerMessage::SkillCastStart(start) if start.caster == me => {
                let index = start
                    .seq
                    .and_then(|seq| self.position(|pending| pending.seq == seq && pending.cast.is_none()));
                if let Some(pending) = index.and_then(|index| self.pending.get_mut(index)) {
                    pending.cast = Some(start.cast);
                    pending.answered = true;
                }
                let cast_time = Duration::try_from_secs_f32(start.cast_time).unwrap_or_default();
                self.casting = Some((start.cast, now + cast_time + CAST_SLACK));
            }
            ServerMessage::SkillFire(fire) if fire.caster == me => {
                let index = match fire.seq {
                    Some(seq) => self.position(|pending| pending.seq == seq && pending.cast.is_none()),
                    None => self.position(|pending| pending.cast == Some(fire.cast)),
                };
                self.counts.entry(fire.skill).or_default().fired += 1;
                self.backoff.remove(&fire.skill);
                if let Some(cooldown) = fire
                    .cooldown
                    .and_then(|seconds| Duration::try_from_secs_f32(seconds).ok())
                    .filter(|cooldown| !cooldown.is_zero())
                {
                    self.cooldowns.insert(self.key(fire.skill), now + cooldown);
                }
                if self.casting.is_some_and(|(cast, _)| cast == fire.cast) {
                    self.casting = None;
                }
                self.resolve(index, fire.skill, "fired");
            }
            ServerMessage::SkillFailed(failed) if failed.caster.is_none() => {
                let index = match (failed.seq, failed.cast) {
                    (Some(seq), _) => self.position(|pending| pending.seq == seq && pending.cast.is_none()),
                    (None, Some(cast)) => self.position(|pending| pending.cast == Some(cast)),
                    (None, None) => self.position(|pending| pending.skill == failed.skill),
                };
                let code = snake(&format!("{:?}", failed.code));
                self.refused(failed.skill, code.clone(), interval, now);
                if self.casting.is_some_and(|(cast, _)| failed.cast == Some(cast)) {
                    self.casting = None;
                }
                self.resolve(index, failed.skill, &format!("refused {code}"));
                return true;
            }
            ServerMessage::SkillInterrupted(interrupted) if interrupted.caster == me => {
                // After a `SkillFailed` for the same cast (SKS-036) the cast is already resolved.
                if let Some(index) = self.position(|pending| pending.cast == Some(interrupted.cast)) {
                    let skill = self.pending.get(index).map_or(0, |pending| pending.skill);
                    let reason = format!("interrupted {}", snake(&format!("{:?}", interrupted.reason)));
                    *self
                        .counts
                        .entry(skill)
                        .or_default()
                        .refused
                        .entry(reason.clone())
                        .or_default() += 1;
                    self.resolve(Some(index), skill, &reason);
                }
                if self.casting.is_some_and(|(cast, _)| cast == interrupted.cast) {
                    self.casting = None;
                }
            }
            ServerMessage::Cooldowns(cooldowns) => {
                if cooldowns.full {
                    self.cooldowns.clear();
                }
                for entry in &cooldowns.entries {
                    let key = match entry.key {
                        CooldownKey::Skill => Key::Skill(entry.id),
                        CooldownKey::Group => Key::Group(entry.id),
                    };
                    match Duration::try_from_secs_f32(entry.remaining) {
                        Ok(remaining) if !remaining.is_zero() => {
                            self.cooldowns.insert(key, now + remaining);
                        }
                        _ => {
                            self.cooldowns.remove(&key);
                        }
                    }
                }
            }
            _ => {}
        }
        false
    }

    /// The per-skill counts since the last call.
    pub fn take_counts(&mut self) -> BTreeMap<u32, SkillCount> {
        std::mem::take(&mut self.counts)
    }

    /// The cast lines since the last call, as `cast <skill> at <target>: <result>`.
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
}

/// A party member's vitals as the party messages give them (NQS-065).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    /// Present while the member is in the bot's zone.
    pub entity: Option<EntityId>,
    pub hp: u32,
    pub hp_max: u32,
    pub online: bool,
}

/// The bot's party members by character, from `PartyMember`, `PartyVitals`, `PartyMemberInfo`,
/// `PartyRemoved` and `PartyDisbanded`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Members(pub BTreeMap<CharId, Member>);

impl Members {
    pub fn apply(&mut self, message: &ServerMessage) {
        match message {
            ServerMessage::PartyMember(update) => {
                let member = &update.member;
                self.0.insert(
                    member.id,
                    Member {
                        name: member.name.clone(),
                        entity: member.entity,
                        hp: member.hp,
                        hp_max: member.hp_max,
                        online: member.online,
                    },
                );
            }
            ServerMessage::PartyVitals(vitals) => {
                for vital in &vitals.vitals {
                    if let Some(member) = self.0.get_mut(&vital.member) {
                        member.hp = vital.hp;
                        member.hp_max = vital.hp_max;
                    }
                }
            }
            ServerMessage::PartyMemberInfo(info) => {
                if let Some(member) = self.0.get_mut(&info.member) {
                    member.entity = info.entity;
                    member.online = info.online;
                }
            }
            ServerMessage::PartyRemoved(removed) => {
                self.0.remove(&removed.member);
            }
            ServerMessage::PartyDisbanded(_) => self.0.clear(),
            _ => {
                // Between vitals (paced by the server, NQS-065), a strike or skill hit seen on a
                // member gives its hp fraction.
                for (entity, percent) in hp_seen(message) {
                    for member in self.0.values_mut().filter(|member| member.entity == Some(entity)) {
                        member.hp = scaled(member.hp_max, percent);
                    }
                }
            }
        }
    }
}

/// The hp percentages a message shows of the entities it hits: `AttackResult.target_hp_pct`
/// and each `SkillHit.hp_pct` of a `SkillEffect`.
pub fn hp_seen(message: &ServerMessage) -> Vec<(EntityId, u8)> {
    match message {
        ServerMessage::AttackResult(result) => vec![(result.target, result.target_hp_pct)],
        ServerMessage::SkillEffect(effect) => effect
            .entries
            .iter()
            .map(|entry| (entry.target, entry.hp_pct))
            .collect(),
        _ => Vec::new(),
    }
}

/// `percent` % of `hp_max`, rounded down but at least 1 while the percentage is above 0.
pub fn scaled(hp_max: u32, percent: u8) -> u32 {
    let hp = u64::from(hp_max) * u64::from(percent.min(100)) / 100;
    let hp = u32::try_from(hp).unwrap_or(hp_max);
    if percent > 0 { hp.max(1) } else { hp }
}

/// The one to heal of `candidates` (entity, hp, hp_max): the living one with the lowest hp
/// fraction under `below_percent`, the lowest entity ID among equals; `None` when no one is
/// under it.
pub fn heal_target(
    candidates: impl IntoIterator<Item = (EntityId, u32, u32)>,
    below_percent: f32,
) -> Option<EntityId> {
    let threshold = f64::from(below_percent) / 100.0;
    candidates
        .into_iter()
        .filter(|&(_, hp, hp_max)| hp > 0 && hp_max > 0)
        .map(|(entity, hp, hp_max)| (entity, f64::from(hp) / f64::from(hp_max)))
        .filter(|&(_, fraction)| fraction < threshold)
        .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)))
        .map(|(entity, _)| entity)
}

/// Spends free skill points until each page holds its points (`--skill-tabs`, SKS-022), as far
/// as the free points allow: on entering and whenever a `SkillPoints` shows free points it has
/// not spent. A page the server refused is not asked again until points come from elsewhere (a
/// GM, a level, a reset or a class change).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillTabs {
    wanted: Vec<(u8, u16)>,
    /// Spends sent and not yet answered, in order.
    sent: VecDeque<(u8, u16)>,
    refused: BTreeSet<u8>,
}

impl SkillTabs {
    pub fn new(wanted: &[(u8, u16)]) -> Self {
        Self {
            wanted: wanted.to_vec(),
            ..Self::default()
        }
    }

    /// Takes a `SkillPoints`: logs what an own spend did and queues the spends the free points
    /// now allow. Returns the requests and the log lines.
    pub fn apply(&mut self, points: &SkillPoints) -> (Vec<ClientMessage>, Vec<String>) {
        let mut log = Vec::new();
        let held: BTreeMap<u8, u16> = points.pages.iter().map(|page| (page.page, page.points)).collect();
        let holds = |page: u8| held.get(&page).copied().unwrap_or(0);
        match points.reason {
            SkillPointsReason::Spend | SkillPointsReason::Refused => {
                let Some((page, count)) = self.sent.pop_front() else {
                    return (Vec::new(), log);
                };
                if points.reason == SkillPointsReason::Refused {
                    self.refused.insert(page);
                    self.sent.clear();
                    log.push(format!(
                        "skill point spend of {count} on page {page} refused: the page holds {}, {} free",
                        holds(page),
                        points.free
                    ));
                } else {
                    log.push(format!(
                        "spent {count} skill points on page {page}: the page holds {}, {} free",
                        holds(page),
                        points.free
                    ));
                }
            }
            _ => self.refused.clear(),
        }
        if !self.sent.is_empty() || self.wanted.is_empty() {
            return (Vec::new(), log);
        }
        let mut free = points.free;
        let mut requests = Vec::new();
        for &(page, wanted) in &self.wanted {
            if self.refused.contains(&page) {
                continue;
            }
            let mut need = wanted.saturating_sub(holds(page));
            while need > 0 && free > 0 {
                let count = need.min(free).min(SPEND_MAX);
                requests.push(ClientMessage::SkillPointSpend(cs_proto::SkillPointSpend {
                    page,
                    points: u8::try_from(count).unwrap_or(u8::MAX),
                }));
                self.sent.push_back((page, count));
                need -= count;
                free -= count;
            }
            if need > 0 && matches!(points.reason, SkillPointsReason::Enter | SkillPointsReason::Gm) {
                log.push(format!(
                    "skill page {page} holds {} of {wanted} points: not enough free points",
                    wanted - need
                ));
            }
        }
        (requests, log)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

    use cs_proto::{
        CooldownEntry, Cooldowns, Detail, PartyVital, PartyVitals, SkillCastStart, SkillCode, SkillFailed,
        SkillFire, SkillInterrupted, SkillInterruptedReason, SkillPagePoints, SkillPointSpend,
    };

    use super::*;

    const ME: EntityId = 1000;
    const MONSTER: EntityId = 77;
    const SECOND: Duration = Duration::from_secs(1);

    fn book() -> Arc<SkillBook> {
        let info = |aim, mp_cost, cooldown_group| SkillInfo {
            aim,
            mp_cost,
            cooldown_group,
        };
        Arc::new(SkillBook::from([
            (11, info(Aim::Target, 5, 0)),
            (12, info(Aim::Ground, 5, 0)),
            (13, info(Aim::AroundSelf, 50, 3)),
            (14, info(Aim::Caster, 0, 3)),
            (21, info(Aim::FriendOrSelf, 0, 0)),
        ]))
    }

    fn fire(skill: u32, seq: Option<u16>, cast: u32, cooldown: f32) -> ServerMessage {
        ServerMessage::SkillFire(SkillFire {
            caster: ME,
            cast,
            skill,
            target: None,
            point: None,
            item: None,
            landing: 0.0,
            seq,
            cooldown: Some(cooldown),
        })
    }

    fn failed(skill: u32, seq: u16, code: SkillCode) -> ServerMessage {
        ServerMessage::SkillFailed(SkillFailed {
            seq: Some(seq),
            cast: None,
            skill,
            code,
            detail: Detail::default(),
            caster: None,
        })
    }

    /// SKS-032 (engine #93): with the release's data a ground skill names the target's position,
    /// a self or around-self skill nothing, the others the target; without it a cast names both.
    #[test]
    fn sks_032_a_cast_is_aimed_as_the_skills_aim_says() {
        let book = book();
        let at = [3.0, 1.0, 4.0];
        assert_eq!(
            aim(book.get(&11), ME, MONSTER, at),
            Aimed {
                target: Some(MONSTER),
                point: None,
                at: "entity 77".into()
            }
        );
        assert_eq!(
            aim(book.get(&12), ME, MONSTER, at),
            Aimed {
                target: None,
                point: Some(at),
                at: "(3.0, 4.0)".into()
            }
        );
        for skill in [13, 14] {
            assert_eq!(
                aim(book.get(&skill), ME, MONSTER, at),
                Aimed {
                    target: None,
                    point: None,
                    at: "self".into()
                }
            );
        }
        assert_eq!(aim(book.get(&21), ME, ME, at).at, "self");
        assert_eq!(
            aim(None, ME, MONSTER, at),
            Aimed {
                target: Some(MONSTER),
                point: Some(at),
                at: "entity 77".into()
            }
        );
    }

    /// SKS-037 (engine #93): the rotation casts the skills in turn, skipping one whose cooldown
    /// (from its own fire, its group's, or `Cooldowns`) runs or whose mana cost the bot lacks.
    #[test]
    fn sks_037_the_rotation_takes_skills_in_turn_as_cooldowns_and_mana_allow() {
        let mut caster = Caster::new(book());
        let skills = [11, 12, 13];
        let now = Duration::ZERO;
        assert_eq!(caster.next(Rotation::Strike, &skills, now, Some(100)), Some(11));
        assert_eq!(caster.next(Rotation::Strike, &skills, now, Some(100)), Some(12));
        assert_eq!(caster.next(Rotation::Strike, &skills, now, Some(100)), Some(13));
        assert_eq!(caster.next(Rotation::Strike, &skills, now, Some(100)), Some(11));
        // 13 costs 50: with 20 mana the rotation passes it.
        assert_eq!(caster.next(Rotation::Strike, &skills, now, Some(20)), Some(12));
        assert_eq!(caster.next(Rotation::Strike, &skills, now, Some(20)), Some(11));
        // The heal rotation keeps its own place.
        assert_eq!(caster.next(Rotation::Heal, &[21], now, None), Some(21));

        // 11 fires with a 3 s cooldown: skipped for 3 s. 14 fires and holds group 3, so 13 waits.
        caster.sent(1, 11, "entity 77".into(), now);
        caster.apply(ME, &fire(11, Some(1), 5, 3.0), SECOND, now);
        caster.apply(ME, &fire(14, None, 6, 2.0), SECOND, now);
        assert!(!caster.ready(11, SECOND, None) && !caster.ready(13, SECOND, None));
        assert!(caster.ready(12, SECOND, None));
        assert!(caster.ready(13, SECOND * 2, None) && caster.ready(11, SECOND * 3, None));
        // `Cooldowns` sets and ends keys; `full` replaces them all.
        let cooldowns =
            |full, entries: Vec<CooldownEntry>| ServerMessage::Cooldowns(Cooldowns { full, entries });
        caster.apply(
            ME,
            &cooldowns(
                false,
                vec![CooldownEntry {
                    key: CooldownKey::Skill,
                    id: 12,
                    remaining: 5.0,
                    total: 5.0,
                }],
            ),
            SECOND,
            now,
        );
        assert!(!caster.ready(12, SECOND * 4, None));
        caster.apply(ME, &cooldowns(true, Vec::new()), SECOND, now);
        assert!(caster.ready(12, SECOND, None) && caster.ready(11, SECOND, None));
        let counts = caster.take_counts();
        assert_eq!((counts[&11].casts, counts[&11].fired), (1, 1));
        assert_eq!(
            caster.take_log(),
            ["cast 11 at entity 77: fired", "cast 14: fired"]
        );
    }

    /// Engine #93: a refused skill is held back for the skill interval, then twice as long after
    /// each further refusal, up to [`BACKOFF_LIMIT`]; a fire ends the back-off. Each answer is
    /// logged as `cast <skill> at <target>: <result>` and counted per skill.
    #[test]
    fn sks_031_refused_casts_back_off_and_are_logged_and_counted() {
        let mut caster = Caster::new(Arc::default());
        let interval = SECOND * 2;
        let mut now = Duration::ZERO;
        caster.sent(1, 31, "entity 77".into(), now);
        assert!(caster.busy(now));
        assert!(caster.apply(ME, &failed(31, 1, SkillCode::NotKnown), interval, now));
        assert!(!caster.busy(now));
        assert!(!caster.ready(31, now + interval - SECOND / 10, None));
        assert!(caster.ready(31, now + interval, None));
        now += interval;
        caster.sent(2, 31, "entity 77".into(), now);
        caster.apply(ME, &failed(31, 2, SkillCode::TooFar), interval, now);
        assert!(!caster.ready(31, now + interval * 2 - SECOND / 10, None));
        assert!(caster.ready(31, now + interval * 2, None));
        for seq in 3..20 {
            caster.sent(seq, 31, "entity 77".into(), now);
            caster.apply(ME, &failed(31, seq, SkillCode::TooFar), interval, now);
        }
        assert!(!caster.ready(31, now + BACKOFF_LIMIT - SECOND, None));
        assert!(caster.ready(31, now + BACKOFF_LIMIT, None));
        // Spent points free every back-off.
        caster.forgive();
        assert!(caster.ready(31, now, None));
        // A fire ends the back-off.
        caster.sent(20, 31, "entity 77".into(), now);
        caster.apply(ME, &failed(31, 20, SkillCode::Cooldown), interval, now);
        caster.sent(21, 31, "entity 77".into(), now + interval);
        caster.apply(ME, &fire(31, Some(21), 9, 0.0), interval, now + interval);
        assert!(caster.ready(31, now + interval, None));

        let log = caster.take_log();
        assert_eq!(log[0], "cast 31 at entity 77: refused not_known");
        assert_eq!(log[1], "cast 31 at entity 77: refused too_far");
        assert_eq!(log.last().unwrap(), "cast 31 at entity 77: fired");
        let count = &caster.take_counts()[&31];
        assert_eq!((count.casts, count.fired), (21, 1));
        assert_eq!(count.refused["not_known"], 1);
        assert_eq!(count.refused["too_far"], 18);
        assert_eq!(count.refused["cooldown"], 1);
    }

    /// SKS-034, SKS-035: a main cast with a cast time holds the next cast back (and the bot
    /// still) until it fires or is interrupted; an interruption after a `SkillFailed` for the
    /// same cast is not counted twice.
    #[test]
    fn sks_034_a_running_main_cast_holds_the_next_one_back() {
        let mut caster = Caster::new(Arc::default());
        caster.sent(7, 41, "entity 77".into(), Duration::ZERO);
        caster.apply(
            ME,
            &ServerMessage::SkillCastStart(SkillCastStart {
                caster: ME,
                cast: 300,
                skill: 41,
                target: Some(MONSTER),
                point: None,
                cast_time: 2.0,
                seq: Some(7),
            }),
            SECOND,
            Duration::ZERO,
        );
        assert!(caster.casting(SECOND) && caster.busy(SECOND * 2));
        caster.apply(
            ME,
            &ServerMessage::SkillInterrupted(SkillInterrupted {
                caster: ME,
                cast: 300,
                reason: SkillInterruptedReason::Moved,
            }),
            SECOND,
            SECOND,
        );
        assert!(!caster.casting(SECOND) && !caster.busy(SECOND));
        assert_eq!(caster.take_log(), ["cast 41 at entity 77: interrupted moved"]);

        caster.sent(8, 41, "entity 77".into(), SECOND * 2);
        caster.apply(
            ME,
            &ServerMessage::SkillCastStart(SkillCastStart {
                caster: ME,
                cast: 301,
                skill: 41,
                target: Some(MONSTER),
                point: None,
                cast_time: 2.0,
                seq: Some(8),
            }),
            SECOND,
            SECOND * 2,
        );
        caster.apply(
            ME,
            &ServerMessage::SkillFailed(SkillFailed {
                seq: None,
                cast: Some(301),
                skill: 41,
                code: SkillCode::TooFar,
                detail: Detail::default(),
                caster: None,
            }),
            SECOND,
            SECOND * 4,
        );
        caster.apply(
            ME,
            &ServerMessage::SkillInterrupted(SkillInterrupted {
                caster: ME,
                cast: 301,
                reason: SkillInterruptedReason::Failed,
            }),
            SECOND,
            SECOND * 4,
        );
        assert!(!caster.casting(SECOND * 4));
        let refused = &caster.take_counts()[&41].refused;
        assert_eq!(
            refused.clone(),
            BTreeMap::from([("interrupted moved".to_owned(), 1), ("too_far".to_owned(), 1)])
        );
    }

    /// NQS-065 (engine #93): the heal goes to the living member with the lowest hp fraction
    /// under the threshold, the bot included; with no one under it, to no one. Member hp comes
    /// from `PartyMember` and `PartyVitals`.
    #[test]
    fn nqs_065_the_heal_goes_to_the_lowest_member_under_the_threshold() {
        let candidates = [(1, 95, 100), (2, 60, 100), (3, 30, 200), (4, 0, 100), (5, 50, 0)];
        assert_eq!(heal_target(candidates, 90.0), Some(3));
        assert_eq!(heal_target(candidates[..2].iter().copied(), 90.0), Some(2));
        assert_eq!(heal_target(candidates[..2].iter().copied(), 50.0), None);
        // Exactly at the threshold is not under it; ties go to the lower ID.
        assert_eq!(heal_target([(9, 90, 100)], 90.0), None);
        assert_eq!(heal_target([(9, 50, 100), (8, 5, 10)], 90.0), Some(8));
        assert_eq!(heal_target([], 90.0), None);

        let mut members = Members::default();
        members.apply(&ServerMessage::PartyMember(cs_proto::PartyMember {
            member: cs_proto::Member {
                id: 41,
                entity: Some(501),
                name: "Mender".into(),
                leader: false,
                level: 1,
                class: 1,
                race: 1,
                nation: 1,
                hp: 100,
                hp_max: 100,
                mp: 0,
                mp_max: 0,
                zone: 1,
                online: true,
            },
        }));
        members.apply(&ServerMessage::PartyVitals(PartyVitals {
            vitals: vec![PartyVital {
                member: 41,
                hp: 40,
                hp_max: 100,
                mp: 0,
                mp_max: 0,
            }],
        }));
        assert_eq!((members.0[&41].hp, members.0[&41].entity), (40, Some(501)));
        // A strike seen on the member between vitals gives its hp fraction.
        members.apply(&ServerMessage::AttackResult(cs_proto::AttackResult {
            attacker: 9,
            target: 501,
            result: cs_proto::AttackOutcome::Hit,
            damage: 15,
            target_hp_pct: 25,
            kind: None,
        }));
        assert_eq!(members.0[&41].hp, 25);
        assert_eq!((scaled(7, 1), scaled(7, 0), scaled(7, 200)), (1, 0, 7));
        members.apply(&ServerMessage::PartyRemoved(cs_proto::PartyRemoved {
            member: 41,
            reason: cs_proto::PartyRemovedReason::Left,
        }));
        assert!(members.0.is_empty());
    }

    fn points(reason: SkillPointsReason, free: u16, pages: &[(u8, u16)]) -> SkillPoints {
        SkillPoints {
            reason,
            free,
            pages: pages
                .iter()
                .map(|&(page, points)| SkillPagePoints { page, points })
                .collect(),
        }
    }

    fn spends(requests: &[ClientMessage]) -> Vec<(u8, u8)> {
        requests
            .iter()
            .map(|request| match request {
                ClientMessage::SkillPointSpend(SkillPointSpend { page, points }) => (*page, *points),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    /// SKS-022 (engine #93): `--skill-tabs` spends free points until each page holds its points,
    /// in page order, as far as the free points allow and at most 100 a request; it logs each
    /// spend and refusal, asks a refused page again only when points come from elsewhere, and
    /// spends points a GM gives later.
    #[test]
    fn sks_022_skill_tabs_spend_the_free_points_page_by_page() {
        let mut tabs = SkillTabs::new(&[(1, 150), (2, 30)]);
        // On entering with none free: nothing to spend, and the shortfall is logged.
        let (requests, log) = tabs.apply(&points(SkillPointsReason::Enter, 0, &[]));
        assert!(requests.is_empty());
        assert_eq!(log.len(), 2, "{log:?}");
        // A GM gives 170: 150 on page 1 in two requests, 20 on page 2.
        let (requests, _) = tabs.apply(&points(SkillPointsReason::Gm, 170, &[]));
        assert_eq!(spends(&requests), [(1, 100), (1, 50), (2, 20)]);
        // The answers log what was spent; no new requests while some are unanswered.
        let (requests, log) = tabs.apply(&points(SkillPointsReason::Spend, 70, &[(1, 100)]));
        assert!(requests.is_empty());
        assert_eq!(
            log,
            ["spent 100 skill points on page 1: the page holds 100, 70 free"]
        );
        tabs.apply(&points(SkillPointsReason::Spend, 20, &[(1, 150)]));
        let (requests, log) = tabs.apply(&points(SkillPointsReason::Refused, 20, &[(1, 150)]));
        assert!(requests.is_empty(), "{requests:?}");
        assert_eq!(
            log,
            ["skill point spend of 20 on page 2 refused: the page holds 0, 20 free"]
        );
        // A level's points: page 2 is asked again.
        let (requests, _) = tabs.apply(&points(SkillPointsReason::Level, 25, &[(1, 150)]));
        assert_eq!(spends(&requests), [(2, 25)]);
        tabs.apply(&points(SkillPointsReason::Spend, 0, &[(1, 150), (2, 25)]));
        // Pages that hold their points ask for nothing.
        let mut done = SkillTabs::new(&[(1, 10)]);
        assert!(
            done.apply(&points(SkillPointsReason::Enter, 50, &[(1, 10)]))
                .0
                .is_empty()
        );
        // Without --skill-tabs nothing is spent.
        assert!(
            SkillTabs::new(&[])
                .apply(&points(SkillPointsReason::Gm, 50, &[]))
                .0
                .is_empty()
        );
    }

    #[test]
    fn srv_010_codes_read_as_snake_case() {
        assert_eq!(snake("NotKnown"), "not_known");
        assert_eq!(snake("NoMp"), "no_mp");
        assert_eq!(snake("Self_"), "self");
    }
}
