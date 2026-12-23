//! ISV-037 (T-ISV-15): spending stat points reads the pool and the raised stat by their own ids.

use super::*;

/// ISV-037: `SpendStatPoint` takes `stat_point_cost` from the points pool and adds the points to
/// the raised stat, each read by its id whatever the order of the character's stored stats.
#[tokio::test]
async fn isv_037_spending_reads_the_pool_and_the_stat_by_their_ids() {
    let _timed = Timed::start("stat_points_by_id");
    let content = social("[mail]\ninterval=0\n")
        .part(
            "items",
            "[stats]\nraisable = ['might']\npoints_stat = 'free_stat_points'\n",
        )
        .file(
            "profile/rules/points.luau",
            "return {stat_point_cost = function(c, stat, points) return points * 2 end}",
        )
        .file(
            "tables/stats.toml",
            "[[row]]\nid=40\nkey='might'\n[[row]]\nid=41\nkey='free_stat_points'\n",
        );
    let f = Social::launch(content, &[("Alice", 1, 1)], |db, ids| {
        seed_state(db, ids[0], |state| {
            // The pool first, so a lookup that takes any other id reads the wrong value.
            state.stats = vec![
                cs_storage::StatValue { id: 41, value: 5 },
                cs_storage::StatValue { id: 40, value: 10 },
            ];
        });
    })
    .await;
    let (mut a, _) = f.enter(0).await;
    ready(&f, &mut a).await;
    a.spend_stat_point(cs_bot::proto::SpendStatPoint {
        seq: 1,
        stat: 40,
        points: 2,
    })
    .unwrap();
    let mut stats = None;
    let reply = f
        .receive(&mut a, |message| match message {
            ServerMessage::SelfStats(update) => {
                stats = Some(update.stats);
                None
            }
            ServerMessage::ItemResult(reply) if reply.seq == 1 => Some(reply),
            _ => None,
        })
        .await;
    assert_eq!(reply.code, cs_bot::proto::ItemCode::Ok);
    let stats = stats.expect("no stats before the result");
    let value = |id| stats.iter().find(|stat| stat.id == id).map(|stat| stat.value);
    assert_eq!((value(40), value(41)), (Some(12), Some(1)));
    f.world.harness.shutdown().await.unwrap();
}
