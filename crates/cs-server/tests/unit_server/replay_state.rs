//! The capture replay's state hooks (specs/61 REF-020A): a party member's status layer and the
//! quest menu, each through the server's own rule (specs/47 SKS-070 with specs/48 NQS-065, and
//! NQS-005), so the right players get the normal messages and nobody else does.

use std::collections::BTreeMap;

use cs_bot::proto::{
    NpcQuestChoose, NpcQuestList, PartyAnswer, PartyInvite, PartyStatus, QuestStatus, StatusUpdate,
};
use cs_server::server::{ReplayHookError, ReplayHookErrorKind};
use cs_storage::{QuestRecord, QuestStatus as StoredStatus};

use super::npc_events::{TALK, Talk, talk_content};
use super::*;

/// Layer 1 on status 3; layer 2 on statuses 5 and 7 (the hook takes the lower id); status 9
/// raises none.
const STATUSES: &str = "
[[row]]
id=3
key='synthetic_ailment'
layer=1
[[row]]
id=5
key='synthetic_hex'
layer=2
[[row]]
id=7
key='synthetic_hex_twin'
layer=2
[[row]]
id=9
key='synthetic_mark'
";

fn kind<T: std::fmt::Debug>(result: Result<T, ReplayHookError>) -> ReplayHookErrorKind {
    result.unwrap_err().kind()
}

/// One logged-in player.
struct Player {
    bot: Bot,
    id: CharId,
    entity: EntityId,
}

impl Player {
    async fn join(world: &World, name: &str, id: CharId) -> Self {
        let (mut bot, entity, _) = world.join(name, id).await;
        zone_barrier(&mut bot, entity).await;
        Self { bot, id, entity }
    }

    /// The messages up to a zone round trip; none of them passes `unwanted`.
    async fn none(&mut self, unwanted: impl Fn(&ServerMessage) -> bool) {
        let seen = zone_barrier(&mut self.bot, self.entity).await;
        assert!(!seen.iter().any(unwanted), "unexpected message in {seen:?}");
    }
}

/// `Hexed` and `Ally` in one party, `Bystander` beside them without one, and `Absent`, who
/// never logs in; all in zone 1.
struct Party {
    world: World,
    hexed: Player,
    ally: Player,
    bystander: Player,
    absent: CharId,
}

impl Party {
    async fn start() -> Self {
        let world = World::start(
            Content::new()
                .file(
                    "profile/profile.toml",
                    "name='synthetic'\nversion='1.0.0'\nprofile_api='1.0'\n[parts]\nvalues=['looks','quests_party']",
                )
                .file("profile/world/quests_party.toml", "[party]\ninvite_interval=0.0")
                .file("tables/statuses.toml", STATUSES),
        )
        .await;
        let mut ids = Vec::new();
        for name in ["Hexed", "Ally", "Bystander", "Absent"] {
            ids.push(world.player(Seed::new(name)).await);
        }
        let mut hexed = Player::join(&world, "Hexed", ids[0]).await;
        let mut ally = Player::join(&world, "Ally", ids[1]).await;
        let bystander = Player::join(&world, "Bystander", ids[2]).await;
        hexed
            .bot
            .party_invite(PartyInvite { name: "Ally".into() })
            .unwrap();
        message(&mut ally.bot, |message| {
            matches!(message, ServerMessage::PartyInvited(_)).then_some(())
        })
        .await;
        ally.bot
            .party_answer(PartyAnswer {
                from: hexed.id.0,
                accept: true,
                blocked: false,
            })
            .unwrap();
        for player in [&mut hexed, &mut ally] {
            message(&mut player.bot, |message| {
                matches!(message, ServerMessage::PartyMember(row) if row.member.id == ids[1].0).then_some(())
            })
            .await;
        }
        Self {
            world,
            hexed,
            ally,
            bystander,
            absent: ids[3],
        }
    }

