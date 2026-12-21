//! The handshake requests a session answers once (SES-030, MSG-003): `Hello`, which specs/32
//! makes valid in every state so that the session itself refuses a repeat, and `Login`, which a
//! client can pipeline behind a first one that the session has not answered yet; and the
//! requests still queued when a session ends.

use cs_bot::proto::{ClientMessage, DisconnectReason, Login, Role, ServerMessage};
use tokio::time::timeout;

use super::{Outcome, PASSWORD, START, Server, Timed, WATCHDOG, WORLD, closed, hello};

/// A login connection of a fresh account from its own address, after `HelloOk`.
async fn login_connection(server: &Server) -> (cs_bot::Bot, String) {
    let (name, _) = server.seed(100, START).await;
    let mut login = server.harness.connect().unwrap();
    login.hello(hello(Role::Login)).await.unwrap().unwrap();
    (login, name)
}

/// SES-030 (MSG-003): a connection leaves `hello` with its `HelloOk`, and a `Hello` after that is
/// a protocol error in every later phase of either role: a login session after `LoginOk`, a world
/// session after its `CharacterList` (authenticated by the ticket) and one in the world. The
/// world session neither refuses the repeat as an unavailable request nor ignores it.
#[tokio::test]
async fn ses_030_a_second_hello_closes_the_session_with_a_protocol_error() {
    let _timed = Timed::start("second_hello");
    let server = Server::start().await;

    let (mut login, name) = login_connection(&server).await;
    login.login(&name, PASSWORD).await.unwrap().unwrap();
    login.send(ClientMessage::Hello(hello(Role::Login))).unwrap();
    assert_eq!(
        closed(&mut login).await,
        Outcome::Closed(DisconnectReason::ProtocolError)
    );

    // In the world.
    let mut session = server.entering(100, START).await;
    session.bot.zone_ready(session.entered.zone).await.unwrap();
    session
        .bot
        .send(ClientMessage::Hello(hello(Role::World)))
        .unwrap();
    assert_eq!(
        closed(&mut session.bot).await,
        Outcome::Closed(DisconnectReason::ProtocolError)
    );

    // At character select, after the ticket: the world session holds the account.
    let (name, _) = server.seed(100, START).await;
    let mut login = server.harness.connect().unwrap();
    login.hello(hello(Role::Login)).await.unwrap().unwrap();
    login.login(&name, PASSWORD).await.unwrap().unwrap();
    let ticket = login.select_server(WORLD).await.unwrap();
    let mut world = server.harness.connect_world(WORLD).unwrap();
    world.hello(hello(Role::World)).await.unwrap().unwrap();
    world.ticket(&ticket.ticket).await.unwrap();
    world.send(ClientMessage::Hello(hello(Role::World))).unwrap();
    assert_eq!(
        closed(&mut world).await,
        Outcome::Closed(DisconnectReason::ProtocolError)
    );
    server.shutdown().await;
}

/// SES-030 (MSG-003), SES-003: a `Login` pipelined behind a successful one is answered as a
/// request outside its phase, whichever phase the reader saw it in: the connection closes with a
/// protocol error, which may overtake the first `LoginOk`. It is not authenticated again, so the
/// account's own session is not refused `already_online` and cut as a duplicate login.
#[tokio::test]
async fn ses_030_ses_003_a_login_pipelined_behind_a_successful_one_is_a_protocol_error() {
    let _timed = Timed::start("pipelined_login");
    let server = Server::start().await;
    let (mut login, name) = login_connection(&server).await;
    for _ in 0..2 {
        login
            .send(ClientMessage::Login(Login {
                account: name.clone(),
                password: PASSWORD.to_owned(),
            }))
            .unwrap();
    }
    let mut answers = Vec::new();
    let reason = timeout(WATCHDOG, async {
        loop {
            match login.recv().await {
                Ok(message) => answers.push(message),
                Err(cs_bot::BotError::Disconnected(reason)) => return reason,
                Err(error) => panic!("{error}"),
            }
        }
    })
    .await
    .expect("the session stayed open");
    assert_eq!(reason, DisconnectReason::ProtocolError, "{answers:?}");
    // The close may overtake the queued `LoginOk`; a second answer never comes.
    assert!(
        answers
            .iter()
            .all(|answer| matches!(answer, ServerMessage::LoginOk(_)))
            && answers.len() <= 1,
        "{answers:?}"
    );
    server.shutdown().await;
}

