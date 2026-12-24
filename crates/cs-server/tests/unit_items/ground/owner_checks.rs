//! ISV-140's `loot_owner` rule: an answer of nil leaves the death without an owner, so no drop is rolled and no
//! bundle appears, even where the default (the killer) would have one.

use super::*;

const NIL_OWNER_RULES: &str = r#"
return {
    hit_chance = function() return "normal" end,
    carry_capacity = function() return 100000 end,
    loot_owner = function() return nil end,
}
"#;

/// ISV-140: `loot_owner` answering nil means "no owner and no drop roll": the NPC carries money and a drop
/// table, and its killer, the default owner, would get a bundle.
#[tokio::test]
async fn isv_140_a_loot_owner_rule_answering_nil_leaves_no_owner_and_no_bundle() {
    let _timed = Timed::start("nil_loot_owner");
    let world = Ground {
        rules: NIL_OWNER_RULES,
        ..Ground::new("")
    }
    .start()
    .await;
    let hunter_id = world.player(seed("Hunter", &[], 0)).await;
    let (mut hunter, hunter_entity, entry) = world.join("Hunter", hunter_id).await;
    let npc = entry.npcs().next().unwrap().id;
    kill(&world, &mut hunter, npc).await;
    world.tick_zone(WORLD, 1, 2).await.unwrap();
    zone_barrier(&mut hunter, hunter_entity, is_loot).await;
    world.end().await;
}