    async fn set(&self, member: CharId, kind: u8, on: bool) -> Result<bool, ReplayHookError> {
        self.world
            .server()
            .set_party_status_for_test(WORLD, 1, member, kind, on)
            .await
    }

    async fn layers(&self) -> Vec<u8> {
        self.layers_of(self.hexed.entity).await
    }

    async fn layers_of(&self, entity: EntityId) -> Vec<u8> {
        let CombatTestReply::StatusLayers(layers) =
            self.world.zone(CombatTestCommand::StatusLayers(entity)).await
        else {
            unreachable!()
        };
        layers
    }
}

/// The next `PartyStatus` the player gets.
async fn party_status(player: &mut Player) -> PartyStatus {
    message(&mut player.bot, |message| match message {
        ServerMessage::PartyStatus(status) => Some(status),
        _ => None,
    })
    .await
}

/// The next `StatusUpdate` the player gets.
async fn status_update(player: &mut Player) -> StatusUpdate {
    message(&mut player.bot, |message| match message {
        ServerMessage::StatusUpdate(update) => Some(update),
        _ => None,
    })
    .await
}

fn is_party_status(message: &ServerMessage) -> bool {
    matches!(message, ServerMessage::PartyStatus(_))
}

/// REF-020A, SKS-070, NQS-065: `set_party_status_for_test` turns a party member's layer on with
/// a harmful instance of the lowest-id status of that layer and off by ending it, through the
/// zone's status code. The other member gets `PartyStatus` each time, the member its own
/// `StatusUpdate` and never a `PartyStatus` about itself, and a player outside the party nothing.
/// A layer already in the asked state sends nothing, and the hook says so (Q-1749 (4)): true
/// when the layer changed, false for the no-op.
#[tokio::test]
async fn ref_020a_party_status_hook_turns_a_member_layer_on_and_off_for_its_party() {
    let _timed = Timed::start("ref_020a_party_status");
    let mut party = Party::start().await;
    let hexed = party.hexed.id;

    assert!(party.set(hexed, 2, true).await.unwrap());
    let status = party_status(&mut party.ally).await;
    assert_eq!((status.member, status.kind, status.on), (hexed.0, 2, true));
    let update = status_update(&mut party.hexed).await;
    assert_eq!(
        update
            .set
            .iter()
            .map(|entry| (entry.status, entry.beneficial))
            .collect::<Vec<_>>(),
        [(5, false)]
    );
    let instance = update.set[0].instance;
    assert_eq!(party.layers().await, [2]);
    party.hexed.none(is_party_status).await;
    party.bystander.none(is_party_status).await;

    // Already on: no second instance and no message.
    assert!(!party.set(hexed, 2, true).await.unwrap());
    assert!(party.set(hexed, 1, true).await.unwrap());
    let status = party_status(&mut party.ally).await;
    assert_eq!((status.member, status.kind, status.on), (hexed.0, 1, true));
    assert_eq!(party.layers().await, [1, 2]);

    assert!(party.set(hexed, 2, false).await.unwrap());
    let status = party_status(&mut party.ally).await;
    assert_eq!((status.member, status.kind, status.on), (hexed.0, 2, false));
    let removed = message(&mut party.hexed.bot, |message| match message {
        ServerMessage::StatusUpdate(update) if !update.removed.is_empty() => Some(update.removed),
        _ => None,
    })
    .await;
    assert_eq!(removed, [instance]);
    assert_eq!(party.layers().await, [1]);
    // Already off: nothing.
    assert!(!party.set(hexed, 2, false).await.unwrap());
    party.ally.none(is_party_status).await;
    party.hexed.none(is_party_status).await;
    party.bystander.none(is_party_status).await;
    party.world.end().await;
}

