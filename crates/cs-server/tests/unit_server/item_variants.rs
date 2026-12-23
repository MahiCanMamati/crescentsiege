//! ITM-002A (Q-2198): every column, record field or event operation that names an item holds an item
//! number, variant included. The server's data checks accept a number that resolves by ITM-001 though
//! no `items` row has that key, and refuse one unknown by ITM-002; quest needs, `take_item` and the
//! `item` condition compare the whole number, and rewards and `give_item` grant it. Synthetic numbers:
//! a divisor of 10, base 500 with variant set 3 (variant rows 30 to 32), base 600 with none.

use cs_bot::proto::{QuestAction, QuestCode};
use cs_server::content::check_content;
use cs_storage::QuestStatus as StoredStatus;

use super::npc_events::{Talk, talk_content};
use super::quests::{quest_world, request, result, small_content};
use super::*;

const ITEMS: &str = "[[row]]\nid=500\nname='test.item'\nweight=0\nvariant_set=3\n\
                     [[row]]\nid=600\nname='test.item'\nweight=0\n";
const VARIANTS: &str = "[[row]]\nid=30\n[[row]]\nid=31\n[[row]]\nid=32\n";
const QUESTS: &str = "[[row]]\nid=70\ntitle='test.quest'\n[[row]]\nid=71\ntitle='test.quest'\n\
                      [[row]]\nid=72\ntitle='test.quest'";

/// `content` with variants switched on and the synthetic item and variant rows.
fn with_variants(content: Content) -> Content {
    content
        .file(
            "profile/profile.toml",
            "name='synthetic'\nversion='1.0.0'\nprofile_api='3.0'\n[parts]\nvalues=['looks','quests_party','items']",
        )
        .file("profile/items.toml", "variant_divisor=10")
        .file("tables/items.toml", ITEMS)
        .file("tables/item_variants.toml", VARIANTS)
}

/// Quest 70 needs one 501 and rewards one 502, quest 71 needs two 501, quest 72 needs two 500:
/// no `items` row has key 501 or 502.
fn quest_content(events: &str, steps_extra: &str) -> Content {
    let steps = format!(
        "[[row]]\nquest=70\nstep=1\nvariant=0\nneeds=[{{kind='item',item=501,count=1,consume=true}}]\n\
         rewards=[{{kind='item',item=502,count=1}}]\n\
         [[row]]\nquest=71\nstep=1\nvariant=0\nneeds=[{{kind='item',item=501,count=2}}]\n\
         [[row]]\nquest=72\nstep=1\nvariant=0\nneeds=[{{kind='item',item=500,count=2}}]\n{steps_extra}"
    );
    with_variants(small_content(events, "", QUESTS, &steps))
}

/// The check-content problems of `content` that name an item number, or the refusal to read it, as
/// one text. The talk fixture's other problems (its NPC looks) are not this test's.
fn check(content: &Content) -> String {
    let release = content.build();
    let config = Harness::config(&release.root, REALM).unwrap().content;
    match check_content(&config) {
        Ok(report) => report
            .problems
            .iter()
            .map(ToString::to_string)
            .filter(|problem| problem.contains("Item(") || problem.contains("item number"))
            .collect::<Vec<_>>()
            .join("\n"),
        Err(error) => error.to_string(),
    }
}

/// ITM-002A (Q-2198): `check-content` accepts variant numbers with no exact `items` row in quest
/// needs and rewards, event `give_item`/`take_item` and `item` conditions, shop rows and drop rows,
/// and still refuses each number unknown by ITM-002 (a missing variant row, a variant of a base with
/// no variant set).
#[test]
fn itm_002a_q2198_check_content_accepts_variant_numbers_and_refuses_unknown_ones() {
    let _timed = Timed::start("itm_002a_check_content");
    let content = |item: u32, quest_item: u32| {
        let events = format!(
            "[[event]]\nid=100\nwhen=[{{op='item',item={item}}}]\ndo=[{{op='give_item',item={item}}}]\n\
             [[event]]\nid=101\ndo=[{{op='take_item',item=502}}]\n"
        );
        let step = format!(
            "[[row]]\nquest=71\nstep=2\nvariant=0\nrewards=[{{kind='item',item={quest_item},count=1}}]"
        );
        quest_content(&events, &step)
            .file(
                "tables/shop_items.toml",
                &format!("[[row]]\nshop=1\nitem={item}\npage=0\nplace=0\nprice=1"),
            )
            .file("tables/drop_tables.toml", "[[row]]\nid=1")
            .file(
                "tables/drop_entries.toml",
                &format!("[[row]]\ntable=1\nindex=0\nkind='item'\nvalue={item}\nchance=1"),
            )
    };
    let accepted = check(&content(501, 502));
    assert!(accepted.is_empty(), "{accepted}");
    for unknown in [503, 601] {
        let refused = check(&content(unknown, 502));
        for expected in [
            format!("missing Item({unknown})"),
            format!("tables/shop_items.cstbl: row key (1, 0, 0), column item: unknown item number {unknown}"),
            format!("column value: unknown item number {unknown}"),
        ] {
            assert!(
                refused.contains(&expected),
                "{unknown}: {expected} not in\n{refused}"
            );
        }
        let refused = check(&content(501, unknown));
        assert!(
            refused.contains(&format!("rewards[0].item: unknown item number {unknown}")),
            "{unknown}: {refused}"
        );
    }
}

