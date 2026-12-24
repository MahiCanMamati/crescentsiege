//! GM-002 `var` with `session.` names on the running server (TST-007): the 256-variable limit.
use super::*;

/// NQS-021 (Q-2075): a character holds at most 256 session variables. With 256 set, a GM `var`
/// naming a new one is refused and stores nothing, while one naming a held variable still
/// changes it.
#[tokio::test]
async fn nqs_021_q2075_gm_session_variables_refuse_a_new_name_at_256_and_update_held_ones() {
    let _timed = Timed::start("nqs_021_session_limit");
    let world = World::start_with(Content::new(), |config| {
        config.limits.rate_gm_per_sec = 10_000;
        config.limits.rate_gm_burst = 10_000;
    })
    .await;
    let id = world
        .player(Seed::new("Keeper").gm(GmLevel::GameMaster).at(4.0, 4.0))
        .await;
    let (mut bot, _, _) = world.join("Keeper", id).await;
    for index in 0..256 {
        assert_eq!(
            gm(&mut bot, &format!("var session.v{index} {index}")).await,
            format!("session.v{index} = {index}")
        );
    }
    let refused = gm_reply(&mut bot, "var session.extra 1").await;
    assert!(!refused.ok, "{refused:?}");
    assert_eq!(gm(&mut bot, "var session.extra").await, "session.extra = 0");
    assert_eq!(gm(&mut bot, "var session.v7 70").await, "session.v7 = 70");
    assert_eq!(gm(&mut bot, "var session.v7").await, "session.v7 = 70");
    world.end().await;
}