/// Q-1749 (3), REF-020A: a character without a party may be named. Its layer turns on and off
/// with its own `StatusUpdate` each time and no `PartyStatus` to anyone; the hook returns true
/// for each change and false for the no-op that follows.
#[tokio::test]
async fn q_1749_party_status_hook_sets_the_layer_of_a_character_without_a_party() {
    let _timed = Timed::start("q_1749_party_status_without_party");
    let mut party = Party::start().await;
    let bystander = party.bystander.id;
    let entity = party.bystander.entity;

    assert!(party.set(bystander, 1, true).await.unwrap());
    let update = status_update(&mut party.bystander).await;
    assert_eq!(
        update
            .set
            .iter()
            .map(|entry| (entry.status, entry.beneficial))
            .collect::<Vec<_>>(),
        [(3, false)]
    );
    let instance = update.set[0].instance;
    assert_eq!(party.layers_of(entity).await, [1]);
    assert!(!party.set(bystander, 1, true).await.unwrap());

    assert!(party.set(bystander, 1, false).await.unwrap());
    let removed = message(&mut party.bystander.bot, |message| match message {
        ServerMessage::StatusUpdate(update) if !update.removed.is_empty() => Some(update.removed),
        _ => None,
    })
    .await;
    assert_eq!(removed, [instance]);
    assert!(party.layers_of(entity).await.is_empty());
    assert!(!party.set(bystander, 1, false).await.unwrap());

    party.bystander.none(is_party_status).await;
    party.hexed.none(is_party_status).await;
    party.ally.none(is_party_status).await;
    party.world.end().await;
}

/// REF-020A: `set_party_status_for_test` refuses kind 0 and a kind no status carries
/// (`Refused`), a member who is offline, in another zone or dead (`NoEntity`), and an unknown
/// zone or world (`ZoneUnavailable`); none of them changes a layer or sends a message.
#[tokio::test]
async fn ref_020a_party_status_hook_refuses_bad_input() {
    let _timed = Timed::start("ref_020a_party_status_refusals");
    let mut party = Party::start().await;
    let hexed = party.hexed.id;
    let server = party.world.server();
    use ReplayHookErrorKind::{NoEntity, Refused, ZoneUnavailable};
    for (member, layer, expected) in [
        (hexed, 0, Refused),
        (hexed, 4, Refused),
        (party.bystander.id, 0, Refused),
        (party.absent, 1, NoEntity),
    ] {
        assert_eq!(
            kind(party.set(member, layer, true).await),
            expected,
            "{member:?} {layer}"
        );
    }
    assert_eq!(
        kind(server.set_party_status_for_test(WORLD, 2, hexed, 1, true).await),
        NoEntity
    );
    assert_eq!(
        kind(server.set_party_status_for_test(WORLD, 99, hexed, 1, true).await),
        ZoneUnavailable
    );
    assert_eq!(
        kind(server.set_party_status_for_test(9, 1, hexed, 1, true).await),
        ZoneUnavailable
    );
    assert!(party.layers().await.is_empty());
    party.ally.none(is_party_status).await;
    party
        .hexed
        .none(|message| {
            is_party_status(message)
                || matches!(message, ServerMessage::StatusUpdate(update) if !update.set.is_empty())
        })
        .await;

    server.kill_character_for_test(hexed, None).await.unwrap();
    assert_eq!(kind(party.set(hexed, 1, true).await), NoEntity);
    party.world.end().await;
}

/// `StorySage` at (4, 0, 4) and `Onlooker` beside it in the world of [`talk_content`], with
/// `settings` as its quest values; `Absent` never logs in.
async fn quest_world(settings: &str) -> (Talk, Player, CharId) {
    let world = Talk::world(talk_content(TALK, "return {}", settings, "")).await;
    let sage = world.player(Seed::new("StorySage").at(4.0, 4.0)).await;
    let onlooker = world.player(Seed::new("Onlooker").at(5.0, 4.0)).await;
    let absent = world.player(Seed::new("Absent")).await;
    let onlooker = Player::join(&world, "Onlooker", onlooker).await;
    (Talk::enter(world, "StorySage", sage).await, onlooker, absent)
}

