//! GM-002 `invisible` (Q-1765) on the running server: a trade, party or clan request to an
//! invisible GM from a player of GM level 0 is refused as if the GM were not there, and the GM
//! receives nothing; a GM of level 1 still reaches it, and a visible GM is reached by anyone.

use cs_bot::proto::{
    ClanInvite, ClanWarDeclare, ClanWarKind, ClientMessage, PartyCode, PartyInvite, SocialAction, SocialCode,
    TradeAsk, TradeReason,
};

use super::clans::{Social, seed_clan, seed_gm};
use super::*;

/// Three characters side by side in zone 1, each the chief of its own clan when `clans` holds
/// its index: Ordinary (GM level 0), Guide (level 1) and Keeper (level 2), invisible from entry
/// when `start_invisible` (Q-1585). Their level, 3, is inside the party level band.
struct Hidden {
    f: Social,
    ordinary: (Bot, EntityId),
    guide: (Bot, EntityId),
    keeper: (Bot, EntityId),
}

async fn hidden(start_invisible: bool, clans: &'static [usize]) -> Hidden {
    let content = Content::new()
        .part("level", "max=20")
        .part("gm", &format!("start_invisible = {start_invisible}\n"));
    let f = Social::launch(
        content,
        &[("Ordinary", 1, 1), ("Guide", 1, 1), ("Keeper", 1, 1)],
        |db, ids| {
            seed_gm(db, "Guide", GmLevel::Helper);
            seed_gm(db, "Keeper", GmLevel::GameMaster);
            for (&index, name) in clans.iter().zip(["Blue", "Green", "Gold"]) {
                seed_clan(db, &ids[index..=index], name);
            }
        },
    )
    .await;
    let (ordinary, o) = f.enter(0).await;
    let (guide, g) = f.enter(1).await;
    let (keeper, k) = f.enter(2).await;
    Hidden {
        f,
        ordinary: (ordinary, o.entity),
        guide: (guide, g.entity),
        keeper: (keeper, k.entity),
    }
}

/// The messages queued for `bot` up to a zone round trip, none of them accepted by `request`.
async fn received_nothing(bot: &mut Bot, entity: EntityId, request: impl Fn(&ServerMessage) -> bool) {
    let seen = zone_barrier(bot, entity).await;
    assert!(!seen.iter().any(request), "{seen:?}");
}

fn ask_trade(bot: &Bot, target: EntityId) {
    bot.send(ClientMessage::TradeAsk(TradeAsk { target })).unwrap();
}

async fn trade_asked(bot: &mut Bot, from: EntityId) {
    message(bot, |message| match message {
        ServerMessage::TradeAsked(asked) if asked.from == from => Some(()),
        _ => None,
    })
    .await;
}

fn trade_request(message: &ServerMessage) -> bool {
    matches!(
        message,
        ServerMessage::TradeAsked(_) | ServerMessage::TradeState(_)
    )
}

/// GM-002, Q-1765, ISV-074: a level-0 player's `TradeAsk` to an invisible GM beside it is
/// answered `TradeState { none, not_allowed }`, the answer for a target that is not a live
/// player character, and the GM gets nothing; a level-1 GM's ask reaches it.
#[tokio::test]
async fn gm_002_q_1765_trade_ask_to_an_invisible_gm_is_refused_to_players_only() {
    let _timed = Timed::start("gm_002_q_1765_trade_hidden");
    let Hidden {
        f,
        ordinary: (mut ordinary, _),
        guide: (guide, guide_entity),
        keeper: (mut keeper, keeper_entity),
    } = hidden(true, &[]).await;
    ask_trade(&ordinary, keeper_entity);
    let state = message(&mut ordinary, |message| match message {
        ServerMessage::TradeState(state) => Some(state),
        _ => None,
    })
    .await;
    assert_eq!(state.reason, Some(TradeReason::NotAllowed), "{state:?}");
    received_nothing(&mut keeper, keeper_entity, trade_request).await;

    ask_trade(&guide, keeper_entity);
    trade_asked(&mut keeper, guide_entity).await;
    f.world.end().await;
}

/// GM-002, Q-1765: a visible GM is asked to trade by a level-0 player as anyone is.
#[tokio::test]
async fn gm_002_q_1765_trade_ask_reaches_a_visible_gm() {
    let _timed = Timed::start("gm_002_q_1765_trade_visible");
    let Hidden {
        f,
        ordinary: (ordinary, ordinary_entity),
        keeper: (mut keeper, keeper_entity),
        ..
    } = hidden(false, &[]).await;
    ask_trade(&ordinary, keeper_entity);
    trade_asked(&mut keeper, ordinary_entity).await;
    f.world.end().await;
}

fn invite_party(bot: &Bot, name: &str) {
    bot.party_invite(PartyInvite { name: name.into() }).unwrap();
}

async fn party_invited(f: &Social, bot: &mut Bot, from: CharId) {
    f.receive(bot, |message| match message {
        ServerMessage::PartyInvited(invite) if invite.from == from.0 => Some(()),
        _ => None,
    })
    .await;
}

