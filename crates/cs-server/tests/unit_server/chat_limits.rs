//! The WLD-040 hold limits (Q-2206) on the running server: lines held for a character loading a
//! zone (32, then a silent drop or `ChatFail { rate_limited }`), a whisper's `from_id` (the
//! sender's entity only within one zone) and the clan events held behind a member's new clan
//! tag (64, then dropped). Each bound is tested at its edge: the last line held and the first
//! refused.

use cs_bot::proto::{
    ChatChannel, ChatFailReason, ChatReceive, ChatSend, ClanEventKind, ClanSetDuty, PartyAnswer, PartyInvite,
    SocialAction, SocialCode,
};

use super::clans::{Social, seed_clan};
use super::*;

/// WLD-040 (Q-2206): lines held for a character loading a zone.
const HELD_LINES: usize = 32;
/// WLD-040 (Q-2206): clan events held behind a member's new clan tag.
const HELD_CLAN_EVENTS: usize = 64;

fn send(bot: &Bot, channel: ChatChannel, to: Option<&str>, text: &str) {
    bot.send_chat(ChatSend {
        channel,
        to: to.map(Into::into),
        text: text.into(),
    })
    .unwrap();
}

/// The next `ChatReceive` on `channel` that `bot` is sent.
async fn line(bot: &mut Bot, channel: ChatChannel) -> ChatReceive {
    message(bot, |message| match message {
        ServerMessage::ChatReceive(line) if line.channel == channel => Some(line),
        _ => None,
    })
    .await
}

/// `bot`'s `ZoneChange` to `zone` after its GM `zone` command; the zone is left loading.
async fn zone_change(bot: &mut Bot, zone: u16) {
    bot.gm_command(&format!("zone {zone}")).unwrap();
    let change = message(bot, |message| match message {
        ServerMessage::ZoneChange(change) => Some(change),
        _ => None,
    })
    .await;
    assert_eq!(change.zone, zone);
}

/// No `ChatFail` among `seen`.
fn no_chat_fail(seen: &[ServerMessage]) {
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::ChatFail(_))),
        "{seen:?}"
    );
}

/// WLD-040 (Q-2206): 32 whispers to a character loading a zone are held, so the 32nd is accepted
/// (no `ChatFail`), and the 33rd answers its sender `ChatFail { rate_limited }` and is never
/// delivered. On `ZoneEntered` the 32 arrive in order with no `from_id` (a queued line carries
/// none, though the receiver arrives in the sender's zone), and the next whisper after them is the
/// one sent after the arrival.
#[tokio::test]
async fn wld_040_q_2206_a_loading_character_holds_32_whispers_and_the_33rd_is_rate_limited() {
    let _timed = Timed::start("wld_040_whisper_hold_bound");
    let world = World::start_with(Content::new(), |config| config.limits.rate_chat_burst = 64).await;
    let sender = world.player(Seed::new("Sender").at(8.0, 4.0)).await;
    let mut traveller = Seed::new("Traveller").gm(GmLevel::GameMaster);
    traveller.zone = 2;
    let traveller = world.player(traveller).await;
    let (mut sender_bot, sender_entity, _) = world.join("Sender", sender).await;
    let (mut traveller_bot, _, _) = world.join("Traveller", traveller).await;

    zone_change(&mut traveller_bot, 1).await;
    for index in 0..HELD_LINES {
        send(
            &sender_bot,
            ChatChannel::Whisper,
            Some("Traveller"),
            &format!("held {index}"),
        );
    }
    no_chat_fail(&zone_barrier(&mut sender_bot, sender_entity).await);
    send(
        &sender_bot,
        ChatChannel::Whisper,
        Some("Traveller"),
        "one too many",
    );
    let fail = message(&mut sender_bot, |message| match message {
        ServerMessage::ChatFail(fail) => Some(fail.reason),
        _ => None,
    })
    .await;
    assert_eq!(fail, ChatFailReason::RateLimited);

    traveller_bot.zone_ready(1).await.unwrap();
    send(
        &sender_bot,
        ChatChannel::Whisper,
        Some("Traveller"),
        "after arrival",
    );
    for index in 0..HELD_LINES {
        let heard = line(&mut traveller_bot, ChatChannel::Whisper).await;
        assert_eq!(
            (heard.text.as_str(), heard.from_id),
            (format!("held {index}").as_str(), None)
        );
    }
    let next = line(&mut traveller_bot, ChatChannel::Whisper).await;
    assert_eq!(next.text, "after arrival");
    assert_eq!(next.from_id, Some(sender_entity));
    world.end().await;
}