async fn quest_menu(talk: &Talk, greeting: u32, npc: Option<EntityId>) -> Result<(), ReplayHookError> {
    talk.world
        .server()
        .quest_menu_for_test(WORLD, 1, talk.character, greeting, npc)
        .await
}

async fn quest_list(talk: &mut Talk) -> NpcQuestList {
    talk.receive(|message| match message {
        ServerMessage::NpcQuestList(list) => Some(list.clone()),
        _ => None,
    })
    .await
}

fn is_quest_list(message: &ServerMessage) -> bool {
    matches!(message, ServerMessage::NpcQuestList(_))
}

/// REF-020A, NQS-005, NQS-006: `quest_menu_for_test` with an NPC sends the list that talking to
/// that NPC sends, and opens its session (a choice from the list opens the quest's dialogue);
/// without one it sends the quest helper's list (Q-1760: here the same quest) addressed to NPC 0
/// with the greeting's text only (no title, no `more`), whose choice is ignored. Only the
/// character gets them.
#[tokio::test]
async fn ref_020a_quest_menu_hook_sends_the_npc_and_npcless_quest_lists() {
    let _timed = Timed::start("ref_020a_quest_menu");
    let (mut talk, mut onlooker, _) = quest_world("").await;
    let npc = talk.npcs[&4];
    talk.talk(4);
    let talked = quest_list(&mut talk).await;
    assert_eq!((talked.npc, talked.quests.len(), talked.more), (npc, 1, true));

    quest_menu(&talk, 4, Some(npc)).await.unwrap();
    assert_eq!(quest_list(&mut talk).await, talked);
    talk.choose(4, 41);
    let dialogue = talk.dialogue().await;
    assert_eq!(dialogue.npc, Some(npc));

    quest_menu(&talk, 4, None).await.unwrap();
    let npcless = quest_list(&mut talk).await;
    assert_eq!(
        npcless,
        NpcQuestList {
            npc: 0,
            title: None,
            more: false,
            ..talked
        }
    );
    talk.bot
        .npc_quest_choose(NpcQuestChoose { npc: 0, quest: 41 })
        .unwrap();
    talk.no_dialogue().await;
    onlooker.none(is_quest_list).await;
    talk.end().await;
}

/// REF-020A, NQS-005: with `quests.npc_more` off and one relevant quest, the hook at an NPC takes
/// NQS-005's shortcut to the quest's dialogue, as talking does; the NPC-less list is still sent.
#[tokio::test]
async fn ref_020a_quest_menu_hook_follows_the_one_quest_shortcut_at_an_npc_only() {
    let _timed = Timed::start("ref_020a_quest_menu_shortcut");
    let (mut talk, _, _) = quest_world("[quests]\nnpc_more=false").await;
    let npc = talk.npcs[&4];
    quest_menu(&talk, 4, Some(npc)).await.unwrap();
    let dialogue = talk.dialogue().await;
    assert_eq!(dialogue.npc, Some(npc));
    quest_menu(&talk, 4, None).await.unwrap();
    let npcless = quest_list(&mut talk).await;
    assert_eq!(
        (
            npcless.npc,
            npcless.more,
            npcless.quests.iter().map(|quest| quest.quest).collect::<Vec<_>>()
        ),
        (0, false, vec![41])
    );
    talk.end().await;
}

