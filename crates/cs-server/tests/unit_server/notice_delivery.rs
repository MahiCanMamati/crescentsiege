//! Delivery of notices pushed to a player who is not the requester (specs/32 message delivery;
//! specs/48 NQS-060, NQS-062; specs/49 CSS-102): the receiver gets each one while it only waits.
//! It sends no request of its own, and nothing ticks the zones, so a notice that sat in a queue
//! until the receiver's session next read or wrote would time out here.

use cs_bot::proto::{
    ClientMessage, FriendAdd, FriendStatus, PartyAnswer, PartyInvite, PartyInvited, ReturnToCharacterSelect,
    SocialAction, SocialCode,
};

use super::clans::Social;
use super::*;

/// The synthetic package with the `quests_party` parts: a party of up to four, no invitation
/// interval.
fn party_content() -> Content {
    Content::new()
        .file(
            "profile/profile.toml",
            "name = 'synthetic'\nversion = '1.0.0'\nprofile_api = '3.0'\n\
             [parts]\nvalues = ['looks', 'level', 'quests_party']\n",
        )
        .file("profile/level.toml", "max=20")
        .file("profile/quests_party.toml", "[party]\nmax_size=4")
        .file("profile/world/quests_party.toml", "[party]\ninvite_interval=0.0")
}

/// The leader invites `name`; the invitee accepts.
async fn accepted(leader: &Bot, invitee: &mut Bot, leader_id: CharId, name: &str) {
    leader.party_invite(PartyInvite { name: name.into() }).unwrap();
    let invited: PartyInvited = message(invitee, |message| match message {
        ServerMessage::PartyInvited(invited) => Some(invited),
        _ => None,
    })
    .await;
    assert_eq!(invited.from, leader_id.0);
    invitee
        .party_answer(PartyAnswer {
            from: leader_id.0,
            accept: true,
            blocked: false,
        })
        .unwrap();
}

/// Wait, sending nothing, for the `PartyMember` about `id`; the messages up to it.
async fn member_notice(bot: &mut Bot, id: CharId) -> Vec<ServerMessage> {
    until(
        bot,
        |message| matches!(message, ServerMessage::PartyMember(member) if member.member.id == id.0),
    )
    .await
}

/// As [`member_notice`], for a member already in the party: it gets the joiner only, not a new
/// party copy.
async fn joiner_notice(bot: &mut Bot, id: CharId) {
    let seen = member_notice(bot, id).await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::PartyInfo(_))),
        "{seen:?}"
    );
}

/// NQS-060, NQS-062: a party of four formed through requests. When the second, third and
/// fourth member join, every member already in the party gets the joiner's `PartyMember` while
/// it only waits: no request of its own, no session or zone round trip, no tick.
#[tokio::test]
async fn nqs_062_joiner_notice_reaches_every_waiting_member() {
    let _timed = Timed::start("nqs_062_joiner_notice");
    let world = World::start(party_content()).await;
    let names = ["Chief", "First", "Second", "Third"];
    let mut ids = Vec::new();
    for name in names {
        ids.push(world.player(Seed::new(name)).await);
    }
    let mut bots = Vec::new();
    for (name, &id) in names.iter().zip(&ids) {
        bots.push(world.join(name, id).await.0);
    }
    let [chief, first, second, third] = bots.as_mut_slice() else {
        unreachable!()
    };

    accepted(chief, first, ids[0], "First").await;
    for bot in [&mut *chief, &mut *first] {
        member_notice(bot, ids[1]).await;
    }
    accepted(chief, second, ids[0], "Second").await;
    member_notice(second, ids[2]).await;
    for bot in [&mut *chief, &mut *first] {
        joiner_notice(bot, ids[2]).await;
    }
    accepted(chief, third, ids[0], "Third").await;
    member_notice(third, ids[3]).await;
    for bot in [&mut *chief, &mut *first, &mut *second] {
        joiner_notice(bot, ids[3]).await;
    }
    world.end().await;
}

/// The next `FriendStatus` about `name`, waited for with nothing sent and no tick.
async fn friend_status(bot: &mut Bot, name: &str) -> FriendStatus {
    message(bot, |message| match message {
        ServerMessage::FriendStatus(status) if status.name == name => Some(status),
        _ => None,
    })
    .await
}

