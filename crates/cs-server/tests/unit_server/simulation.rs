//! The world simulation's directory and session state (`zone/simulation.rs`) seen from the
//! running server: item serials for GM letters, the session directory's lookups and the
//! per-session state that follows a character through its world session.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use cs_bot::proto::{ChatChannel, ChatFailReason, ChatSend};
use cs_server::ops::protocol::Request;
use cs_server::rules_provider::{PlayerView, ZoneRulesProvider, ZoneRulesValues};
use cs_storage::ZoneId;
use cs_storage::social as db_social;
use cs_storage::world::{WorldRequest, WorldResponse};

use super::*;

/// The stored letters of `id`'s mailbox.
async fn mailbox(world: &World, id: CharId) -> Vec<db_social::Letter> {
    match world
        .storage()
        .world_request(WorldRequest::Social(Box::new(db_social::Request::Mailbox(id))))
        .unwrap()
        .await
        .unwrap()
    {
        WorldResponse::Social(db_social::Response::Mailbox(letters)) => letters,
        other => panic!("{other:?}"),
    }
}

/// CSS-115, CSS-160 (`mail send` with an item, level 3): the system letter's item is a fresh
/// instance with its own serial from the world's serial pool (ISV-013: unique within the world),
/// so the send succeeds, the receiver's mailbox lists the letter with the item, and two letters'
/// items never share a serial.
#[tokio::test]
async fn css_115_gm_mail_send_attaches_an_item_from_the_serial_pool() {
    let _timed = Timed::start("css_115_gm_mail_item");
    let world = World::start(Content::new().file(
        "tables/items.toml",
        "[[row]]\nid=501\nname='test.gift'\nweight=1\nstack_max=5",
    ))
    .await;
    let admin = world
        .player(Seed::new("Postmaster").gm(GmLevel::Administrator))
        .await;
    let receiver = world.player(Seed::new("Receiver")).await;
    let (mut admin_bot, _, _) = world.join("Postmaster", admin).await;
    let (_receiver_bot, _, _) = world.join("Receiver", receiver).await;

    let sent = gm(&mut admin_bot, "mail send Receiver Gift 0 501 2").await;
    assert!(sent.starts_with("sent system letter "), "{sent}");
    let list = gm(&mut admin_bot, "mail list Receiver").await;
    assert!(list.contains("| Gift | System |"), "{list}");
    assert!(list.contains("| item 501 |"), "{list}");
    let again = gm(&mut admin_bot, "mail send Receiver Again 0 501 1").await;
    assert!(again.starts_with("sent system letter "), "{again}");
    let letters = mailbox(&world, receiver).await;
    let items: Vec<_> = letters.iter().filter_map(|letter| letter.item.as_ref()).collect();
    assert_eq!(items.len(), 2, "{letters:?}");
    let mut counts: Vec<_> = items.iter().map(|item| (item.item, item.count)).collect();
    counts.sort_unstable();
    assert_eq!(counts, [(501, 1), (501, 2)]);
    assert_ne!(items[0].serial, items[1].serial, "{items:?}");
    world.end().await;
}

/// Zone rules with a shop tax a test can change, for every zone and player.
struct Tax(AtomicU8);

impl ZoneRulesProvider for Tax {
    fn rules(&self, _zone: ZoneId, _player: &PlayerView) -> ZoneRulesValues {
        ZoneRulesValues {
            tax_percent: self.0.load(Ordering::Relaxed),
            ..ZoneRulesValues::default()
        }
    }
}

/// WAR-023 (the zone rules provider): a provider registered with the running server replaces
/// the one before it for later entries, so a player entering after the registration gets its
/// values in the entry's `ZoneRules`; after the provider's state changes, refreshing one
/// resident player's rules sends that player a fresh `ZoneRules` with the new values.
#[tokio::test]
async fn war_023_a_registered_rules_provider_sets_entry_rules_and_a_player_refresh() {
    let _timed = Timed::start("war_023_registered_provider");
    let world = World::start(Content::new()).await;
    let player = world.player(Seed::new("Taxpayer")).await;
    let provider = Arc::new(Tax(AtomicU8::new(37)));
    assert!(world.server().register_zone_rules_provider(provider.clone()));
    let (mut bot, _, entry) = world.join("Taxpayer", player).await;
    let rules = entry.rules.expect("the entry sends the zone rules");
    assert_eq!(rules.tax_percent, 37);

    provider.0.store(12, Ordering::Relaxed);
    world.server().player_rules_changed(rules.zone, player).await;
    let fresh = message_ticked(&world, &mut bot, |message| match message {
        ServerMessage::ZoneRules(rules) => Some(rules),
        _ => None,
    })
    .await;
    assert_eq!((fresh.zone, fresh.tax_percent), (rules.zone, 12));
    world.end().await;
}