/// REF-020A: `quest_menu_for_test` refuses an unknown greeting, an NPC whose template has no
/// relevant quest and an NPC of another template (`Refused`); an NPC that is not live here and a
/// character not in the zone (`NoEntity`); an unknown zone (`ZoneUnavailable`). None of them
/// sends a list.
#[tokio::test]
async fn ref_020a_quest_menu_hook_refuses_bad_input() {
    let _timed = Timed::start("ref_020a_quest_menu_refusals");
    let (mut talk, mut onlooker, absent) = quest_world("").await;
    use ReplayHookErrorKind::{NoEntity, Refused, ZoneUnavailable};
    for (greeting, npc, expected) in [
        (999, None, Refused),
        (2, Some(talk.npcs[&2]), Refused),
        // Template 16 also offers quest 41, so only the template check refuses it.
        (4, Some(talk.npcs[&16]), Refused),
        (4, Some(0xFF_FF00), NoEntity),
    ] {
        assert_eq!(
            kind(quest_menu(&talk, greeting, npc).await),
            expected,
            "{greeting} {npc:?}"
        );
    }
    let server = talk.world.server();
    assert_eq!(
        kind(server.quest_menu_for_test(WORLD, 1, absent, 4, None).await),
        NoEntity
    );
    assert_eq!(
        kind(
            server
                .quest_menu_for_test(WORLD, 2, talk.character, 4, None)
                .await
        ),
        NoEntity
    );
    assert_eq!(
        kind(
            server
                .quest_menu_for_test(WORLD, 99, talk.character, 4, None)
                .await
        ),
        ZoneUnavailable
    );
    let seen = talk.no_dialogue().await;
    assert!(!seen.iter().any(is_quest_list), "{seen:?}");
    onlooker.none(is_quest_list).await;
    talk.end().await;
}

/// The quests of the quest helper tests: 41 (givers 4 and 16, `list_order` 2), 51 and 53 (giver
/// 1; 53 with `list_order` 1 and its step at NPC 7), 52 (giver 1, level 5 needed) and 54 (giver
/// 16). Every step 1 offers `test.offer`.
const HELPER_QUESTS: &str = "
[[row]]
id=41
title='test.quest'
giver=[{template=4},{template=16}]
list_order=2
[[row]]
id=51
title='test.quest'
giver=[{template=1}]
[[row]]
id=52
title='test.quest'
giver=[{template=1}]
level_min=5
[[row]]
id=53
title='test.quest'
giver=[{template=1}]
list_order=1
[[row]]
id=54
title='test.quest'
giver=[{template=16}]
";

fn helper_steps(quests: &[u32]) -> String {
    quests
        .iter()
        .map(|quest| {
            let npc = if *quest == 53 { "\nnpc=7" } else { "" };
            format!("[[row]]\nquest={quest}\nstep=1\nvariant=0\ntext_offer='test.offer'{npc}\n")
        })
        .collect()
}

/// `StorySage` (level 1) at (4, 0, 4) in the world of [`talk_content`] with `quests` (steps for
/// `steps`) as its quest table, holding `records`.
async fn helper_world(quests: &str, steps: &[u32], records: BTreeMap<u32, QuestRecord>) -> Talk {
    let content = talk_content(TALK, "return {}", "", "")
        .file("tables/quests.toml", quests)
        .file("tables/quest_steps.toml", &helper_steps(steps));
    let world = Talk::world(content).await;
    let sage = world.player(Seed::new("StorySage").at(4.0, 4.0)).await;
    let mut state = world.saved(sage).await;
    state.events.quests = records;
    world
        .storage()
        .save_character_state(sage, state)
        .unwrap()
        .await
        .unwrap();
    Talk::enter(world, "StorySage", sage).await
}

fn active(step: u8) -> QuestRecord {
    QuestRecord {
        status: StoredStatus::Active,
        step,
        variant: 0,
        counters: [0; 4],
        completions: 0,
        started_at: None,
        completed_at: None,
    }
}

fn listed(list: &NpcQuestList) -> Vec<(u32, Option<QuestStatus>)> {
    list.quests
        .iter()
        .map(|quest| (quest.quest, quest.status))
        .collect()
}

