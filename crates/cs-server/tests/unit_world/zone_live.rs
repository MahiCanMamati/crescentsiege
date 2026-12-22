//! The zone's live movement and interest state (`zone/live.rs`): move relays and their rate,
//! the move guards, and what the players around a mover are sent.

use super::*;

/// The positions of the `EntityMove`s of `id` in `messages`, in order.
fn moves_of(messages: &[ServerMessage], id: EntityId) -> Vec<[f32; 3]> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::EntityMove(moved) if moved.id == id => Some(moved.position),
            _ => None,
        })
        .collect()
}

/// WLD-011: accepted moves go out at most `move.broadcast_rate` times a second per entity
/// (default 10: one every two ticks at 20 Hz). A move accepted on the tick after the last
/// broadcast is held, not sent, and the held move goes out when the interval ends, with no new
/// report needed.
#[tokio::test]
async fn wld_011_a_move_within_the_broadcast_interval_is_held_until_it_ends() {
    let _timed = Timed::start("wld_011_held_move");
    let mut arena = Arena::start(
        Content::new(),
        &[player("Watcher", 6.0, 4.5), player("Strider", 6.0, 4.0)],
    )
    .await;
    let strider = arena.ids[1];
    arena.tick(20).await;
    arena.messages(0).await;

    arena.walk(1, [6.1, 0.0, 4.0], 1, MoveMode::Walk).await;
    arena.tick(1).await;
    assert_eq!(moves_of(&arena.messages(0).await, strider), [[6.1, 0.0, 4.0]]);

    // One tick later: accepted but held.
    arena.walk(1, [6.2, 0.0, 4.0], 2, MoveMode::Walk).await;
    arena.tick(1).await;
    assert_eq!(
        moves_of(&arena.messages(0).await, strider),
        Vec::<[f32; 3]>::new()
    );

    // The interval has ended: the held move goes out on its own.
    arena.tick(1).await;
    assert_eq!(moves_of(&arena.messages(0).await, strider), [[6.2, 0.0, 4.0]]);
    arena.stop().await;
}

/// The `EntityState` bits of `id` in `messages`, in order.
fn states_of(messages: &[ServerMessage], id: EntityId) -> Vec<u32> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::EntityState(state) if state.id == id => Some(state.state),
            _ => None,
        })
        .collect()
}

/// WLD-010: a moving `MoveInput` clears the `sitting` state bit and only it. A seated player's
/// `stop` report keeps it seated; its walk sends it and its neighbour an `EntityState` with the
/// bits it had before sitting.
#[tokio::test]
async fn wld_010_a_moving_report_clears_only_the_sitting_bit() {
    use cs_bot::proto::{ClientMessage, Posture, entity_state_bits::SITTING};
    let _timed = Timed::start("wld_010_stand_by_moving");
    let mut arena = Arena::start(
        Content::new(),
        &[player("Watcher", 6.0, 4.5), player("Sitter", 6.0, 4.0)],
    )
    .await;
    let sitter = arena.ids[1];
    arena.tick(20).await;
    let (_, _, standing) = arena.player_vitals(1).await;
    arena.messages(0).await;
    arena.bots[1]
        .send(ClientMessage::Posture(Posture { sitting: true }))
        .unwrap();
    arena.messages(1).await;
    assert_eq!(states_of(&arena.messages(0).await, sitter), [standing | SITTING]);

    // A stop where it sits: still seated.
    arena.walk(1, [6.0, 0.0, 4.0], 1, MoveMode::Stop).await;
    arena.tick(2).await;
    arena.messages(1).await;
    assert_eq!(states_of(&arena.messages(0).await, sitter), Vec::<u32>::new());

    // A walk: standing again, with nothing else changed.
    arena.walk(1, [6.2, 0.0, 4.0], 2, MoveMode::Walk).await;
    arena.tick(1).await;
    assert_eq!(states_of(&arena.messages(1).await, sitter), [standing]);
    assert_eq!(states_of(&arena.messages(0).await, sitter), [standing]);
    arena.stop().await;
}
