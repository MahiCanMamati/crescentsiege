//! SKS-071: an `extend` adds total × percent ÷ 100 plus its own `duration` to the named
//! instance, so the new total is the old total plus that addition.

use super::*;

/// The wave B rows with the extend 209 also adding 2 s of its own: status 210 lasts 3 s, so the
/// extend adds 1.5 + 2 and the instance's total and remaining become 6.5 s.
#[tokio::test]
async fn sks_071_an_extend_adds_its_percent_of_the_total_and_its_own_duration() {
    let _timed = Timed::start("sks_071_extend_totals");
    let wave_b = include_str!("../../zone/skills_wave_b_rows.toml").replacen(
        "kind = \"extend\"\npercent = 50\n",
        "kind = \"extend\"\npercent = 50\nduration = 2.0\n",
        1,
    );
    assert!(wave_b.contains("duration = 2.0"));
    let effects = format!(
        "{}\n{}\n{wave_b}",
        include_str!("../../zone/skills_cast_effects.toml"),
        include_str!("../../zone/skills_effects_rows.toml"),
    );
    let extras = ArenaExtras {
        files: &[("tables/skill_effects.toml", &effects)],
        ..ArenaExtras::default()
    };
    let mut a = Arena::configured(1, false, false, false, Some(false), extras).await;
    let timed = own_status(&mut a.caster, 210, a.owner).await;
    assert_eq!(timed.total, Some(3.0));
    let mut cast = request(209, None, None);
    cast.status = Some(timed.instance);
    a.caster.skill_cast(cast).unwrap();
    let fired = fire(&mut a.caster, 209).await;
    effect(&mut a.caster, fired.cast).await;
    let update = status_update(&mut a.caster).await;
    assert_eq!(update.set[0].instance, timed.instance);
    assert_eq!(
        (
            update.set[0].extended,
            update.set[0].total,
            update.set[0].remaining
        ),
        (true, Some(6.5), Some(6.5))
    );
    a.server.shutdown().await.unwrap();
}
