//! A load bot's party (`--party`, engine #85), following the server's party rules (NQS-060 to
//! NQS-064). The bots of one `load` process form parties of up to `--party-size` bots: the first
//! bot of each party invites the others as they enter the world, and they accept its invitation
//! only. With `--party-invite <names>` the first party's leader also invites those characters (a
//! GM client watching the party's hit points, the bots of another process), each taking one of
//! the first party's places.
//!
//! **Joining another process's party** (`--party-join <leader>`, engine #93). The bots of a
//! process that joins form no party of their own: each accepts an invitation only from the named
//! character and declines every other. One already in a party ignores the named character's
//! invitation. When the leader leaves the world, the bot waits for its next invitation. So one
//! `load` process per class can make one party: the leading process invites the others' bots by
//! name with `--party-invite`, and they run with `--party-join`.
//!
//! [`Party`] is a state machine with no I/O and no clock of its own, as the walker is: the caller
//! gives it the time, hands it the party messages the server sent and sends the messages it
//! queues. The bots of a process share a [`Roster`]: who is in the world under which name, and
//! who leads a party.
//!
//! **Who invites.** A party's inviter is the first of its bots that is in the world and leads a
//! party, else the first of its bots in the world. So bot 0 of a party invites; when it leaves
//! the world, the server's `party.leader_leaves` decides (NQS-063): with `promote` (the default)
//! the promoted bot leads and goes on inviting; with `disband` the first bot left in the world
//! invites the others again, which re-forms the party. A bot that is invited by anyone other
//! than its party's inviter declines.
//!
//! **Pacing.** The server ignores an invitation sent within `party.invite_interval` (1 s by
//! default) of the inviter's last, and the same name again within 3 s (NQS-061), without an
//! answer. An inviter sends at most one invitation per [`INVITE_GAP`], asks each bot again after
//! [`INVITE_RETRY`] while it is not a member, and asks each outside character at most every
//! [`OUTSIDE_RETRY`] while there is room (the first time at once), until that one joins.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cs_proto::{CharId, ClientMessage, PartyAnswer, PartyInvite, ServerMessage};

/// The time between two invitations of one inviter: above the default `party.invite_interval`.
pub const INVITE_GAP: Duration = Duration::from_millis(1500);
/// The time before an inviter asks a bot of its party again.
pub const INVITE_RETRY: Duration = Duration::from_secs(5);
/// The time before an inviter asks the outside character (`--party-invite`) again.
pub const OUTSIDE_RETRY: Duration = Duration::from_secs(30);

/// How the bots of one process split into parties (`--party`, `--party-size`, `--party-invite`),
/// or whose party they join (`--party-join`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The bots of the process.
    pub bots: usize,
    /// The most members a party has: the realm's `party.max_size` (2 – 64).
    pub size: usize,
    /// The characters the first party's leader also invites, in order (`--party-invite`).
    pub outside: Vec<String>,
    /// The character whose invitation alone the bots accept (`--party-join`): they form no party
    /// of their own.
    pub join: Option<String>,
}

impl Plan {
    /// The bots of the first party: one place fewer for each outside character, at least one.
    fn first(&self) -> usize {
        self.size.max(2).saturating_sub(self.outside.len()).max(1)
    }

    /// The bots of bot `index`'s party, in bot order. Bots fill the parties in order: the first
    /// takes `size` bots (one fewer for each outside character), each later one `size`. `None`
    /// for a bot past the process's bots (the census bot), for a lone last bot, which has no one
    /// to form a party with, and for every bot of a process that joins another's party.
    pub fn group(&self, index: usize) -> Option<Range<usize>> {
        if index >= self.bots || self.join.is_some() {
            return None;
        }
        let first = self.first();
        let size = self.size.max(2);
        let start = match index.checked_sub(first) {
            None => 0,
            Some(after) => first + after / size * size,
        };
        let end = (start + if start == 0 { first } else { size }).min(self.bots);
        let range = start..end;
        (range.len() > 1 || (start == 0 && !self.outside.is_empty())).then_some(range)
    }

    /// The parties the bots form, each as its range of bots.
    pub fn parties(&self) -> Vec<Range<usize>> {
        let mut parties = Vec::new();
        let mut index = 0;
        while index < self.bots {
            match self.group(index) {
                Some(range) => {
                    index = range.end;
                    parties.push(range);
                }
                None => index += 1,
            }
        }
        parties
    }
}

/// One bot's line in the [`Roster`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Slot {
    /// The character's name while the bot is in the world.
    name: Option<String>,
    /// Whether it leads a party.
    leads: bool,
}