/// MSG-003, SES-030: a world request the reader accepted while the character was in the world,
/// still queued when the session ends, is checked and counted as a stale world request as the
/// session drains its connection. Here a `ReturnToCharacterSelect` leaves the world, a repeated
/// `Hello` behind it closes the session, and the `Posture` behind that is counted once, by the
/// reader or by the drain, before the server releases the account.
#[tokio::test]
async fn msg_003_a_world_request_queued_when_the_session_ends_is_counted_as_stale() {
    let _timed = Timed::start("queued_at_end");
    let server = Server::start().await;
    let (mut session, _) = server.in_world(100, START).await;
    let account = server
        .harness
        .storage()
        .load_character(session.character)
        .unwrap()
        .await
        .unwrap()
        .and_then(|character| character.account_id)
        .expect("the seeded character's account");
    let before = server.stale();
    for message in [
        ClientMessage::ReturnToCharacterSelect(cs_bot::proto::ReturnToCharacterSelect {}),
        ClientMessage::Hello(hello(Role::World)),
        ClientMessage::Posture(cs_bot::proto::Posture { sitting: true }),
    ] {
        session.bot.send(message).unwrap();
    }
    assert_eq!(
        closed(&mut session.bot).await,
        Outcome::Closed(DisconnectReason::ProtocolError)
    );
    let sessions = server.harness.server().sessions().unwrap();
    timeout(WATCHDOG, async {
        match sessions.claim(account).await {
            Ok(lease) => drop(lease),
            Err(existing) => existing.wait_finished().await,
        }
    })
    .await
    .expect("the server did not release the account");
    assert_eq!(server.stale(), before + 1);
    server.shutdown().await;
}

/// SES-001, NET-033: `HelloReject` names the minimum client build only when the reason is
/// `version` (the server's configured build), and then closes with the matching reason: `version`
/// for a protocol it cannot speak, `other` for another realm. In-process port of the rejection
/// half of `t_ses_01_hello_and_login_rejection_reasons`.
#[tokio::test]
async fn ses_001_hello_reject_names_the_minimum_build_only_for_a_version_reject() {
    use cs_bot::proto::{Hello, HelloRejectReason, ProtocolVersion};
    let _timed = Timed::start("hello_rejects");
    let server = Server::start().await;
    for (request, reason, min, disconnect) in [
        (
            Hello {
                protocol: ProtocolVersion { major: 9, minor: 0 },
                ..hello(Role::Login)
            },
            HelloRejectReason::Version,
            // The synthetic release's `client.minimum`.
            Some("0.1.0"),
            DisconnectReason::Version,
        ),
        (
            Hello {
                realm: "another-realm".into(),
                ..hello(Role::Login)
            },
            HelloRejectReason::Realm,
            None,
            DisconnectReason::Other,
        ),
    ] {
        let mut client = server.harness.connect().unwrap();
        let reply = client.hello(request).await.unwrap().unwrap_err();
        assert_eq!(reply.reason, reason);
        assert_eq!(reply.min_client_build.as_deref(), min, "{reason:?}");
        assert_eq!(closed(&mut client).await, Outcome::Closed(disconnect));
    }
    server.shutdown().await;
}

/// VER-007, SES-001: `HelloOk` lists the operator extensions both sides use, in the server's
/// order, each at the lower minor; an extension the client does not list, or lists at another
/// major, is left out. In-process port of the negotiation half of
/// `ver_007_operator_extensions_negotiate_dispatch_and_gate_both_directions`.
#[tokio::test]
async fn ver_007_hello_ok_lists_the_extensions_both_sides_use() {
    use cs_bot::proto::{Extension, Hello, ProtocolVersion};
    use cs_server::extensions::OperatorExtension;
    let _timed = Timed::start("hello_extensions");
    let version = |major, minor| ProtocolVersion { major, minor };
    let listed = |name: &str, major, minor| Extension {
        name: name.into(),
        version: version(major, minor),
    };
    let release = super::release();
    let mut config = cs_server::server::Harness::config(&release.root, super::REALM).unwrap();
    for extension in [
        OperatorExtension::new("maps", version(1, 2), |_, _| {}).message(0x7000, 0),
        OperatorExtension::new("votes", version(2, 0), |_, _| {}).message(0x7010, 0),
        OperatorExtension::new("trade", version(1, 3), |_, _| {}),
    ] {
        config.extensions.register(extension).unwrap();
    }
    let harness = cs_server::server::Harness::start(config).await.unwrap();
    let mut client = harness.connect().unwrap();
    let ok = client
        .hello(Hello {
            extensions: vec![
                listed("ghost", 1, 0),
                listed("trade", 1, 5),
                listed("maps", 1, 1),
                listed("votes", 1, 0),
            ],
            ..hello(Role::Login)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ok.extensions, [listed("maps", 1, 1), listed("trade", 1, 3)]);
    harness.shutdown().await.unwrap();
}
