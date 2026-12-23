//! FMS-047: a familiar's `cancel_status` ends the newest cancellable instance of the asked status
//! kind only; another cancellable status it holds is not a match.

use cs_bot::proto::*;
use cs_storage::GmLevel;

use super::super::{NO_REGEN, Timed, message};
use super::kit::*;

/// A familiar self buff that applies status 2; statuses 1 and 2 are both cancellable.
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
status=2
duration=-1
";

const STATUSES: &str = "
[[row]]
id=1
key='ward'
visible=true
cancellable='always'

[[row]]
id=2
key='buff'
visible=true
cancellable='always'
";

#[tokio::test]
async fn fms_047_cancel_status_matches_the_asked_kind_only() {
    let _timed = Timed::start("fms_047_cancel_kind");
    let skills = format!("{SKILLS}{BUFF_SPELL}");
    let effects = format!("{EFFECTS}{BUFF_EFFECT}");
    let world = start(&[
        ("profile/rules/regen.luau", NO_REGEN),
        ("tables/skills.toml", &skills),
        ("tables/skill_effects.toml", &effects),
        ("tables/statuses.toml", STATUSES),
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
    bot.familiar_cast(skill(2, 5)).unwrap();
    let statuses = message(&mut bot, |message| match message {
        ServerMessage::EntityStatuses(statuses) if statuses.id == familiar => Some(statuses),
        ServerMessage::SkillFailed(failure) if failure.seq == Some(2) => panic!("{failure:?}"),
        _ => None,
    })
    .await;
    assert_eq!(statuses.statuses[0].status, 2);
    let cancel = CompanionCommandKind::CancelStatus;
    for (seq, status, expected) in [
        (3, 1, CompanionCode::NotAllowed),
        (4, 2, CompanionCode::Ok),
        (5, 2, CompanionCode::NotAllowed),
    ] {
        let code = command(&mut bot, seq, familiar, cancel, None, None, Some(status))
            .await
            .code;
        assert_eq!(code, expected, "status {status}");
    }
    world.end().await;
}
