//! specs/47 SKS-055: statuses on a familiar. The in-process port of the familiar half of the socket
//! test `t_tst_044_familiar_self_buff_and_periodic_status_without_npc_effect`.

use cs_bot::proto::*;
use cs_server::server::{CombatTestCommand as Command, CombatTestReply as Reply};
use cs_storage::GmLevel;

use super::super::{NO_REGEN, Timed, message};
use super::kit::*;

/// A familiar self buff whose status (1) has `npc_effect` false: +6 attack and +20 hp_max.
const BUFF_SPELL: &str = "
[[row]]
id=5
name='skill.familiar_buff'
caster='familiar'
page=0
aim='self'
affects='self'
";

const BUFF_EFFECT: &str = "
[[row]]
skill=5
order=0
kind='status'
status=1
duration=-1
mods=[{value='attack', add=6, percent=100}, {value='hp_max', add=20, percent=100}]
";

/// SKS-055: on an NPC a status with `npc_effect` false is held without effect, except on a
/// familiar (a companion of role `familiar`, MSG-094), which takes its effect as a player does.
/// The familiar's own self buff, whose status has `npc_effect` false, raises its attack and
/// hp_max, and its rule view lists the status as acting on it.
#[tokio::test]
async fn sks_055_a_familiar_takes_the_effect_of_a_status_without_npc_effect() {
    let _timed = Timed::start("sks_055_familiar");
    let skills = format!("{SKILLS}{BUFF_SPELL}");
    let effects = format!("{EFFECTS}{BUFF_EFFECT}");
    let world = start(&[
        ("profile/rules/regen.luau", NO_REGEN),
        ("tables/skills.toml", &skills),
        ("tables/skill_effects.toml", &effects),
        (
            "tables/statuses.toml",
            "[[row]]\nid=1\nkey='buff'\nvisible=true\nnpc_effect=false",
        ),
    ])
    .await;
    const SERIAL: u64 = 700;
    let id = owner(
        &world,
        "Keeper",
        GmLevel::Administrator,
        holding(vec![worn(SERIAL, 600)]),
    )
    .await;
    record(&world, id, SERIAL, 1, "Flint", |_| {}).await;
    let (mut bot, _, _) = world.join("Keeper", id).await;
    let familiar = summon(&mut bot, 1, 1).await.id;
    let view = |reply| match reply {
        Reply::RuleEntity(view) => view,
        reply => panic!("{reply:?}"),
    };
    let before = view(run(&world, Command::RuleEntity(familiar)).await);
    let attack = |view: &cs_script::Value| view.field("stats").unwrap().field("attack").unwrap().as_real();
    let hp_max = |view: &cs_script::Value| view.field("hp_max").unwrap().as_int();
    assert_eq!((attack(&before), hp_max(&before)), (Some(12.0), Some(100)));

    bot.familiar_cast(skill(2, 5)).unwrap();
    let statuses = message(&mut bot, |message| match message {
        ServerMessage::EntityStatuses(statuses) if statuses.id == familiar => Some(statuses),
        ServerMessage::SkillFailed(failure) if failure.seq == Some(2) => panic!("{failure:?}"),
        _ => None,
    })
    .await;
    assert_eq!(statuses.statuses[0].status, 1);
    let after = view(run(&world, Command::RuleEntity(familiar)).await);
    assert_eq!((attack(&after), hp_max(&after)), (Some(18.0), Some(120)));
    let Some(cs_script::Value::List(active)) = after.field("statuses") else {
        panic!("{after:?}")
    };
    assert_eq!(active.len(), 1, "{active:?}");
    world.end().await;
}

/// SKS-087 with SKS-059: a familiar's cooldown keeps running after its last status ends. Its
/// spell starts a 2 s cooldown and gives it a 0.5 s status; once the status has ended and the
/// cooldown has passed (2.5 s after the cast), the same spell fires again.
#[tokio::test]
async fn sks_087_a_familiar_cooldown_runs_on_after_its_statuses_end() {
    let _timed = Timed::start("sks_087_after_status");
    let skills = format!(
        "{SKILLS}\n[[row]]\nid=5\nname='skill.familiar_brief'\ncaster='familiar'\npage=0\naim='self'\naffects='self'\ncooldown=2\n"
    );
    let effects = format!("{EFFECTS}\n[[row]]\nskill=5\norder=0\nkind='status'\nstatus=1\nduration=0.5\n");
    let world = start(&[
        ("profile/rules/regen.luau", NO_REGEN),
        ("tables/skills.toml", &skills),
        ("tables/skill_effects.toml", &effects),
        ("tables/statuses.toml", "[[row]]\nid=1\nkey='brief'\nvisible=true"),
    ])
    .await;
    const SERIAL: u64 = 700;
    let id = owner(
        &world,
        "Keeper",
        GmLevel::Administrator,
        holding(vec![worn(SERIAL, 600)]),
    )
    .await;
    record(&world, id, SERIAL, 1, "Flint", |_| {}).await;
    let (mut bot, _, _) = world.join("Keeper", id).await;
    summon(&mut bot, 1, 1).await;
    let fired = async |bot: &mut cs_bot::Bot, seq: u16| {
        bot.familiar_cast(skill(seq, 5)).unwrap();
        message(bot, |message| match message {
            ServerMessage::SkillFire(fire) if fire.seq == Some(seq) => Some(()),
            ServerMessage::SkillFailed(failure) if failure.seq == Some(seq) => panic!("{failure:?}"),
            _ => None,
        })
        .await;
    };
    fired(&mut bot, 2).await;
    ticks(&world, 50).await;
    fired(&mut bot, 3).await;
    world.end().await;
}
