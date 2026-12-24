//! CSS-051 alliance chat on the running server (TST-007).
use cs_bot::proto::{ChatChannel, ChatFailReason, ChatSend, ServerMessage};

use super::clans::{Social, link_alliance, seed_clan};
use super::*;

fn alliance_line(text: &str) -> ChatSend {
    ChatSend {
        channel: ChatChannel::Alliance,
        to: None,
        text: text.into(),
    }
}

/// CSS-051: alliance chat from a clan outside any alliance gets `ChatFail { no_channel }` and
/// reaches no other unallied clan; from an allied clan it reaches the members of every clan of
/// its alliance and no one outside it.
#[tokio::test]
async fn css_051_alliance_chat_needs_an_alliance_and_stays_inside_it() {
    let _timed = Timed::start("css_051_alliance_chat");
    let f = Social::launch(
        Content::new().part("social", ""),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1), ("Dana", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[0..=0], "Blue");
            let gold = seed_clan(db, &ids[1..=1], "Gold");
            seed_clan(db, &ids[2..=2], "Grey");
            let red = seed_clan(db, &ids[3..=3], "Red");
            link_alliance(db, gold, red);
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let (mut c, ce) = f.enter(2).await;
    let (mut d, _) = f.enter(3).await;

    a.send_chat(alliance_line("Unallied")).unwrap();
    let reason = f
        .receive(&mut a, |message| match message {
            ServerMessage::ChatFail(failure) => Some(failure.reason),
            _ => None,
        })
        .await;
    assert_eq!(reason, ChatFailReason::NoChannel);

    b.send_chat(alliance_line("Allies")).unwrap();
    let heard = f
        .receive(&mut d, |message| match message {
            ServerMessage::ChatReceive(line) => Some(line),
            _ => None,
        })
        .await;
    assert_eq!((heard.from.as_str(), heard.text.as_str()), ("Bobby", "Allies"));
    let own = f
        .receive(&mut b, |message| match message {
            ServerMessage::ChatReceive(line) => Some(line.text),
            ServerMessage::ChatFail(failure) => panic!("{failure:?}"),
            _ => None,
        })
        .await;
    assert_eq!(own, "Allies");
    let seen = f.drain(&mut c, ce.entity, 2).await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::ChatReceive(_))),
        "{seen:?}"
    );
    f.world.harness.shutdown().await.unwrap();
}