/// REF-020A, NQS-005 (Q-1760): with no NPC the hook sends the quest helper's list: the relevant
/// quests of every giver (templates 1, 4 and 16), the active 53 included although its step is at
/// another NPC, in `list_order` then id order, without the level-5 quest 52. The greeting gives
/// only the text: greeting 2 offers no quest of its own and still lists the others, with the
/// profile's default text, and neither greeting's title or `more` is sent. At NPC 4 the hook
/// still sends only that NPC's list.
#[tokio::test]
async fn q_1760_quest_menu_hook_lists_every_givers_relevant_quests_without_an_npc() {
    let _timed = Timed::start("q_1760_quest_menu_helper");
    let mut talk = helper_world(
        HELPER_QUESTS,
        &[41, 51, 52, 53, 54],
        BTreeMap::from([(53, active(1))]),
    )
    .await;
    let helper = vec![
        (51, None),
        (54, None),
        (53, Some(QuestStatus::Active)),
        (41, None),
    ];

    quest_menu(&talk, 4, None).await.unwrap();
    let npcless = quest_list(&mut talk).await;
    assert_eq!(listed(&npcless), helper);
    assert_eq!(
        (
            npcless.npc,
            npcless.title.as_deref(),
            npcless.text.as_str(),
            npcless.more
        ),
        (0, None, "test.quest_text", false)
    );

    quest_menu(&talk, 2, None).await.unwrap();
    let npcless = quest_list(&mut talk).await;
    assert_eq!(listed(&npcless), helper);
    assert_eq!(
        (
            npcless.npc,
            npcless.title.as_deref(),
            npcless.text.as_str(),
            npcless.more
        ),
        (0, None, "quests.npc_default", false)
    );

    let npc = talk.npcs[&4];
    quest_menu(&talk, 4, Some(npc)).await.unwrap();
    let at_npc = quest_list(&mut talk).await;
    assert_eq!(listed(&at_npc), [(41, None)]);
    assert_eq!(
        (at_npc.npc, at_npc.title.as_deref(), at_npc.more),
        (npc, Some("test.npc_title"), true)
    );
    talk.end().await;
}

/// REF-020A (Q-1760): with no NPC, a character with no relevant quest of any giver (the only
/// quest needs level 5) is refused (`Refused`) and sent nothing; an unknown greeting is still
/// refused.
#[tokio::test]
async fn q_1760_quest_menu_hook_refuses_a_character_with_no_relevant_quest() {
    let _timed = Timed::start("q_1760_quest_menu_none");
    let mut talk = helper_world(
        "[[row]]\nid=52\ntitle='test.quest'\ngiver=[{template=4}]\nlevel_min=5",
        &[52],
        BTreeMap::new(),
    )
    .await;
    for greeting in [4, 999] {
        assert_eq!(
            kind(quest_menu(&talk, greeting, None).await),
            ReplayHookErrorKind::Refused,
            "{greeting}"
        );
    }
    let seen = talk.no_dialogue().await;
    assert!(!seen.iter().any(is_quest_list), "{seen:?}");
    talk.end().await;
}

/// Q-1822 (REF-020A, Q-1819): a routing feature a replay placement sets opens right after
/// NQS-002's case 2, before the NPC's quests: NPC 4 answers with its quest list, and adopted with
/// type 167 (no template carries it) and the `board` feature, it opens the war board instead.
#[tokio::test]
async fn q_1822_a_replay_feature_opens_before_the_npcs_quests() {
    use cs_server::data::NpcFeature;
    let _timed = Timed::start("q_1822_feature_first");
    let (mut talk, _onlooker, _) = quest_world("").await;
    talk.talk(4);
    quest_list(&mut talk).await;
    let server = talk.world.server();
    let (npc, _, _) = server
        .adopt_zone_npc_typed_for_test(WORLD, 1, 4, 167)
        .await
        .unwrap();
    assert_eq!(npc, talk.npcs[&4]);
    server
        .set_npc_feature_for_test(WORLD, 1, npc, Some(NpcFeature::Board))
        .await
        .unwrap();
    talk.talk(4);
    let replies = talk.no_dialogue().await;
    assert!(
        replies
            .iter()
            .any(|message| matches!(message, ServerMessage::Board(board) if board.npc == npc)),
        "{replies:?}"
    );
    assert!(!replies.iter().any(is_quest_list), "{replies:?}");
    talk.end().await;
}