/// GM-002, Q-1765, NQS-061: a level-0 player's `PartyInvite` naming an invisible GM is refused
/// `not_found`, as a name nobody online has, and the GM gets no `PartyInvited`; a level-1 GM's
/// invite reaches it.
#[tokio::test]
async fn gm_002_q_1765_party_invite_to_an_invisible_gm_is_refused_to_players_only() {
    let _timed = Timed::start("gm_002_q_1765_party_hidden");
    let Hidden {
        f,
        ordinary: (mut ordinary, _),
        guide: (guide, _),
        keeper: (mut keeper, keeper_entity),
    } = hidden(true, &[]).await;
    invite_party(&ordinary, "Keeper");
    let refusal = f
        .receive(&mut ordinary, |message| match message {
            ServerMessage::PartyRefused(refusal) => Some(refusal),
            _ => None,
        })
        .await;
    assert_eq!(
        (refusal.name.as_str(), refusal.code),
        ("Keeper", PartyCode::NotFound)
    );
    received_nothing(&mut keeper, keeper_entity, |message| {
        matches!(message, ServerMessage::PartyInvited(_))
    })
    .await;

    invite_party(&guide, "Keeper");
    party_invited(&f, &mut keeper, f.ids[1]).await;
    f.world.end().await;
}

/// GM-002, Q-1765: a visible GM is invited to a party by a level-0 player as anyone is.
#[tokio::test]
async fn gm_002_q_1765_party_invite_reaches_a_visible_gm() {
    let _timed = Timed::start("gm_002_q_1765_party_visible");
    let Hidden {
        f,
        ordinary: (ordinary, _),
        keeper: (mut keeper, _),
        ..
    } = hidden(false, &[]).await;
    invite_party(&ordinary, "Keeper");
    party_invited(&f, &mut keeper, f.ids[0]).await;
    f.world.end().await;
}

fn clan_request(message: &ServerMessage) -> bool {
    matches!(
        message,
        ServerMessage::ClanInvited(_) | ServerMessage::ClanWarChallenged(_)
    )
}

/// GM-002, Q-1765, CSS-030: a level-0 clan chief's `ClanInvite` to an invisible GM beside it is
/// refused `not_found`, as for an entity that is not there, and the GM gets no `ClanInvited`; a
/// level-1 GM chief's invite reaches it.
#[tokio::test]
async fn gm_002_q_1765_clan_invite_to_an_invisible_gm_is_refused_to_players_only() {
    let _timed = Timed::start("gm_002_q_1765_clan_hidden");
    let Hidden {
        f,
        ordinary: (mut ordinary, _),
        guide: (guide, _),
        keeper: (mut keeper, keeper_entity),
    } = hidden(true, &[0, 1]).await;
    ordinary
        .clan_invite(ClanInvite {
            target: keeper_entity,
        })
        .unwrap();
    f.result(&mut ordinary, SocialAction::ClanInvite, SocialCode::NotFound)
        .await;
    received_nothing(&mut keeper, keeper_entity, clan_request).await;

    f.invite(&guide, &mut keeper, keeper_entity).await;
    f.world.end().await;
}

/// GM-002, Q-1765: a visible GM is invited to a clan by a level-0 chief as anyone is.
#[tokio::test]
async fn gm_002_q_1765_clan_invite_reaches_a_visible_gm() {
    let _timed = Timed::start("gm_002_q_1765_clan_visible");
    let Hidden {
        f,
        ordinary: (ordinary, _),
        keeper: (mut keeper, keeper_entity),
        ..
    } = hidden(false, &[0]).await;
    f.invite(&ordinary, &mut keeper, keeper_entity).await;
    f.world.end().await;
}

fn declare_war(bot: &Bot, name: &str) {
    bot.clan_war_declare(ClanWarDeclare {
        kind: ClanWarKind::War,
        target: None,
        name: Some(name.into()),
    })
    .unwrap();
}

async fn war_challenged(f: &Social, bot: &mut Bot) {
    f.receive(bot, |message| match message {
        ServerMessage::ClanWarChallenged(_) => Some(()),
        _ => None,
    })
    .await;
}

/// GM-002, Q-1765, CSS-040: a war declared by name on the clan of an invisible GM by a level-0
/// chief is answered `offline`, as for a name nobody online has, and the GM gets no challenge; a
/// level-1 GM chief's declaration reaches it.
#[tokio::test]
async fn gm_002_q_1765_clan_war_naming_an_invisible_gm_is_refused_to_players_only() {
    let _timed = Timed::start("gm_002_q_1765_war_hidden");
    let Hidden {
        f,
        ordinary: (mut ordinary, _),
        guide: (guide, _),
        keeper: (mut keeper, keeper_entity),
    } = hidden(true, &[0, 1, 2]).await;
    declare_war(&ordinary, "Keeper");
    f.result(&mut ordinary, SocialAction::ClanWar, SocialCode::Offline)
        .await;
    received_nothing(&mut keeper, keeper_entity, clan_request).await;

    declare_war(&guide, "Keeper");
    war_challenged(&f, &mut keeper).await;
    f.world.end().await;
}

/// GM-002, Q-1765: a war is declared by name on a visible GM's clan by a level-0 chief as on
/// anyone's.
#[tokio::test]
async fn gm_002_q_1765_clan_war_naming_a_visible_gm_reaches_it() {
    let _timed = Timed::start("gm_002_q_1765_war_visible");
    let Hidden {
        f,
        ordinary: (ordinary, _),
        keeper: (mut keeper, _),
        ..
    } = hidden(false, &[0, 2]).await;
    declare_war(&ordinary, "Keeper");
    war_challenged(&f, &mut keeper).await;
    f.world.end().await;
}