/// ITM-002A (Q-2198): a quest need for variant 501 is met by 501 alone, not by its base 500, and a
/// need for base 500 is not met by a variant; the hand-in takes the 501 and the reward grants the
/// variant 502 under its whole number.
#[tokio::test]
async fn itm_002a_q2198_a_variant_need_is_met_only_by_that_variant_and_the_reward_grants_it() {
    let _timed = Timed::start("itm_002a_quest");
    let world = quest_world(quest_content("", "")).await;
    let id = world
        .player(Seed::new("VariantSage").at(4.0, 4.0).items(vec![
            instance(1, 0, (1 << 48) + 900, 500, 1),
            instance(1, 1, (1 << 48) + 901, 501, 1),
        ]))
        .await;
    let (mut bot, _, _) = world.join("VariantSage", id).await;
    for (seq, quest) in [(1, 71), (2, 72), (3, 70)] {
        request(&bot, seq, quest, QuestAction::Start, None, None);
        result(&mut bot, Some(seq), QuestCode::Ok).await;
    }
    // Two 501 needed, one 501 and one 500 held: the base does not count for the variant, so the
    // quest never became ready.
    request(&bot, 4, 71, QuestAction::Complete, None, None);
    result(&mut bot, Some(4), QuestCode::WrongState).await;
    request(&bot, 5, 70, QuestAction::Complete, None, None);
    result(&mut bot, Some(5), QuestCode::Ok).await;
    // Two 500 needed, one 500 and one 502 held: the variant does not count for the base.
    request(&bot, 6, 72, QuestAction::Complete, None, None);
    result(&mut bot, Some(6), QuestCode::WrongState).await;
    let saved = world.saved(id).await;
    assert_eq!(saved.events.quests[&70].status, StoredStatus::Done);
    let mut held: Vec<_> = saved
        .inventory
        .iter()
        .map(|slot| (slot.item.item, slot.item.count))
        .collect();
    held.sort_unstable();
    assert_eq!(held, [(500, 1), (502, 1)]);
    world.end().await;
}

/// ITM-002A (Q-2198): NQS-021's `item` condition and NQS-022's `take_item` compare the whole item
/// number, and `give_item` grants a variant under its whole number, with no `items` row of that key.
#[tokio::test]
async fn itm_002a_q2198_event_item_operations_use_the_whole_variant_number() {
    let _timed = Timed::start("itm_002a_events");
    let events = "[[event]]\nid=100\nwhen=[{op='item',item=500}]\ndo=[{op='set_var',name='base',value=1}]\n\
                  [[event]]\nid=101\nwhen=[{op='item',item=501}]\ndo=[{op='set_var',name='variant',value=1}]\n\
                  [[event]]\nid=102\ndo=[{op='give_item',item=502}]\n\
                  [[event]]\nid=103\ndo=[{op='take_item',item=500}]\n\
                  [[event]]\nid=104\ndo=[{op='take_item',item=501}]\n";
    let content = with_variants(talk_content(events, "return {}", "[dialogue]\nmax_runs=100", "")).file(
        "tables/shop_items.toml",
        "[[row]]\nshop=1\nitem=501\npage=0\nplace=0\nprice=1",
    );
    let world = Talk::world(content).await;
    let sage = world
        .player(
            Seed::new("VariantSage")
                .at(4.0, 4.0)
                .gm(GmLevel::GameMaster)
                .items(vec![instance(1, 0, (1 << 48) + 900, 501, 1)]),
        )
        .await;
    let mut talk = Talk::enter(world, "VariantSage", sage).await;
    for event in [100, 101, 102, 103] {
        talk.gm(&format!("event {event}")).await;
    }
    let state = talk.stored().await;
    let var = |name: &str| state.events.vars.get(name).copied();
    // A held 501 meets `item` 501, not `item` 500.
    assert_eq!((var("base"), var("variant")), (None, Some(1)));
    let held = |state: &CharacterState| {
        let mut held: Vec<_> = state.inventory.iter().map(|slot| slot.item.item).collect();
        held.sort_unstable();
        held
    };
    // `give_item` 502 grants 502; `take_item` 500 takes neither 501 nor 502.
    assert_eq!(held(&state), [501, 502]);
    talk.gm("event 104").await;
    assert_eq!(held(&talk.stored().await), [502]);
    talk.end().await;
}
