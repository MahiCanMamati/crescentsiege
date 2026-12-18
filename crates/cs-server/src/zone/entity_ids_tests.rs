//! SVD-012 (Q-2007): the world's entity id space.

use std::sync::Arc;

use super::{NPC_BASE, OTHER_BASE, PLAYER_IDS, Population};

#[test]
fn svd_012_start_up_copies_take_blocks_in_zone_order_whatever_order_the_zones_start_in() {
    let population = Population::new(10);
    population
        .reserve_initial_npcs(0, [(1, 3), (2, 0), (5, 2), (7, 4)])
        .unwrap();
    // Zone 7 starts first, its spawns 2 then 2 copies; zone 1's spawns 1 then 2; zone 5's 2.
    assert_eq!(population.allocate_initial_npcs(7, 2), Some(10_005..10_007));
    assert_eq!(population.allocate_initial_npcs(7, 2), Some(10_007..10_009));
    assert_eq!(population.allocate_initial_npcs(1, 1), Some(NPC_BASE..10_001));
    assert_eq!(population.allocate_initial_npcs(1, 2), Some(10_001..10_003));
    assert_eq!(population.allocate_initial_npcs(5, 2), Some(10_003..10_005));
    // Later copies (war, GM, companions) continue the index; so does a zone started again.
    assert_eq!(population.allocate_npcs(2), Some(10_009..10_011));
    assert_eq!(population.allocate_initial_npcs(1, 1), Some(10_011..10_012));
    assert_eq!(population.allocate_npcs(1), Some(10_012..10_013));
}

#[test]
fn svd_012_other_entities_count_up_above_every_id_an_npc_can_take() {
    let population = Population::new(10);
    assert_eq!(population.allocate_other(1), Some(OTHER_BASE..OTHER_BASE + 1));
    assert_eq!(population.allocate_other(2), Some(OTHER_BASE + 1..OTHER_BASE + 3));
    assert_eq!(population.allocate_npcs(1), Some(NPC_BASE..NPC_BASE + 1));
    // NPCs stop at OTHER_BASE; the others stop below EntityId::MAX.
    let room = OTHER_BASE - (NPC_BASE + 1);
    assert_eq!(population.allocate_npcs(room + 1), None);
    assert_eq!(population.allocate_npcs(room), Some(NPC_BASE + 1..OTHER_BASE));
    assert_eq!(population.allocate_npcs(1), None);
    let left = u32::MAX - (OTHER_BASE + 3);
    assert_eq!(population.allocate_other(left + 1), None);
    assert_eq!(population.allocate_other(left), Some(OTHER_BASE + 3..u32::MAX));
    assert_eq!(population.allocate_other(1), None);
}

#[test]
fn svd_012_player_ids_stay_below_the_npc_range_and_are_reused_in_rotation() {
    let population = Arc::new(Population::new(10));
    let first = population.allocate_player().unwrap();
    let second = population.allocate_player().unwrap();
    assert_eq!((first.id(), second.id()), (1, 2));
    drop(first);
    // A freed id comes back only after the others have been taken.
    let third = population.allocate_player().unwrap();
    assert_eq!(third.id(), 3);
    let mut held: Vec<_> = (4..=*PLAYER_IDS.end())
        .map(|expected| {
            let entity = population.allocate_player().unwrap();
            assert_eq!(entity.id(), expected);
            entity
        })
        .collect();
    // Wrapped: 1 is free again, 2 and 3 are held; then every id is in use.
    let again = population.allocate_player().unwrap();
    assert_eq!(again.id(), 1);
    assert!(population.allocate_player().is_none());
    drop(held.pop());
    assert_eq!(population.allocate_player().unwrap().id(), *PLAYER_IDS.end());
    assert!(PLAYER_IDS.end() < &NPC_BASE);
    drop((second, third, again));
}

#[test]
fn q_2014_indexes_a_release_gives_stay_below_the_running_index() {
    let population = Population::new(10);
    // The release gives indexes up to 151 (a spawn of 2 at 150); two zones have 3 and 1 other copies.
    population.reserve_initial_npcs(152, [(1, 3), (4, 1)]).unwrap();
    assert_eq!(population.fixed_npcs(150, 2), Some(10_150..10_152));
    assert_eq!(population.fixed_npcs(0, 1), Some(NPC_BASE..NPC_BASE + 1));
    assert_eq!(population.allocate_initial_npcs(4, 1), Some(10_155..10_156));
    assert_eq!(population.allocate_initial_npcs(1, 3), Some(10_152..10_155));
    assert_eq!(population.allocate_npcs(1), Some(10_156..10_157));
    assert_eq!(population.fixed_npcs(OTHER_BASE - NPC_BASE, 1), None);
}