/// GM-002 `summon` (level 2) of a player loading its next zone: the summon waits for it, so the
/// command answers `summon queued` and the player, once its zone is ready, is moved on to the
/// summoner's zone and point.
#[tokio::test]
async fn gm_002_a_summon_of_a_player_loading_a_zone_waits_for_its_arrival() {
    let _timed = Timed::start("gm_002_summon_loading");
    let world = World::start(Content::new()).await;
    let summoner = world
        .player(Seed::new("Summoner").gm(GmLevel::GameMaster).at(8.0, 4.0))
        .await;
    let traveller = world.player(Seed::new("Traveller").gm(GmLevel::GameMaster)).await;
    let (mut summoner_bot, _, _) = world.join("Summoner", summoner).await;
    let (mut traveller_bot, _, _) = world.join("Traveller", traveller).await;

    traveller_bot.gm_command("zone 2").unwrap();
    let change = message(&mut traveller_bot, |message| match message {
        ServerMessage::ZoneChange(change) => Some(change),
        _ => None,
    })
    .await;
    assert_eq!(change.zone, 2);
    assert_eq!(
        gm(&mut summoner_bot, "summon Traveller").await,
        "summon queued for Traveller to zone 1"
    );
    traveller_bot.zone_ready(2).await.unwrap();
    let back = message_ticked(&world, &mut traveller_bot, |message| match message {
        ServerMessage::ZoneChange(change) => Some(change),
        _ => None,
    })
    .await;
    assert_eq!(back.zone, 1);
    assert!(
        (back.position[0] - 8.0).abs() < 0.01 && (back.position[2] - 4.0).abs() < 0.01,
        "{back:?}"
    );
    world.end().await;
}

/// A whisper from `bot` to `to`.
fn whisper(bot: &Bot, to: &str, text: &str) {
    bot.send_chat(ChatSend {
        channel: ChatChannel::Whisper,
        to: Some(to.into()),
        text: text.into(),
    })
    .unwrap();
}

/// GM-002 `invisible`: a whisper from a level-0 player to a hidden GM answers `no_such_player`
/// and is not delivered; a helper's (level 1, who still sees the GM) reaches it.
#[tokio::test]
async fn gm_002_a_players_whisper_to_a_hidden_gm_finds_no_such_player() {
    let _timed = Timed::start("gm_002_whisper_hidden");
    let world = World::start(Content::new()).await;
    let keeper = world.player(Seed::new("Keeper").gm(GmLevel::GameMaster)).await;
    let ordinary = world.player(Seed::new("Onlooker").at(8.0, 4.0)).await;
    let helper = world.player(Seed::new("Aide").gm(GmLevel::Helper)).await;
    let (mut keeper_bot, _, _) = world.join("Keeper", keeper).await;
    let (mut bot, _, _) = world.join("Onlooker", ordinary).await;
    let (helper_bot, _, _) = world.join("Aide", helper).await;
    assert_eq!(gm(&mut keeper_bot, "invisible on").await, "invisible");

    whisper(&bot, "Keeper", "anyone there");
    let fail = message(&mut bot, |message| match message {
        ServerMessage::ChatFail(fail) => Some(fail.reason),
        _ => None,
    })
    .await;
    assert_eq!(fail, ChatFailReason::NoSuchPlayer);
    whisper(&helper_bot, "Keeper", "helper here");
    let heard = message(&mut keeper_bot, |message| match message {
        ServerMessage::ChatReceive(line) if line.channel == ChatChannel::Whisper => Some(line.text),
        _ => None,
    })
    .await;
    assert_eq!(heard, "helper here");
    world.end().await;
}

/// Whether `messages` spawn the entity `id`.
fn spawned(messages: &[ServerMessage], id: EntityId) -> bool {
    messages
        .iter()
        .any(|message| matches!(message, ServerMessage::EntitySpawn(spawn) if spawn.id == id))
}

