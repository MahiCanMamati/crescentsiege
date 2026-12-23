//! Status ticks and changes seen from outside: SKS-084 (an NPC that needs `npc_effect` takes no
//! tick from a status without it) and SKS-058 (a stun status interrupts the main cast).

use super::*;

/// The cast arena's skill and effect tables with `skills` and `effects` rows added.
fn tables_with(skills: &str, effects: &str) -> (String, String) {
    (
        format!(
            "{}\n{}\n{skills}",
            include_str!("../../zone/skills_cast.toml"),
            include_str!("../../zone/skills_effects.toml"),
        ),
        format!(
            "{}\n{}\n{effects}",
            include_str!("../../zone/skills_cast_effects.toml"),
            include_str!("../../zone/skills_effects_rows.toml"),
        ),
    )
}

/// SKS-084: an over-time instance of a status with `npc_effect` false (14) is held by an NPC
/// without effect: none of its ticks lands.
#[tokio::test]
async fn sks_084_an_npc_takes_no_tick_of_a_status_without_npc_effect() {
    let _timed = Timed::start("sks_084_inert_ticks");
    let (skills, effects) = tables_with(
        "[[row]]\nid = 161\nname = \"test.inert_periodic\"\naim = \"target\"\naffects = \"everyone\"\nrange_mode = \"unlimited\"\n",
        "[[row]]\nskill = 161\norder = 0\nkind = \"over_time\"\nstatus = 14\ntotal = -12\nduration = 1\ninterval = 2\n",
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        None,
        ArenaExtras {
            files: &[
                ("tables/skills.toml", &skills),
                ("tables/skill_effects.toml", &effects),
            ],
            ..ArenaExtras::default()
        },
    )
    .await;
    let periodic = land(&mut a.caster, 161, Some(a.npc), None).await;
    let cast = periodic.cast;
    a.tick(41).await;
    zone_barrier(
        &mut a.caster,
        a.npc,
        |message| matches!(message, ServerMessage::SkillEffect(effect) if effect.cast == cast),
    )
    .await;
    a.server.shutdown().await.unwrap();
}

/// SKS-058: a stun status that lands on a caster mid-cast interrupts its main cast (`stunned`).
#[tokio::test]
async fn sks_058_a_stun_status_interrupts_the_main_cast() {
    let _timed = Timed::start("sks_058_stun_interrupts");
    let mut a = Arena::with_effects(1, false, false, true).await;
    a.caster.skill_cast(request(9, Some(a.npc), None)).unwrap();
    let cast = start(&mut a.caster, 9).await.cast;
    a.observer.skill_cast(request(107, Some(a.owner), None)).unwrap();
    let reason = world_message(&mut a.caster, |message| match message {
        ServerMessage::SkillInterrupted(stopped) if stopped.cast == cast => Some(stopped.reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, SkillInterruptedReason::Stunned);
    a.server.shutdown().await.unwrap();
}