/// What the bots of one process know of each other: which are in the world under which name, and
/// which lead a party. Shared by every bot's [`Party`].
#[derive(Debug, Default)]
pub struct Roster {
    slots: Mutex<Vec<Slot>>,
}

impl Roster {
    pub fn new(bots: usize) -> Arc<Self> {
        Arc::new(Self {
            slots: Mutex::new(vec![Slot::default(); bots]),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&mut Vec<Slot>) -> T) -> T {
        f(&mut self.slots.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn set(&self, index: usize, slot: Slot) {
        self.with(|slots| {
            if let Some(line) = slots.get_mut(index) {
                *line = slot;
            }
        });
    }

    /// Bot `index` is in the world as `name`.
    pub fn enter(&self, index: usize, name: &str) {
        self.set(
            index,
            Slot {
                name: Some(name.to_owned()),
                leads: false,
            },
        );
    }

    /// Bot `index` has left the world.
    pub fn leave(&self, index: usize) {
        self.set(index, Slot::default());
    }

    fn set_leads(&self, index: usize, leads: bool) {
        self.with(|slots| {
            if let Some(slot) = slots.get_mut(index) {
                slot.leads = leads && slot.name.is_some();
            }
        });
    }

    /// The name of bot `index` while it is in the world.
    pub fn name(&self, index: usize) -> Option<String> {
        self.with(|slots| slots.get(index).and_then(|slot| slot.name.clone()))
    }

    /// The bots of `group` in the world, with their names.
    fn present(&self, group: Range<usize>) -> Vec<(usize, String)> {
        self.with(|slots| {
            group
                .filter_map(|index| Some((index, slots.get(index)?.name.clone()?)))
                .collect()
        })
    }

    /// The inviter of the party of the bots `group`: the first of them in the world that leads a
    /// party, else the first of them in the world.
    pub fn inviter(&self, group: Range<usize>) -> Option<usize> {
        self.with(|slots| {
            let present = |index: &usize| slots.get(*index).is_some_and(|slot| slot.name.is_some());
            group
                .clone()
                .filter(present)
                .find(|&index| slots.get(index).is_some_and(|slot| slot.leads))
                .or_else(|| group.clone().find(present))
        })
    }
}

/// Names compare as the server folds them for lookups (case aside).
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The party a bot is in, as the server has told it (NQS-062: `PartyInfo`, then a `PartyMember`
/// per member).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Formed {
    pub id: u32,
    pub leader: CharId,
    pub members: BTreeMap<CharId, String>,
    pub max_size: usize,
}

impl Formed {
    pub fn has(&self, name: &str) -> bool {
        self.members.values().any(|member| same_name(member, name))
    }
}

/// One bot's part in its party. See the module documentation.
#[derive(Debug)]
pub struct Party {
    index: usize,
    group: Range<usize>,
    /// The outside characters, for the first party's bots only.
    outside: Vec<String>,
    /// The character whose invitation alone the bot accepts (`--party-join`).
    join: Option<String>,
    size: usize,
    roster: Arc<Roster>,
    me: CharId,
    formed: Option<Formed>,
    /// When the inviter last asked each name (lower case).
    asked: BTreeMap<String, Duration>,
    next_invite: Duration,
    /// When each outside character (lower case) may be asked again; one never asked is asked at
    /// once.
    next_outside: BTreeMap<String, Duration>,
    /// The outside characters (lower case) that have joined this bot's party, so they are not
    /// asked again until that party ends.
    outside_joined: BTreeSet<String>,
    out: Vec<ClientMessage>,
    log: Vec<String>,
}

impl Party {
    /// Bot `index` of `plan`, in the world as the character `me` named `name` at `now`: it enters
    /// the roster. `None` when the plan gives the bot no party and has it join none.
    pub fn new(
        index: usize,
        plan: &Plan,
        roster: Arc<Roster>,
        (me, name): (CharId, &str),
        now: Duration,
    ) -> Option<Self> {
        let group = match plan.join {
            // A joining bot is alone in its group: it never invites.
            Some(_) => (index < plan.bots).then_some(index..index + 1)?,
            None => plan.group(index)?,
        };
        roster.enter(index, name);
        Some(Self {
            index,
            outside: if group.start == 0 && plan.join.is_none() {
                plan.outside.clone()
            } else {
                Vec::new()
            },
            join: plan.join.clone(),
            group,
            size: plan.size,
            roster,
            me,
            formed: None,
            asked: BTreeMap::new(),
            next_invite: now,
            next_outside: BTreeMap::new(),
            outside_joined: BTreeSet::new(),
            out: Vec::new(),
            log: Vec::new(),
        })
    }

    /// The party the bot is in.
    pub fn formed(&self) -> Option<&Formed> {
        self.formed.as_ref()
    }

    /// Whether the bot leads its party.
    pub fn leads(&self) -> bool {
        self.formed
            .as_ref()
            .is_some_and(|formed| formed.leader == self.me)
    }

    /// Whether the bot is its party's inviter now; a joining bot never is.
    pub fn is_inviter(&self) -> bool {
        self.join.is_none() && self.roster.inviter(self.group.clone()) == Some(self.index)
    }

    /// The messages queued since the last call, in order.
    pub fn take_messages(&mut self) -> Vec<ClientMessage> {
        std::mem::take(&mut self.out)
    }

    /// The log lines since the last call.
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    fn invite(&mut self, now: Duration, name: String) {
        self.log.push(format!("invites {name} to its party"));
        self.asked.insert(name.to_lowercase(), now);
        self.next_invite = now + INVITE_GAP;
        self.out.push(ClientMessage::PartyInvite(PartyInvite { name }));
    }

    /// The inviter's invitations at `now`, while it is alive (the server refuses a dead inviter
    /// as `busy`, NQS-061 step 5).
    pub fn act(&mut self, now: Duration, alive: bool) {
        if !alive || now < self.next_invite || !self.is_inviter() {
            return;
        }
        // NQS-061 step 2: only a party's leader invites.
        if self.formed.is_some() && !self.leads() {
            return;
        }
        let (members, size) = self.formed.as_ref().map_or((1, self.size), |formed| {
            (formed.members.len().max(1), formed.max_size.min(self.size))
        });
        if members >= size {
            return;
        }
        let member = |name: &str| self.formed.as_ref().is_some_and(|formed| formed.has(name));
        // The outside characters in order, each at once and then at most every 30 s.
        let outside = self
            .outside
            .iter()
            .find(|name| {
                let key = name.to_lowercase();
                !self.outside_joined.contains(&key)
                    && !member(name)
                    && self.next_outside.get(&key).is_none_or(|&at| now >= at)
            })
            .cloned();
        if let Some(outside) = outside {
            self.next_outside
                .insert(outside.to_lowercase(), now + OUTSIDE_RETRY);
            self.invite(now, outside);
            return;
        }
        // Bots never asked first, in order, then the one asked longest ago.
        let next = self
            .roster
            .present(self.group.clone())
            .into_iter()
            .filter(|(index, name)| *index != self.index && !member(name))
            .map(|(_, name)| (self.asked.get(&name.to_lowercase()).copied(), name))
            .filter(|&(asked, _)| asked.is_none_or(|at| now.saturating_sub(at) >= INVITE_RETRY))
            .min_by_key(|&(asked, _)| asked)
            .map(|(_, name)| name);
        if let Some(name) = next {
            self.invite(now, name);
        }
    }

    /// The party ended for this bot.
    fn ended(&mut self, why: String) {
        self.formed = None;
        self.outside_joined.clear();
        self.asked.clear();
        self.log.push(why);
    }

    /// Applies one server message; others than the party's are ignored.
    pub fn apply(&mut self, message: &ServerMessage) {
        match message {
            ServerMessage::PartyInvited(invited) => {
                let inviter = match &self.join {
                    Some(leader) => Some(leader.clone()),
                    None => self
                        .roster
                        .inviter(self.group.clone())
                        .filter(|&index| index != self.index)
                        .and_then(|index| self.roster.name(index)),
                };
                let from_inviter = inviter.is_some_and(|inviter| same_name(&inviter, &invited.name));
                if self.join.is_some() && from_inviter && self.formed.is_some() {
                    // Already in a party (led by someone else): no answer at all.
                    self.log.push(format!(
                        "ignores the party invitation of {}: already in a party",
                        invited.name
                    ));
                    return;
                }
                let accept = self.formed.is_none() && from_inviter;
                self.log.push(format!(
                    "{} the party invitation of {}",
                    if accept { "accepts" } else { "declines" },
                    invited.name
                ));
                self.out.push(ClientMessage::PartyAnswer(PartyAnswer {
                    from: invited.from,
                    accept,
                    blocked: false,
                }));
            }
            ServerMessage::PartyInfo(info) => {
                self.log.push(format!("is in party {}", info.party));
                self.formed = Some(Formed {
                    id: info.party,
                    leader: info.leader,
                    members: BTreeMap::new(),
                    max_size: usize::from(info.max_size),
                });
            }
            ServerMessage::PartyMember(joined) => {
                let member = &joined.member;
                if let Some(formed) = &mut self.formed {
                    if formed.members.insert(member.id, member.name.clone()).is_none() && member.id != self.me
                    {
                        self.log
                            .push(format!("party {}: {} is a member", formed.id, member.name));
                        if member.leader && self.join.is_some() {
                            self.log
                                .push(format!("joined party {} led by {}", formed.id, member.name));
                        }
                    }
                    if member.leader {
                        formed.leader = member.id;
                    }
                }
                if let Some(outside) = self
                    .outside
                    .iter()
                    .find(|outside| same_name(outside, &member.name))
                {
                    self.outside_joined.insert(outside.to_lowercase());
                }
            }
            ServerMessage::PartyRemoved(removed) if removed.member == self.me => {
                self.ended(format!("left its party ({:?})", removed.reason));
            }
            ServerMessage::PartyRemoved(removed) => {
                if let Some(formed) = &mut self.formed
                    && let Some(name) = formed.members.remove(&removed.member)
                {
                    self.log
                        .push(format!("party {}: {name} left ({:?})", formed.id, removed.reason));
                }
            }
            ServerMessage::PartyDisbanded(disbanded) => {
                self.ended(format!("its party was disbanded ({:?})", disbanded.reason));
            }
            ServerMessage::PartyLeader(leader) => {
                if let Some(formed) = &mut self.formed {
                    formed.leader = leader.member;
                    let name = formed.members.get(&leader.member).cloned().unwrap_or_default();
                    self.log.push(format!("party {}: {name} leads", formed.id));
                }
            }
            ServerMessage::PartyRefused(refused) => {
                self.log
                    .push(format!("{} refused: {:?}", refused.name, refused.code));
            }
            _ => return,
        }
        self.roster.set_leads(self.index, self.leads());
    }
}

impl Drop for Party {
    /// The bot leaves the world with its party machine.
    fn drop(&mut self) {
        self.roster.leave(self.index);
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::single_range_in_vec_init
    )]

    use cs_proto::{
        Member, PartyCode, PartyDisbanded, PartyDisbandedReason, PartyInfo, PartyInvited, PartyLeader,
        PartyLootMode, PartyMember, PartyRefused, PartyRemoved, PartyRemovedReason,
    };

    use super::*;

    const S: Duration = Duration::from_secs(1);

    fn plan(bots: usize, size: usize, outside: Option<&str>) -> Plan {
        Plan {
            bots,
            size,
            outside: outside.into_iter().map(str::to_owned).collect(),
            join: None,
        }
    }

    fn name(index: usize) -> String {
        format!("Bot{}", index + 1)
    }

    fn id(index: usize) -> CharId {
        100 + index as u64
    }

    /// The parties of every bot of `plan`, all in the world.
    fn parties(plan: &Plan) -> (Arc<Roster>, Vec<Party>) {
        let roster = Roster::new(plan.bots);
        let parties = (0..plan.bots)
            .filter_map(|index| {
                Party::new(
                    index,
                    plan,
                    roster.clone(),
                    (id(index), &name(index)),
                    Duration::ZERO,
                )
            })
            .collect();
        (roster, parties)
    }

    fn invites(messages: &[ClientMessage]) -> Vec<String> {
        messages
            .iter()
            .filter_map(|message| match message {
                ClientMessage::PartyInvite(invite) => Some(invite.name.clone()),
                _ => None,
            })
            .collect()
    }

    fn answers(messages: &[ClientMessage]) -> Vec<(CharId, bool)> {
        messages
            .iter()
            .filter_map(|message| match message {
                ClientMessage::PartyAnswer(answer) => Some((answer.from, answer.accept)),
                _ => None,
            })
            .collect()
    }

    fn invited(from: usize) -> ServerMessage {
        ServerMessage::PartyInvited(PartyInvited {
            from: id(from),
            name: name(from),
            level: 1,
            class: 1,
            expires: 60,
        })
    }

    fn info(leader: CharId) -> ServerMessage {
        ServerMessage::PartyInfo(PartyInfo {
            party: 7,
            leader,
            loot: PartyLootMode::Taker,
            max_size: 8,
        })
    }

    fn member(id: CharId, name: &str, leader: bool) -> ServerMessage {
        ServerMessage::PartyMember(PartyMember {
            member: Member {
                id,
                entity: None,
                name: name.to_owned(),
                leader,
                level: 1,
                class: 1,
                race: 1,
                nation: 1,
                hp: 100,
                hp_max: 100,
                mp: 50,
                mp_max: 50,
                zone: 1,
                online: true,
            },
        })
    }

    /// `leader` forms party 7 with `members` (bot indices; `outside` names too).
    fn form(party: &mut Party, leader: usize, members: &[usize], outside: &[&str]) {
        party.apply(&info(id(leader)));
        party.apply(&member(id(leader), &name(leader), true));
        for &index in members {
            party.apply(&member(id(index), &name(index), false));
        }
        for (n, outside) in outside.iter().enumerate() {
            party.apply(&member(900 + n as u64, outside, false));
        }
    }

    /// Bots fill parties in order: the first holds one bot fewer when an outside character takes
    /// a place; a lone last bot has no party; the census bot past the bots has none.
    #[test]
    fn nqs_060_bots_split_into_full_parties_in_order() {
        assert_eq!(plan(6, 8, None).parties(), [0..6]);
        assert_eq!(plan(6, 8, Some("Gm")).parties(), [0..6]);
        assert_eq!(plan(20, 8, None).parties(), [0..8, 8..16, 16..20]);
        assert_eq!(plan(20, 8, Some("Gm")).parties(), [0..7, 7..15, 15..20]);
        assert_eq!(plan(17, 8, None).parties(), [0..8, 8..16]);
        assert_eq!(plan(17, 8, None).group(16), None);
        assert_eq!(plan(17, 8, None).group(17), None);
        assert_eq!(plan(9, 8, Some("Gm")).group(8), Some(7..9));
        // One bot alone still invites the outside character.
        assert_eq!(plan(1, 8, Some("Gm")).parties(), [0..1]);
        assert_eq!(plan(1, 8, None).parties(), Vec::<Range<usize>>::new());
        assert_eq!(plan(5, 2, None).parties(), [0..2, 2..4]);
    }

    /// NQS-061, NQS-062 (#85): the first bot invites the others as they enter, one invitation per
    /// gap and the outside character first; the others accept its invitation only and decline
    /// any other inviter's; bots of another party never invite or accept across parties.
    #[test]
    fn nqs_061_the_first_bot_invites_the_others_who_accept_only_its_invitation() {
        let plan = plan(10, 8, Some("Overseer"));
        let (roster, mut parties) = parties(&plan);
        assert!(parties[0].is_inviter() && !parties[1].is_inviter());
        // The second party's first bot (bot 7) invites its own bots.
        assert!(parties[7].is_inviter());

        parties[0].act(Duration::ZERO, true);
        assert_eq!(invites(&parties[0].take_messages()), ["Overseer"]);
        // Within the gap, nothing.
        parties[0].act(S, true);
        assert!(parties[0].take_messages().is_empty());
        let mut asked = Vec::new();
        for step in 1..=6u32 {
            parties[0].act(INVITE_GAP * step, true);
            asked.extend(invites(&parties[0].take_messages()));
        }
        assert_eq!(asked, ["Bot2", "Bot3", "Bot4", "Bot5", "Bot6", "Bot7"]);
        // Later it asks again those that have not joined, never the other party's bots.
        for step in 7..=40u32 {
            parties[0].act(INVITE_GAP * step, true);
            asked.extend(invites(&parties[0].take_messages()));
        }
        assert!(asked.len() > 12, "{asked:?}");
        assert!(
            asked.iter().all(
                |name| ["Overseer", "Bot2", "Bot3", "Bot4", "Bot5", "Bot6", "Bot7"].contains(&name.as_str())
            ),
            "{asked:?}"
        );
        parties[7].act(Duration::ZERO, true);
        assert_eq!(invites(&parties[7].take_messages()), ["Bot9"]);

        // Bot 2 accepts bot 0's invitation, declines bot 7's and bot 3's.
        parties[1].apply(&invited(0));
        parties[1].apply(&invited(7));
        parties[1].apply(&invited(2));
        assert_eq!(
            answers(&parties[1].take_messages()),
            [(id(0), true), (id(7), false), (id(2), false)]
        );
        // Bot 9 accepts bot 7's only.
        parties[8].apply(&invited(0));
        parties[8].apply(&invited(7));
        assert_eq!(
            answers(&parties[8].take_messages()),
            [(id(0), false), (id(7), true)]
        );
        // Not a bot of the process at all.
        parties[2].apply(&ServerMessage::PartyInvited(PartyInvited {
            from: 900,
            name: "Stranger".into(),
            level: 1,
            class: 1,
            expires: 60,
        }));
        assert_eq!(answers(&parties[2].take_messages()), [(900, false)]);
        // The bot 0 invites only from the roster: one that has left is not asked.
        roster.leave(5);
        assert_eq!(roster.name(5), None);
    }

    /// NQS-062 (#85): an invited bot that is already in a party declines; the leader asks each
    /// bot that is not a member again after the retry time, never a member, and stops when the
    /// party is full.
    #[test]
    fn nqs_062_the_leader_retries_non_members_and_stops_when_full() {
        let plan = plan(4, 3, None);
        let (_roster, mut parties) = parties(&plan);
        assert_eq!(plan.parties(), [0..3]);
        let leader = &mut parties[0];
        leader.act(Duration::ZERO, true);
        assert_eq!(invites(&leader.take_messages()), ["Bot2"]);
        leader.act(INVITE_GAP, true);
        assert_eq!(invites(&leader.take_messages()), ["Bot3"]);
        // Bot 2 joined; bot 3 did not answer: asked again only after the retry time.
        form(leader, 0, &[1], &[]);
        leader.act(INVITE_GAP * 2, true);
        assert!(invites(&leader.take_messages()).is_empty());
        leader.act(INVITE_GAP + INVITE_RETRY, true);
        assert_eq!(invites(&leader.take_messages()), ["Bot3"]);
        // A dead leader invites no one (NQS-061 step 5).
        leader.act(INVITE_GAP + INVITE_RETRY * 3, false);
        assert!(leader.take_messages().is_empty());
        leader.apply(&member(id(2), &name(2), false));
        leader.act(INVITE_GAP + INVITE_RETRY * 4, true);
        assert!(leader.take_messages().is_empty(), "the party is full");
        assert!(leader.leads());

        // A member declines every invitation.
        let member_bot = &mut parties[1];
        form(member_bot, 0, &[1], &[]);
        member_bot.apply(&invited(0));
        assert_eq!(answers(&member_bot.take_messages()), [(id(0), false)]);
        assert!(!member_bot.leads());
    }

    /// #85: the outside character may accept late or never: the leader asks it at most every 30 s
    /// while there is room, goes on inviting the bots meanwhile, and stops once it joins; a party
    /// that ends lets the next one ask it again.
    #[test]
    fn nqs_061_the_outside_character_is_asked_every_30_s_until_it_joins() {
        let plan = plan(3, 8, Some("Overseer"));
        let (_roster, mut parties) = parties(&plan);
        let leader = &mut parties[0];
        let mut asked: Vec<(Duration, String)> = Vec::new();
        let mut now = Duration::ZERO;
        while now <= Duration::from_secs(70) {
            leader.act(now, true);
            for name in invites(&leader.take_messages()) {
                asked.push((now, name));
            }
            now += Duration::from_millis(100);
        }
        let outside: Vec<Duration> = asked
            .iter()
            .filter(|(_, name)| name == "Overseer")
            .map(|&(at, _)| at)
            .collect();
        assert_eq!(outside.len(), 3, "{asked:?}");
        assert!(outside.windows(2).all(|pair| pair[1] - pair[0] >= OUTSIDE_RETRY));
        assert!(asked.iter().any(|(_, name)| name == "Bot2"));
        // It refuses, joins late: never asked again.
        leader.apply(&ServerMessage::PartyRefused(PartyRefused {
            name: "Overseer".into(),
            code: PartyCode::Declined,
            detail: None,
        }));
        form(leader, 0, &[1, 2], &["overseer"]);
        let log = leader.take_log();
        assert!(
            log.iter().any(|line| line.contains("Overseer refused")),
            "{log:?}"
        );
        for second in 70..200 {
            leader.act(Duration::from_secs(second), true);
            assert!(invites(&leader.take_messages()).is_empty());
        }
        // The party ends: the next one asks it again.
        leader.apply(&ServerMessage::PartyDisbanded(PartyDisbanded {
            reason: PartyDisbandedReason::TooFew,
        }));
        assert_eq!(leader.formed(), None);
        leader.act(Duration::from_secs(200), true);
        assert_eq!(invites(&leader.take_messages()), ["Overseer"]);
    }

    /// NQS-063, NQS-064 (#85): when bot 0 leaves the world, the bot the server promotes leads and
    /// invites; with the party disbanded instead, the first bot left in the world invites the
    /// others again, and they accept it. Bot 0 back in the world accepts the new leader's
    /// invitation. A death changes nothing.
    #[test]
    fn nqs_063_the_party_is_re_formed_when_its_leader_leaves() {
        let plan = plan(4, 8, None);
        let (roster, mut parties) = parties(&plan);
        for party in &mut parties {
            form(party, 0, &[1, 2, 3], &[]);
        }
        assert!(parties[0].leads() && parties[0].is_inviter());
        // A death leaves the party as it is.
        parties[2].act(Duration::ZERO, false);
        assert!(
            parties[2]
                .formed()
                .is_some_and(|formed| formed.members.len() == 4)
        );

        // Bot 0 leaves the world; the server promotes bot 2 (`promote`).
        let gone = parties.remove(0);
        drop(gone);
        assert_eq!(roster.inviter(0..4), Some(1));
        for party in &mut parties {
            party.apply(&ServerMessage::PartyRemoved(PartyRemoved {
                member: id(0),
                reason: PartyRemovedReason::Offline,
            }));
            party.apply(&ServerMessage::PartyLeader(PartyLeader { member: id(2) }));
        }
        // Bot 3 leads now, so it is the inviter, not bot 2.
        assert_eq!(roster.inviter(0..4), Some(2));
        assert!(parties[1].is_inviter() && !parties[0].is_inviter());
        // Bot 0 comes back: the leader asks it, and it accepts the leader's invitation.
        let mut back = Party::new(0, &plan, roster.clone(), (id(0), &name(0)), S).unwrap();
        assert_eq!(roster.inviter(0..4), Some(2));
        parties[1].act(S, true);
        assert_eq!(invites(&parties[1].take_messages()), ["Bot1"]);
        back.apply(&invited(2));
        assert_eq!(answers(&back.take_messages()), [(id(2), true)]);

        // `disband`: every bot is partyless; the first in the world (bot 0) invites again.
        for party in parties.iter_mut().chain(std::iter::once(&mut back)) {
            party.apply(&ServerMessage::PartyDisbanded(PartyDisbanded {
                reason: PartyDisbandedReason::LeaderLeft,
            }));
        }
        assert_eq!(roster.inviter(0..4), Some(0));
        back.act(S * 10, true);
        assert_eq!(invites(&back.take_messages()), ["Bot2"]);
        parties[0].apply(&invited(0));
        assert_eq!(answers(&parties[0].take_messages()), [(id(0), true)]);
    }

    fn named_invite(from: CharId, name: &str) -> ServerMessage {
        ServerMessage::PartyInvited(PartyInvited {
            from,
            name: name.to_owned(),
            level: 1,
            class: 1,
            expires: 60,
        })
    }

    /// The leader's invitations, with their times, from tenth of a second `from` to `to`.
    fn run(leader: &mut Party, from: u64, to: u64, asked: &mut Vec<(Duration, String)>) {
        for tenth in from..to {
            let now = Duration::from_millis(tenth * 100);
            leader.act(now, true);
            for name in invites(&leader.take_messages()) {
                asked.push((now, name));
            }
        }
    }

    const OUTSIDE: [&str; 5] = ["Mage001", "Mage002", "Heal001", "Heal002", "Overseer"];

    /// Engine #93: several outside characters each take one of the first party's places; a
    /// process that joins another's party forms none of its own.
    #[test]
    fn nqs_060_outside_characters_each_take_a_place_and_joiners_form_no_party() {
        let mut several = plan(3, 8, None);
        several.outside = OUTSIDE.iter().map(|name| name.to_string()).collect();
        assert_eq!(several.parties(), [0..3]);
        several.bots = 12;
        assert_eq!(several.parties(), [0..3, 3..11]);
        assert_eq!(several.group(11), None);

        let mut joins = plan(4, 8, None);
        joins.join = Some("War001".to_owned());
        assert_eq!(joins.parties(), Vec::<Range<usize>>::new());
        assert_eq!(joins.group(0), None);
        let roster = Roster::new(4);
        let mut parties: Vec<Party> = (0..4)
            .map(|index| {
                Party::new(
                    index,
                    &joins,
                    roster.clone(),
                    (id(index), &name(index)),
                    Duration::ZERO,
                )
                .unwrap()
            })
            .collect();
        // The census bot past the bots has none.
        assert!(Party::new(4, &joins, roster.clone(), (id(4), &name(4)), Duration::ZERO).is_none());
        for (index, party) in parties.iter_mut().enumerate() {
            assert!(!party.is_inviter(), "{index}");
            party.act(Duration::from_secs(100), true);
            assert!(party.take_messages().is_empty(), "{index}");
        }
    }

    /// Engine #93: the leader invites each outside character, the first at once and the others
    /// one invitation gap apart, then each again at most every 30 s while there is room, and
    /// stops asking one once it has joined while it goes on asking the others.
    #[test]
    fn nqs_061_the_leader_invites_several_outside_characters_until_each_joins() {
        let mut plan = plan(3, 8, None);
        plan.outside = OUTSIDE.iter().map(|name| name.to_string()).collect();
        let (_roster, mut parties) = parties(&plan);
        let leader = &mut parties[0];
        let mut asked: Vec<(Duration, String)> = Vec::new();
        run(leader, 0, 100, &mut asked);
        // In order, one gap apart, before the own bots.
        let first: Vec<&str> = asked.iter().take(7).map(|(_, name)| name.as_str()).collect();
        assert_eq!(first, [OUTSIDE.as_slice(), &["Bot2", "Bot3"]].concat());
        assert_eq!(asked[0].0, Duration::ZERO);
        assert!(asked.windows(2).all(|pair| pair[1].0 - pair[0].0 >= INVITE_GAP));
        // Mage002 and the own bots join (in any case); the others are asked again every 30 s.
        form(leader, 0, &[1, 2], &["MAGE002"]);
        asked.clear();
        run(leader, 100, 1000, &mut asked);
        for outside in OUTSIDE {
            let times: Vec<Duration> = asked
                .iter()
                .filter(|(_, name)| name == outside)
                .map(|&(at, _)| at)
                .collect();
            if outside == "Mage002" {
                assert!(times.is_empty(), "{asked:?}");
            } else {
                assert!(times.len() >= 2, "{outside}: {asked:?}");
                assert!(times.windows(2).all(|pair| pair[1] - pair[0] >= OUTSIDE_RETRY));
            }
        }
        assert!(
            asked.iter().all(|(_, name)| OUTSIDE.contains(&name.as_str())),
            "{asked:?}"
        );
        // The party is full (3 bots, Mage002 and four more): no one is asked.
        for (n, outside) in ["Mage001", "Heal001", "Heal002", "Overseer"].iter().enumerate() {
            leader.apply(&member(800 + n as u64, outside, false));
        }
        assert_eq!(leader.formed().unwrap().members.len(), 8);
        let mut full = Vec::new();
        run(leader, 1000, 2000, &mut full);
        assert!(full.is_empty(), "{full:?}");
    }

    /// Engine #93 (`--party-join`): a joining bot accepts only the named leader's invitation,
    /// whatever its case, and declines every other, its own process's bots too; it logs the
    /// join; once in a party it ignores the leader's invitation without an answer. When the
    /// leader leaves the world, it stays partyless or in the promoted member's party, still
    /// declines everyone else, and accepts the leader's next invitation once partyless.
    #[test]
    fn nqs_062_a_joining_bot_accepts_only_its_named_leader() {
        let mut plan = plan(2, 8, None);
        plan.join = Some("War001".to_owned());
        let (_roster, mut parties) = parties(&plan);
        let bot = &mut parties[0];
        let leader: CharId = 700;
        bot.apply(&named_invite(900, "Stranger"));
        bot.apply(&invited(1));
        bot.apply(&named_invite(leader, "wAR001"));
        assert_eq!(
            answers(&bot.take_messages()),
            [(900, false), (id(1), false), (leader, true)]
        );
        // The server forms the party: the join is logged.
        bot.apply(&info(leader));
        bot.apply(&member(leader, "War001", true));
        bot.apply(&member(id(0), &name(0), false));
        let log = bot.take_log();
        assert!(
            log.contains(&"joined party 7 led by War001".to_owned()),
            "{log:?}"
        );
        assert!(!bot.leads() && !bot.is_inviter());
        // In a party: the leader's invitation is ignored, any other declined.
        bot.apply(&named_invite(leader, "War001"));
        bot.apply(&named_invite(900, "Stranger"));
        assert_eq!(answers(&bot.take_messages()), [(900, false)]);
        let log = bot.take_log();
        assert!(
            log.contains(&"ignores the party invitation of War001: already in a party".to_owned()),
            "{log:?}"
        );

        // The leader leaves the world; the server promotes another member, whose invitation
        // the bot declines once the party has ended.
        bot.apply(&member(701, "War002", false));
        bot.apply(&ServerMessage::PartyRemoved(PartyRemoved {
            member: leader,
            reason: PartyRemovedReason::Offline,
        }));
        bot.apply(&ServerMessage::PartyLeader(PartyLeader { member: 701 }));
        assert_eq!(bot.formed().unwrap().leader, 701);
        bot.apply(&ServerMessage::PartyDisbanded(PartyDisbanded {
            reason: PartyDisbandedReason::TooFew,
        }));
        bot.apply(&named_invite(701, "War002"));
        // The leader is back: its next invitation is accepted.
        bot.apply(&named_invite(702, "War001"));
        assert_eq!(answers(&bot.take_messages()), [(701, false), (702, true)]);
    }
}