/// The live admin command `account set-gm <name> <level>` (SRV-031) run as the status socket runs it.
async fn set_gm(world: &World, name: &str, level: u8) -> String {
    let line = Request::AccountSetGm {
        name: name.to_owned(),
        level,
    }
    .encode()
    .unwrap();
    let line = std::str::from_utf8(&line).unwrap().trim_end().to_owned();
    world.server().admin_for_test(&line).await.unwrap()
}

/// `bot`'s `ZoneChange` to `zone` after its GM `zone` command, and the position it names; the
/// zone is left loading.
async fn zone_change(bot: &mut Bot, zone: u16) -> [f32; 3] {
    bot.gm_command(&format!("zone {zone}")).unwrap();
    let change = message(bot, |message| match message {
        ServerMessage::ZoneChange(change) => Some(change),
        _ => None,
    })
    .await;
    assert_eq!(change.zone, zone);
    change.position
}

/// SRV-031 `account set-gm`, WLD-010 (a GM level change applies live): lowering an online GM's
/// account to level 0 reaches that account's own session, not another online one: its hidden
/// character shows again to a level-0 player, and its next GM command is refused.
#[tokio::test]
async fn srv_031_wld_010_account_set_gm_lowers_the_online_session_of_that_account() {
    let _timed = Timed::start("srv_031_set_gm_live");
    let world = World::start(Content::new()).await;
    let ordinary = world.player(Seed::new("Onlooker").at(8.0, 4.0)).await;
    let keeper = world.player(Seed::new("Keeper").gm(GmLevel::GameMaster)).await;
    let (mut bot, entity, _) = world.join("Onlooker", ordinary).await;
    let (mut keeper_bot, keeper_entity, _) = world.join("Keeper", keeper).await;
    assert_eq!(gm(&mut keeper_bot, "invisible on").await, "invisible");
    zone_barrier(&mut bot, entity).await;

    let out = set_gm(&world, "Keeper", 0).await;
    assert!(out.contains("set gm_level=0"), "{out}");
    let seen = zone_barrier(&mut bot, entity).await;
    assert!(spawned(&seen, keeper_entity), "{seen:?}");
    assert!(!gm_reply(&mut keeper_bot, "invisible on").await.ok);
    world.end().await;
}

/// WLD-010, GM-002 `invisible` (Q-1585): a GM level change while the character loads its next
/// zone applies on arrival. A level-2 GM lowered below level 2 meanwhile arrives visible (its
/// hiding ends with the level that allowed it); an administrator lowered to level 2 keeps the
/// level `invisible` needs, so it arrives still hidden. A level-0 player entering where they
/// arrived is shown only the first.
#[tokio::test]
async fn wld_010_gm_002_a_level_change_while_loading_ends_hiding_only_below_level_two() {
    let _timed = Timed::start("wld_010_level_while_loading");
    let world = World::start(Content::new()).await;
    let keeper = world.player(Seed::new("Keeper").gm(GmLevel::GameMaster)).await;
    let admin = world
        .player(Seed::new("Overseer").gm(GmLevel::Administrator))
        .await;
    let (mut keeper_bot, keeper_entity, _) = world.join("Keeper", keeper).await;
    let (mut admin_bot, admin_entity, _) = world.join("Overseer", admin).await;
    let mut arrival = None;
    for gm_bot in [&mut keeper_bot, &mut admin_bot] {
        assert_eq!(gm(gm_bot, "invisible on").await, "invisible");
        arrival = Some(zone_change(gm_bot, 2).await);
    }
    set_gm(&world, "Keeper", 1).await;
    set_gm(&world, "Overseer", 2).await;
    keeper_bot.zone_ready(2).await.unwrap();
    admin_bot.zone_ready(2).await.unwrap();

    let arrival = arrival.unwrap();
    let mut watcher = Seed::new("Watcher").at(arrival[0], arrival[2]);
    watcher.zone = 2;
    let ordinary = world.player(watcher).await;
    let (_bot, _, entry) = world.join("Watcher", ordinary).await;
    let shown = |id| entry.entities.iter().any(|spawn| spawn.id == id);
    assert!(shown(keeper_entity), "{:?}", entry.entities);
    assert!(!shown(admin_entity), "{:?}", entry.entities);
    world.end().await;
}

