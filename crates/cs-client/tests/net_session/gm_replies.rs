//! T-GM-03 (GM-015, Q-2266): a GM command's answer shows in the chat window.

use cs_client::{
    front::{FrontRuntime, session::SessionEvent},
    session::messages::ServerMessage,
};
use cs_platform::input::{
    ButtonState::{Pressed, Released},
    InputEvent, KeyCode, LogicalKey, NamedKey, TextEvent,
};
use cs_storage::GmLevel;
use std::time::Duration;
use tokio::time::timeout;

use super::{
    fixture::{WAIT, seed_with_gm, server},
    harness::{LiveSession, Presentation, client_source, step_until, step_until_within},
};

/// GM-015's default colours.
const REPLY: u32 = 0xffff_ff00;
const REFUSED: u32 = 0xffff_8080;

fn key(session: &mut LiveSession<'_>, code: KeyCode, logical: LogicalKey) {
    for state in [Pressed, Released] {
        session.key(code, logical.clone(), state);
        session.step();
    }
}

/// Types `line` into the chat entry and sends it.
fn type_line(session: &mut LiveSession<'_>, line: &str) {
    key(session, KeyCode::Enter, LogicalKey::Named(NamedKey::Enter));
    session
        .front
        .queue_input(InputEvent::Text(TextEvent::Chars(line.into())));
    session.step();
    key(session, KeyCode::Enter, LogicalKey::Named(NamedKey::Enter));
}

fn answers(session: &LiveSession<'_>) -> Vec<(bool, String)> {
    session
        .received
        .iter()
        .filter_map(|message| match message {
            ServerMessage::GmResult { ok, text } => Some((*ok, text.clone())),
            _ => None,
        })
        .collect()
}

fn chat(front: &FrontRuntime) -> Vec<(String, u32)> {
    front
        .hud()
        .unwrap()
        .chat_lines(false)
        .map(|line| (line.text.clone(), line.colour))
        .collect()
}

/// The rows the chat window's output draws, oldest first.
fn drawn(front: &FrontRuntime) -> Vec<String> {
    let windows = &front.ui.windows;
    let tree = &windows
        .window(windows.named_window("chat").unwrap())
        .unwrap()
        .tree;
    let output = tree.node(tree.find(["text0"]).unwrap()).unwrap();
    let cs_ui::controls::ControlState::List(state) = &output.control else {
        panic!("chat output")
    };
    state.rows().iter().map(|row| row.text.clone()).collect()
}

/// Q-2270: the newest drawn row ends with the answer's last item (for `/help`, its last command). The live
/// presentation has no glyph widths, so a line is one row here; the two-row cut itself is the output's unit test.
fn ends_with_answer(front: &FrontRuntime, answer: &str) -> bool {
    let last = answer.rsplit(", ").next().unwrap_or_default().trim_end();
    !last.is_empty()
        && drawn(front)
            .last()
            .is_some_and(|row| row.trim_end().ends_with(last))
}

/// The chat lines an answer must add: each non-empty line of its text, in order, in its colour.
fn expected(answers: &[(bool, String)]) -> Vec<(String, u32)> {
    answers
        .iter()
        .flat_map(|(ok, text)| {
            let colour = if *ok { REPLY } else { REFUSED };
            text.lines()
                .filter(|row| !row.is_empty())
                .map(move |row| (row.to_owned(), colour))
        })
        .collect()
}

// T-GM-03: a GM types `/help`, `/where` and an unknown command; the chat window shows each answer's full text (`/help` past two rows, Q-2270) in
// its colour. A report of two pages shows every row in order. With answers hidden, as the capture runner runs,
// a command shows nothing.
#[tokio::test]
async fn t_gm_03_answers_show_in_the_chat_window() {
    let (_dir, server) = timeout(WAIT, server()).await.unwrap();
    seed_with_gm(
        &server,
        "Keeper",
        "KeeperHero",
        [12.0, 0.0, 12.0],
        [100, 50],
        GmLevel::GameMaster,
    )
    .await;
    let source = client_source(cs_testdata::hud::HUD, "");
    let presentation = Presentation::new();
    let mut gm = LiveSession::enter(&server, &source, &presentation, "Keeper").await;
    let before = chat(&gm.front);

    for (line, count) in [("/help", 1), ("/where", 2), ("/no_such_command", 3)] {
        type_line(&mut gm, line);
        step_until(&mut [&mut gm], line, |[gm]| answers(gm).len() == count).await;
        if count == 1 {
            // Q-2270: the view ends with `/help`'s last command.
            let help = answers(&gm)[0].1.clone();
            step_until_within(
                &mut [&mut gm],
                "/help drawn whole",
                Duration::from_secs(3),
                |[gm]| ends_with_answer(&gm.front, &help),
            )
            .await;
        }
    }
    let typed = answers(&gm);
    assert_eq!(
        typed.iter().map(|(ok, _)| *ok).collect::<Vec<_>>(),
        [true, true, false],
        "{typed:?}"
    );
    assert!(typed.iter().all(|(_, text)| !text.is_empty()));
    let mut wanted = before.clone();
    wanted.extend(expected(&typed));
    assert_eq!(chat(&gm.front), wanted);

    // A report of two pages, as cs-server pages it (GM-014): each page's rows follow the page number, in order.
    let pages = [
        (true, "[1/2]\nrow 1\nrow 2".to_owned()),
        (true, "[2/2]\nrow 3".to_owned()),
    ];
    gm.held.borrow_mut().extend(pages.iter().map(|(ok, text)| {
        SessionEvent::WorldMessage(ServerMessage::GmResult {
            ok: *ok,
            text: text.clone(),
        })
    }));
    step_until(&mut [&mut gm], "both report pages", |[gm]| answers(gm).len() == 5).await;
    wanted.extend(["[1/2]", "row 1", "row 2", "[2/2]", "row 3"].map(|row| (row.to_owned(), REPLY)));
    assert_eq!(chat(&gm.front), wanted);

    // The capture runner's own commands show no answer.
    gm.front.set_gm_replies_shown(false);
    type_line(&mut gm, "/where");
    step_until(&mut [&mut gm], "a hidden answer", |[gm]| answers(gm).len() == 6).await;
    assert_eq!(chat(&gm.front), wanted);

    drop(gm);
    timeout(WAIT, server.shutdown()).await.unwrap().unwrap();
}
