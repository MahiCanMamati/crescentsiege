//! specs/4C §4: what a companion takes as its target, and what `stop` leaves it doing.

use cs_bot::proto::*;
use cs_server::server::{CombatTestCommand as Command, CombatTestReply as Reply};
use cs_storage::{CharacterState, GmLevel};

use super::super::{NO_REGEN, Timed, World, message};
use super::kit::*;

/// Every strike hits for 1 hp.
const ONE_HP: &str = "return { hit_chance=function() return 'normal' end, damage=function() return {hp=1,mp=0,attacker_hp=0,attacker_mp=0,stun=0} end }";

/// The companion's decision state and target.
async fn brain(world: &World, id: EntityId) -> (&'static str, Option<EntityId>) {
    match run(world, Command::InspectBrain(id)).await {
        Reply::Brain { state, target, .. } => (state, target),
        reply => panic!("{reply:?}"),
    }
}

/// FMS-047 `stop` (FMS-042): a `protect` familiar that took what struck its owner is `attacking`
/// it; `stop` drops the target and leaves it `standing`, before any later tick.
#[tokio::test]
async fn fms_047_stop_drops_the_target_and_leaves_the_companion_standing() {
    let _timed = Timed::start("fms_047_stop");
    let world = start(&[
        ("tables/npc_templates.toml", NPCS),
        ("tables/npc_combat.toml", COMBAT),
        ("profile/rules/regen.luau", NO_REGEN),
        ("profile/rules/target_test.luau", ONE_HP),
    ])
    .await;
    let id = owner(&world, "Keeper", GmLevel::Player, holding(vec![worn(700, 600)])).await;
    record(&world, id, 700, 1, "Penny", |_| ()).await;
    let (mut bot, keeper, _) = world.join("Keeper", id).await;
    let pet = summon(&mut bot, 2, 1).await;
    let enemy = spawn(&world, 2, [5.0, 0.0, 4.0]).await;
    set_stance(&mut bot, 3, pet.id, Stance::Protect, CompanionCode::Ok).await;
    npc_strike(&world, enemy, keeper).await;
    assert_eq!(brain(&world, pet.id).await, ("attacking", Some(enemy)));
    assert_eq!(
        order(&mut bot, 4, pet.id, CompanionCommandKind::Stop).await,
        CompanionCode::Ok
    );
    assert_eq!(brain(&world, pet.id).await, ("standing", None));
    world.end().await;
}

/// FMS-044, WLD-062: a `guard` searches for enemies of its owner's side within its
/// `search_range` around the owner. A monster of the owner's own nation and an `object` of the
/// enemy nation, both nearer, are no candidates; it takes the enemy monster.
#[tokio::test]
async fn fms_044_wld_062_a_guard_searches_past_its_own_nation_and_objects() {
    let _timed = Timed::start("fms_044_search");
    let kinds = KINDS.replace("key='sentry'", "key='sentry'\nsearch_range=6");
    let templates = format!(
        "{NPCS}\n[[row]]\nid=4\nkind='monster'\nname='npc.ally'\nnation=1\n[[row]]\nid=5\nkind='monster'\nname='npc.post'\nnation=2\n"
    );
    let combat = format!(
        "{COMBAT}\n[[row]]\nid=4\nhp_max=100\naggression='peaceful'\n[[row]]\nid=5\nhp_max=100\naggression='peaceful'\nflags=['object']\n"
    );
    let world = start(&[
        ("tables/companion_kinds.toml", kinds.as_str()),
        ("tables/npc_templates.toml", templates.as_str()),
        ("tables/npc_combat.toml", combat.as_str()),
        ("profile/rules/regen.luau", NO_REGEN),
        ("profile/rules/target_test.luau", ONE_HP),
    ])
    .await;
    let id = owner(&world, "Keeper", GmLevel::Player, CharacterState::default()).await;
    let (mut bot, _, _) = world.join("Keeper", id).await;
    // The owner stands at (4, 0, 4).
    let ally = spawn(&world, 4, [5.0, 0.0, 4.0]).await;
    let post = spawn(&world, 5, [4.0, 0.0, 5.5]).await;
    let enemy = spawn(&world, 2, [8.0, 0.0, 4.0]).await;
    let guard = summon(&mut bot, 2, 3).await;
    ticks(&world, 10).await;
    let (_, target) = brain(&world, guard.id).await;
    assert_eq!(target, Some(enemy), "ally {ally:?}, post {post:?}");
    world.end().await;
}