/// WLD-040 (a whisper goes to the named character in the world): a character loading its next
/// zone is in the world, so a whisper to it is accepted (no `ChatFail` to the sender) and waits
/// for it: it arrives after its `ZoneEntered`, ahead of a line whispered after it arrived.
#[tokio::test]
async fn wld_040_a_whisper_to_a_character_loading_a_zone_reaches_it_on_arrival() {
    let _timed = Timed::start("wld_040_whisper_loading");
    let world = World::start(Content::new()).await;
    let sender = world.player(Seed::new("Sender").at(8.0, 4.0)).await;
    let traveller = world.player(Seed::new("Traveller").gm(GmLevel::GameMaster)).await;
    let (mut sender_bot, sender_entity, _) = world.join("Sender", sender).await;
    let (mut traveller_bot, _, _) = world.join("Traveller", traveller).await;

    zone_change(&mut traveller_bot, 2).await;
    whisper(&sender_bot, "Traveller", "while loading");
    let seen = zone_barrier(&mut sender_bot, sender_entity).await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::ChatFail(_))),
        "{seen:?}"
    );
    traveller_bot.zone_ready(2).await.unwrap();
    whisper(&sender_bot, "Traveller", "after arrival");
    for text in ["while loading", "after arrival"] {
        let heard = message(&mut traveller_bot, |message| match message {
            ServerMessage::ChatReceive(line) if line.channel == ChatChannel::Whisper => Some(line.text),
            _ => None,
        })
        .await;
        assert_eq!(heard, text);
    }
    world.end().await;
}

/// SES-020 (the server removes the character from the old zone): a send handle the old zone
/// gave out for the character (its interest view, as chat holds it) sends nothing once the
/// character has left that zone.
#[tokio::test]
async fn ses_020_a_retained_send_handle_of_the_old_zone_sends_nothing_after_a_zone_change() {
    let _timed = Timed::start("ses_020_retained_output");
    let world = World::start(Content::new()).await;
    let observer = world.player(Seed::new("Observer").at(8.0, 4.0)).await;
    let traveller = world.player(Seed::new("Traveller").gm(GmLevel::GameMaster)).await;
    let (_observer_bot, _, _) = world.join("Observer", observer).await;
    let (mut traveller_bot, entity, _) = world.join("Traveller", traveller).await;
    let (id, send) = world
        .server()
        .interest_output_for_test(WORLD, 1, observer, traveller)
        .await
        .expect("the traveller is in the observer's view");
    assert_eq!(id, entity);
    let marker = |action| {
        ServerMessage::EntityAction(cs_bot::proto::EntityAction {
            id: entity,
            action,
            target: None,
        })
    };
    assert!(send(marker(9)));

    zone_change(&mut traveller_bot, 2).await;
    assert!(!send(marker(10)));
    traveller_bot.zone_ready(2).await.unwrap();
    assert!(!send(marker(11)));
    world.end().await;
}

/// SKS-057, specs/32 "Stats" (Q-1539): the `SelfStats` sent after `EnterWorld` carries the
/// character's attack interval; one sent later with the interval unchanged leaves it out.
#[tokio::test]
async fn sks_057_q_1539_the_entry_self_stats_carry_the_attack_interval_and_a_repeat_leaves_it_out() {
    let _timed = Timed::start("sks_057_attack_interval");
    let world = World::start(Content::new()).await;
    let keeper = world.player(Seed::new("Keeper").gm(GmLevel::GameMaster)).await;
    let (mut bot, entity, entry) = world.join("Keeper", keeper).await;
    let stats = entry.stats.expect("the entry sends SelfStats");
    assert!(stats.attack_interval.is_some(), "{stats:?}");

    // A GM speed factor sends `SelfStats` again (WLD-010); the interval is as it was.
    bot.gm_command("speed 2").unwrap();
    let mut seen = until(&mut bot, |message| matches!(message, ServerMessage::GmResult(_))).await;
    seen.extend(zone_barrier(&mut bot, entity).await);
    let again = seen
        .iter()
        .find_map(|message| match message {
            ServerMessage::SelfStats(stats) => Some(stats),
            _ => None,
        })
        .expect("speed sends SelfStats");
    assert_eq!(again.attack_interval, None, "{again:?}");
    world.end().await;
}
