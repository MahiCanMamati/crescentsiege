//! NQS-091 without a `stat_reset` rule: the reset's default sets each creation stat to the base of the
//! character's `creation` row (CHA-002), as GM-002 `statreset` runs it (Q-1603).

use super::*;

/// NQS-091, GM-002: with no `stat_reset` rule, `statreset` sets the target's creation stats (40 and 41) to its
/// `creation` row's bases (5 and 8), and the result is saved.
#[tokio::test]
async fn nqs_091_without_a_rule_statreset_sets_the_creation_rows_bases() {
    let _timed = Timed::start("nqs_091_default_reset");
    let content = Content::new()
        // The names of the creation tables below (GST-110).
        .file("strings/en/race.toml", "'race.one' = 'One'\n")
        .file("strings/en/class.toml", "'class.one' = 'One'\n")
        .file(
            "strings/en/stat.toml",
            "'stat.power' = 'Power'\n'stat.grace' = 'Grace'\n",
        )
        .file(
            "tables/races.toml",
            "[[row]]\nid = 1\nnation = 1\nname = 'race.one'\ndefault_class = 1\nlooks = 0\n",
        )
        .file(
            "tables/classes.toml",
            "[[row]]\nid = 1\nname = 'class.one'\ncreate_slot = 1\nfavoured = [40]\n",
        )
        .file(
            "tables/creation_stats.toml",
            "[[row]]\nid = 40\nname = 'stat.power'\nui_key = 'power'\norder = 0\n\
             [[row]]\nid = 41\nname = 'stat.grace'\nui_key = 'grace'\norder = 1\n",
        )
        .file(
            "tables/creation.toml",
            "[[row]]\nid = 1\nrace = 1\nclass = 1\nbase = [5, 8]\npoints = 3\nright_hand = 0\n\
             left_hand = 0\nparts = []\n",
        )
        .file(
            "tables/stats.toml",
            "[[row]]\nid = 30\nkey = 'free_stat_points'\n[[row]]\nid = 31\nkey = 'free_skill_points'\n\
             [[row]]\nid = 40\nkey = 'power'\n[[row]]\nid = 41\nkey = 'grace'\n",
        );
    let world = World::start(content).await;
    let keeper = world.player(Seed::new("Keeper").gm(GmLevel::GameMaster)).await;
    let holder = world.player(Seed::new("Holder").at(8.0, 4.0)).await;
    let (mut gm_bot, _, _) = world.join("Keeper", keeper).await;
    let (mut bot, entity, _) = world.join("Holder", holder).await;
    let reply = gm(&mut gm_bot, "statreset Holder").await;
    assert!(reply.starts_with("reset Holder's stats"), "{reply}");
    let reset = zone_barrier(&mut bot, entity).await;
    let stats = last_stats(&reset);
    assert_eq!((stat(stats, 40), stat(stats, 41)), (Some(5), Some(8)));
    bot.send(ClientMessage::Logout(Logout {})).unwrap();
    assert!(matches!(
        bot.leave_answer().await.unwrap(),
        LeaveAnswer::Disconnected(_)
    ));
    let saved = world.saved(holder).await;
    for value in [StoredStat { id: 40, value: 5 }, StoredStat { id: 41, value: 8 }] {
        assert!(saved.stats.contains(&value), "{:?}", saved.stats);
    }
    world.end().await;
}