/// FMS-046, MSG-010: `hide` gives a guard the `hidden` state bit and any other stance ends it:
/// the owner's `EntityState` after `hide` has the bit, and after `guard` again it carries the
/// guard's state bits as they were before the hide.
#[tokio::test]
async fn fms_046_msg_010_leaving_hide_clears_only_the_hidden_bit() {
    use cs_bot::proto::entity_state_bits::HIDDEN;
    let _timed = Timed::start("fms_046_unhide");
    let world = start(&[("profile/rules/regen.luau", NO_REGEN)]).await;
    let id = owner(&world, "Keeper", GmLevel::Player, CharacterState::default()).await;
    let (mut bot, _, _) = world.join("Keeper", id).await;
    let guard = summon(&mut bot, 2, 3).await.id;
    // The guard's `EntityState` bits sent up to the result of the stance command `seq`.
    let stance = async |bot: &mut cs_bot::Bot, seq: u16, stance: Stance| {
        bot.companion_command(CompanionCommand {
            seq,
            companion: guard,
            command: CompanionCommandKind::Stance,
            stance: Some(stance),
            target: None,
            status: None,
        })
        .unwrap();
        let mut states = Vec::new();
        message(bot, |message| match message {
            ServerMessage::EntityState(state) if state.id == guard => {
                states.push(state.state);
                None
            }
            ServerMessage::CompanionCommandResult(reply) if reply.seq == seq => Some(reply.code),
            _ => None,
        })
        .await;
        states
    };
    let hidden = stance(&mut bot, 3, Stance::Hide).await;
    assert!(matches!(hidden[..], [bits] if bits & HIDDEN != 0), "{hidden:x?}");
    let shown = stance(&mut bot, 4, Stance::Guard).await;
    assert_eq!(shown, [hidden[0] & !HIDDEN]);
    world.end().await;
}

/// FMS-031: a following companion walks at the larger of its own speed and its owner's current
/// speed × 1.1. A familiar of speed 1 m/s, 18 m from its running owner (the profile's 4.5 m/s
/// run), takes its first WLD-053 step of 4.5 × 1.1 m/s × `npc.step_time` (1.5 s) = 7.425 m.
#[tokio::test]
async fn fms_031_a_companion_follows_at_its_owners_speed_times_1_1() {
    let _timed = Timed::start("fms_031_speed");
    let kinds = KINDS.replacen("key='hare'", "key='hare'\nspeed=1", 1);
    let world = start(&[
        ("tables/companion_kinds.toml", kinds.as_str()),
        ("profile/rules/regen.luau", NO_REGEN),
    ])
    .await;
    let keeper = owner(&world, "Keeper", GmLevel::Player, holding(vec![worn(700, 600)])).await;
    record(&world, keeper, 700, 1, "Quick", |_| ()).await;
    let (mut bot, entity, _) = world.join("Keeper", keeper).await;
    world
        .server()
        .place_character_for_test(keeper, 1, [12.0, 0.0, 12.0], 0.0)
        .await
        .unwrap();
    let pet = summon(&mut bot, 2, 1).await;
    bot.move_input(MoveInput {
        seq: 3,
        tick: u32::MAX,
        position: [12.0, 0.0, 12.2],
        heading: 0.0,
        mode: MoveMode::Run,
        speed: None,
    })
    .unwrap();
    super::super::zone_barrier(&mut bot, entity, |_| false).await;
    let from = [12.0, 0.0, 30.0];
    run(&world, Command::MoveNpc(pet.id, from)).await;
    let mut step = None;
    for _ in 0..40 {
        ticks(&world, 1).await;
        let at = npc_position(&world, pet.id).await;
        if at != from {
            step = Some(((at[0] - from[0]).powi(2) + (at[2] - from[2]).powi(2)).sqrt());
            break;
        }
    }
    let step = step.expect("the familiar took no step");
    assert!((step - 7.425).abs() < 0.01, "{step}");
    world.end().await;
}