/// WLD-040 (Q-2206): a whisper's `ChatReceive.from_id` is the sender's entity when both are in
/// one zone and none when they are in different zones (entity ids are per zone).
#[tokio::test]
async fn wld_040_q_2206_a_whisper_names_its_sender_only_within_one_zone() {
    let _timed = Timed::start("wld_040_whisper_from_id");
    let world = World::start(Content::new()).await;
    let sender = world.player(Seed::new("Sender").at(8.0, 4.0)).await;
    let near = world.player(Seed::new("Near")).await;
    let mut far = Seed::new("Far");
    far.zone = 2;
    let far = world.player(far).await;
    let (sender_bot, sender_entity, _) = world.join("Sender", sender).await;
    let (mut near_bot, _, _) = world.join("Near", near).await;
    let (mut far_bot, _, _) = world.join("Far", far).await;

    send(&sender_bot, ChatChannel::Whisper, Some("Near"), "same zone");
    let heard = line(&mut near_bot, ChatChannel::Whisper).await;
    assert_eq!(
        (heard.text.as_str(), heard.from_id),
        ("same zone", Some(sender_entity))
    );
    send(&sender_bot, ChatChannel::Whisper, Some("Far"), "other zone");
    let heard = line(&mut far_bot, ChatChannel::Whisper).await;
    assert_eq!((heard.text.as_str(), heard.from_id), ("other zone", None));
    world.end().await;
}

/// WLD-040 (Q-2206), NQS-066: party lines to a member loading a zone are held up to 32; the 33rd
/// is dropped silently (no `ChatFail` to its sender, who still hears its own echo). On
/// `ZoneEntered` the member hears the 32 in order, and next the line sent after its arrival.
#[tokio::test]
async fn wld_040_q_2206_a_loading_member_holds_32_party_lines_and_drops_the_33rd() {
    let _timed = Timed::start("wld_040_party_hold_bound");
    let content = Content::new()
        .file(
            "profile/profile.toml",
            "name = 'synthetic'\nversion = '1.0.0'\nprofile_api = '3.0'\n\
             [parts]\nvalues = ['looks', 'level', 'quests_party']\n",
        )
        .file("profile/level.toml", "max=20")
        .file("profile/quests_party.toml", "")
        .file(
            "profile/world/quests_party.toml",
            "[party]\ninvite_interval=0.0\nchat_scope='world'",
        )
        // The names of the creation tables below (GST-110).
        .file(
            "strings/en/nation.toml",
            "'nation.one' = 'One'\n'nation.two' = 'Two'\n",
        )
        .file(
            "tables/nations.toml",
            "[[row]]\nid=1\nname='nation.one'\n[[row]]\nid=2\nname='nation.two'",
        );
    let world = World::start_with(content, |config| {
        config.worlds[0].simulation_seed = Some(20);
        config.limits.rate_chat_burst = 64;
    })
    .await;
    let chief = world
        .player(Seed {
            level: 3,
            ..Seed::new("Chief")
        })
        .await;
    let traveller = world
        .player(Seed {
            level: 3,
            ..Seed::new("Traveller").gm(GmLevel::GameMaster)
        })
        .await;
    let (mut chief_bot, chief_entity, _) = world.join("Chief", chief).await;
    let (mut traveller_bot, _, _) = world.join("Traveller", traveller).await;
    chief_bot
        .party_invite(PartyInvite {
            name: "Traveller".into(),
        })
        .unwrap();
    let invite = message(&mut traveller_bot, |message| match message {
        ServerMessage::PartyInvited(invite) => Some(invite),
        _ => None,
    })
    .await;
    assert_eq!(invite.from, chief.0);
    traveller_bot
        .party_answer(PartyAnswer {
            from: chief.0,
            accept: true,
            blocked: false,
        })
        .unwrap();
    for bot in [&mut chief_bot, &mut traveller_bot] {
        message(bot, |message| match message {
            ServerMessage::PartyInfo(info) => Some(info),
            _ => None,
        })
        .await;
    }

    zone_change(&mut traveller_bot, 2).await;
    message(&mut chief_bot, |message| match message {
        ServerMessage::PartyMemberInfo(info) if info.member == traveller.0 && info.online => Some(()),
        _ => None,
    })
    .await;
    for index in 0..=HELD_LINES {
        let text = format!("held {index}");
        send(&chief_bot, ChatChannel::Party, None, &text);
        let echo = line(&mut chief_bot, ChatChannel::Party).await;
        assert_eq!(echo.text, text);
    }
    no_chat_fail(&zone_barrier(&mut chief_bot, chief_entity).await);

    traveller_bot.zone_ready(2).await.unwrap();
    send(&chief_bot, ChatChannel::Party, None, "after arrival");
    for index in 0..HELD_LINES {
        let heard = line(&mut traveller_bot, ChatChannel::Party).await;
        assert_eq!(heard.text, format!("held {index}"));
    }
    let next = line(&mut traveller_bot, ChatChannel::Party).await;
    assert_eq!(next.text, "after arrival");
    world.end().await;
}