/// CSS-102: a friend entering the world and returning to character select is announced to the
/// player who lists it while that player only waits: the push needs no request or tick of the
/// receiver.
#[tokio::test]
async fn css_102_friend_status_reaches_a_waiting_follower() {
    let _timed = Timed::start("css_102_friend_status_waiting");
    let f = Social::launch(
        Content::new().part("social", "[friends]\ninterval=0\n"),
        &[("Alice", 1, 1), ("Bobby", 1, 1)],
        |_, _| {},
    )
    .await;
    let (mut alice, _) = f.enter(0).await;
    alice.friend_add(FriendAdd { name: "Bobby".into() }).unwrap();
    let added = f
        .receive(&mut alice, |message| match message {
            ServerMessage::SocialResult(result) if result.action == SocialAction::FriendAdd => {
                Some(result.code)
            }
            _ => None,
        })
        .await;
    assert_eq!(added, SocialCode::Ok);

    let (bobby, _) = f.enter(1).await;
    let status = friend_status(&mut alice, "Bobby").await;
    assert!(status.online && !status.removed, "{status:?}");

    bobby
        .send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
        .unwrap();
    let status = friend_status(&mut alice, "Bobby").await;
    assert!(!status.online && !status.party && !status.removed, "{status:?}");
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-102: a listed friend's `FriendStatus` follows its party: none while it stays out of one,
/// `party = true` when it joins one and `party = false` when it leaves.
#[tokio::test]
async fn css_102_friend_status_follows_a_friend_joining_and_leaving_a_party() {
    let _timed = Timed::start("css_102_friend_party");
    let content = Content::new()
        .file(
            "profile/profile.toml",
            "name = 'synthetic'\nversion = '1.0.0'\nprofile_api = '3.0'\n\
             [parts]\nvalues = ['looks', 'level', 'quests_party', 'social']\n",
        )
        .file("profile/level.toml", "max=20")
        .file("profile/social.toml", "[friends]\ninterval=0\n")
        .file("profile/quests_party.toml", "[party]\nmax_size=4")
        .file("profile/world/quests_party.toml", "[party]\ninvite_interval=0.0");
    let f = Social::launch(
        content,
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |_, _| {},
    )
    .await;
    let (mut alice, entered) = f.enter(0).await;
    alice.friend_add(FriendAdd { name: "Bobby".into() }).unwrap();
    let added = f
        .receive(&mut alice, |message| match message {
            ServerMessage::SocialResult(result) if result.action == SocialAction::FriendAdd => {
                Some(result.code)
            }
            _ => None,
        })
        .await;
    assert_eq!(added, SocialCode::Ok);
    let (mut bobby, _) = f.enter(1).await;
    let status = friend_status(&mut alice, "Bobby").await;
    assert!(status.online && !status.party, "{status:?}");
    let (carol, _) = f.enter(2).await;
    // Ticks with Bobby still out of a party announce no party.
    let seen = f.drain(&mut alice, entered.entity, 3).await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::FriendStatus(status) if status.party)),
        "{seen:?}"
    );

    accepted(&carol, &mut bobby, f.ids[2], "Bobby").await;
    let joined = f
        .receive(&mut alice, |message| match message {
            ServerMessage::FriendStatus(status) if status.name == "Bobby" => Some(status),
            _ => None,
        })
        .await;
    assert!(joined.online && joined.party, "{joined:?}");
    bobby.party_leave().unwrap();
    let left = f
        .receive(&mut alice, |message| match message {
            ServerMessage::FriendStatus(status) if status.name == "Bobby" => Some(status),
            _ => None,
        })
        .await;
    assert!(left.online && !left.party, "{left:?}");
    f.world.harness.shutdown().await.unwrap();
}

/// NQS-130 / GM-002 `party [name]`: the report names the party's leader, not its first other
/// member, and lists every member.
#[tokio::test]
async fn nqs_130_party_command_names_the_leader() {
    let _timed = Timed::start("nqs_130_party_leader");
    let world = World::start(party_content()).await;
    let names = ["Chief", "First"];
    let mut ids = Vec::new();
    for name in names {
        ids.push(world.player(Seed::new(name).gm(GmLevel::Helper)).await);
    }
    let (chief, _, _) = world.join("Chief", ids[0]).await;
    let (mut first, _, _) = world.join("First", ids[1]).await;
    accepted(&chief, &mut first, ids[0], "First").await;
    member_notice(&mut first, ids[1]).await;
    // The joiner is listed after the leader; the report names the leader whichever member asks.
    let report = gm(&mut first, "party").await;
    assert!(
        report.starts_with("Party ") && report.contains(" leader Chief, "),
        "{report}"
    );
    assert!(
        report.ends_with("members Chief, First") || report.ends_with("members First, Chief"),
        "{report}"
    );
    world.end().await;
}
