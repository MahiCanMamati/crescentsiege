//! SKS-100 (the GM `status` command) and SKS-056: a status a GM applies carries no effect row, so
//! it is beneficial when the GM is the target or its friend, and harmful on an enemy; `unstatus`
//! ends it again.

use super::*;

#[tokio::test]
async fn sks_056_100_a_gm_status_is_beneficial_on_self_and_friends_and_harmful_on_enemies() {
    let _timed = Timed::start("sks_100_gm_status");
    let content = Content::new().file("tables/statuses.toml", "[[row]]\nid = 1\nkey = 'marked'\n");
    let mut arena = Arena::start(
        content,
        &[
            player("Warden", 10.0, 4.0).gm(),
            player("Ally", 11.0, 4.0),
            player("Rival", 12.0, 4.0).nation(2),
        ],
    )
    .await;
    // The GM's own case last: its result and its update share one stream.
    for (name, index, beneficial) in [("Ally", 1, true), ("Rival", 2, false), ("Warden", 0, true)] {
        arena.bots[0]
            .gm_command(&format!("status marked 30 {name}"))
            .unwrap();
        let update = arena
            .wait(index, |message| match message {
                ServerMessage::StatusUpdate(update) if !update.set.is_empty() => Some(update),
                _ => None,
            })
            .await;
        assert_eq!(update.set[0].status, 1, "{name}");
        assert_eq!(update.set[0].beneficial, beneficial, "{name}");
        if index != 0 {
            let result = arena
                .wait(0, |message| match message {
                    ServerMessage::GmResult(result) => Some(result),
                    _ => None,
                })
                .await;
            assert!(result.ok, "{name}: {result:?}");
        }
    }
    // `unstatus <key> <name>` ends that status on the named player.
    arena.gm(0, "unstatus marked Ally").await;
    let removed = arena
        .wait(1, |message| match message {
            ServerMessage::StatusUpdate(update) if !update.removed.is_empty() => Some(update.removed),
            _ => None,
        })
        .await;
    assert_eq!(removed.len(), 1);
    arena.stop().await;
}

/// SKS-058: a status whose state changes the target's state bits publishes the new state to the
/// target and to its neighbours, and its end clears the bit again: `silenced` and `stunned` each.
#[tokio::test]
async fn sks_058_stun_and_silence_statuses_set_and_clear_their_state_bits() {
    use cs_bot::proto::entity_state_bits::{SILENCED, STUNNED};
    let _timed = Timed::start("sks_058_state_publish");
    let statuses = "[[row]]\nid = 1\nkey = 'dazed'\nstates = ['stunned']\n\n\
                    [[row]]\nid = 2\nkey = 'hushed'\nstates = ['silenced']\n";
    let content = Content::new().file("tables/statuses.toml", statuses);
    let mut arena = Arena::start(
        content,
        &[player("Warden", 10.0, 4.0).gm(), player("Ally", 11.0, 4.0)],
    )
    .await;
    let ally = arena.ids[1];
    for (key, bit) in [("hushed", SILENCED), ("dazed", STUNNED)] {
        for (line, on) in [
            (format!("status {key} 30 Ally"), true),
            (format!("unstatus {key} Ally"), false),
        ] {
            arena.bots[0].gm_command(&line).unwrap();
            // Only the state asked for: an earlier state of the target doesn't count.
            for index in [0, 1] {
                arena
                    .wait(index, |message| match message {
                        ServerMessage::EntityState(state)
                            if state.id == ally && (state.state & bit != 0) == on =>
                        {
                            Some(())
                        }
                        _ => None,
                    })
                    .await;
            }
        }
    }
    arena.stop().await;
}

/// SKS-100 `unstatus [key] [name]`: a lone word that is no status key is the name, so
/// `unstatus <name>` ends every status on that character; a key that names no status before a
/// name answers `unknown status` and ends nothing.
#[tokio::test]
async fn sks_100_unstatus_with_only_a_name_ends_all_and_an_unknown_key_is_refused() {
    let _timed = Timed::start("sks_100_unstatus_name");
    let content = Content::new().file("tables/statuses.toml", "[[row]]\nid = 1\nkey = 'marked'\n");
    let mut arena = Arena::start(
        content,
        &[player("Warden", 10.0, 4.0).gm(), player("Ally", 11.0, 4.0)],
    )
    .await;
    arena.gm(0, "status marked 30 Ally").await;
    arena
        .wait(1, |message| match message {
            ServerMessage::StatusUpdate(update) if !update.set.is_empty() => Some(()),
            _ => None,
        })
        .await;
    arena.bots[0].gm_command("unstatus unmarked Ally").unwrap();
    let refused = arena
        .wait(0, |message| match message {
            ServerMessage::GmResult(result) => Some(result),
            _ => None,
        })
        .await;
    assert_eq!((refused.ok, refused.text.as_str()), (false, "unknown status"));
    arena.gm(0, "unstatus Ally").await;
    let removed = arena
        .wait(1, |message| match message {
            ServerMessage::StatusUpdate(update) if !update.removed.is_empty() => Some(update.removed),
            _ => None,
        })
        .await;
    assert_eq!(removed.len(), 1);
    arena.stop().await;
}