/// WLD-040 (Q-2206), CSS-034: a clan request's result waits behind the member's new clan tag
/// until its zone's next clan tick, at most 64 per session. The chief changes a member's duty 65
/// times without a tick (each change's `ClanEvent` arrives at once, its result does not); the
/// tick then delivers 64 results and the 65th has been dropped.
#[tokio::test]
async fn wld_040_q_2206_a_session_holds_64_clan_results_behind_its_tag_and_drops_the_65th() {
    let _timed = Timed::start("wld_040_clan_hold_bound");
    let duties = "[[row]]\nid=1\nchief=true\nsort=0\npermissions=['appoint']\n\
                  [[row]]\nid=2\nsort=100\n\
                  [[row]]\nid=4\nsort=50\nappointable=true\n";
    let f = Social::launch_with(
        Content::new()
            .part("social", "")
            .file("tables/clan_duties.toml", duties),
        &[("Alice", 1, 1), ("Bobby", 1, 1)],
        |db, ids| {
            seed_clan(db, ids, "Blue");
        },
        |config| config.limits.rate_social_burst = 200,
    )
    .await;
    let (mut alice, entered) = f.enter(0).await;
    let (_bobby, _) = f.enter(1).await;
    let alice_entity = entered.entity;
    f.drain(&mut alice, alice_entity, 1).await;

    let duty_results = |seen: &[ServerMessage]| {
        seen.iter()
            .filter(|message| {
                matches!(message, ServerMessage::SocialResult(result)
                    if result.action == SocialAction::ClanDuty && result.code == SocialCode::Ok)
            })
            .count()
    };
    let mut early = Vec::new();
    for index in 0..=HELD_CLAN_EVENTS {
        let duty = if index % 2 == 0 { 4 } else { 2 };
        alice
            .clan_set_duty(ClanSetDuty {
                name: "Bobby".into(),
                duty,
            })
            .unwrap();
        message(&mut alice, |message| match message {
            ServerMessage::ClanEvent(event)
                if event.kind == ClanEventKind::Duty && event.value == Some(i64::from(duty)) =>
            {
                Some(())
            }
            ServerMessage::SocialResult(result) if result.action == SocialAction::ClanDuty => {
                early.push(result);
                None
            }
            _ => None,
        })
        .await;
    }
    assert!(early.is_empty(), "results before the tag: {early:?}");
    let seen = f.drain(&mut alice, alice_entity, 2).await;
    assert_eq!(duty_results(&seen), HELD_CLAN_EVENTS, "{seen:?}");
    f.world.harness.shutdown().await.unwrap();
}
