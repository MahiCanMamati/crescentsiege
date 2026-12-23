//! REF-020A, Q-1749: a replay placement's NPC type stands in for the template's `type` in the NPC's
//! rule view, and only that field changes.

use cs_script::Value;

use super::*;

#[tokio::test]
async fn ref_020a_a_typed_npc_view_carries_the_placement_type_and_keeps_its_template() {
    let _timed = Timed::start("ref_020a_typed_view");
    let script = "return {\n    hit_chance = function() return \"normal\" end,\n    \
                  damage = function() return {hp = 200, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0} end,\n    \
                  regen = function() return {hp = 0, mp = 0} end,\n}\n";
    let content = Content::new()
        .part("regen", "interval = 600.0\n")
        .rules(script)
        .templates(&rows(&[(1, "nation = 2\ntype = 7")]))
        .combat(&rows(&[(1, "aggression = 'peaceful'\nhp_max = 60")]))
        .zone(&spawns(&[(1, 6.0, 5.0)]));
    let mut arena = Arena::start(content, &[player("Striker", 6.0, 4.0)]).await;
    let own = arena.npcs[&1];
    let typed = arena
        .harness
        .server()
        .spawn_npc_typed_for_test(WORLD, 1, 1, [5.0, 0.0, 4.0], 0.0, true, 11)
        .await
        .unwrap();
    arena.messages(0).await;
    arena
        .apply(Command::WatchRuleInputs(vec!["experience".to_owned()]))
        .await;
    for target in [typed, own] {
        arena
            .apply(Command::Strike {
                attacker: arena.ids[0],
                target,
            })
            .await;
    }
    let Some(Reply::RuleInputs(calls)) = arena.command(Command::TakeRuleInputs).await else {
        panic!("no rule inputs")
    };
    let victims: Vec<_> = calls["experience"]
        .iter()
        .map(|call| {
            let template = call[0].field("template").unwrap();
            (
                call[0].field("id"),
                template.field("type"),
                template.field("hp_max"),
                template.field("nation"),
            )
        })
        .collect();
    let id = |entity: EntityId| Some(Value::Int(entity.into()));
    assert_eq!(
        victims,
        [
            (
                id(typed),
                Some(Value::Int(11)),
                Some(Value::Int(60)),
                Some(Value::Int(2))
            ),
            (
                id(own),
                Some(Value::Int(7)),
                Some(Value::Int(60)),
                Some(Value::Int(2))
            ),
        ]
    );
}
