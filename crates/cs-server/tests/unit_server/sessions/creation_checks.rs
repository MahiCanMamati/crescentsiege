//! CHA-002 and SES-012: what a created character stores, each stat as its own base plus the points the request
//! spent on that stat, and the requests whose stat lists the creation tables refuse.

use cs_storage::StatValue;

use super::*;

fn stored_stats(stats: &[StatValue]) -> Vec<(u16, i32)> {
    let mut stats: Vec<_> = stats.iter().map(|stat| (stat.id, stat.value)).collect();
    stats.sort_unstable();
    stats
}

/// CHA-002: the request spends 2 points on stat 1 and 1 on stat 4; the stored stats are row 1's bases
/// (5 and 8) plus exactly those points, each to its own stat.
#[tokio::test]
async fn cha_002_each_creation_stat_stores_its_base_plus_its_own_points() {
    let _timed = Timed::start("cha_002_stat_points");
    let world = World::start(creation("slots = 2\n")).await;
    world.account("Owner", GmLevel::Player).await;
    let (mut bot, _) = world.world_session("Owner").await;
    let result = bot
        .create_character(request(0, "Spender", (1, 1, 1)))
        .await
        .unwrap();
    assert_eq!(result.result, CreateCharacterReason::Ok);
    let saved = world.saved(CharId(result.summary.unwrap().id)).await;
    assert_eq!(stored_stats(&saved.stats), [(1, 7), (4, 9)]);
    world.end().await;
}

/// SES-012, GST-110: a class is creatable only with a `create_slot` and in its own nation (a null `nation` is
/// any). Classes 3 (no `create_slot`) and 4 (nation 2) both have a creation row with race 1 of nation 1, and
/// a nation 1 request for either is refused `not_allowed`; class 1 (no nation) is created.
#[tokio::test]
async fn ses_012_a_class_without_create_slot_or_of_another_nation_is_refused() {
    let _timed = Timed::start("ses_012_class_slot_nation");
    let content = creation("slots = 3\n")
        .file(
            "tables/classes.toml",
            "[[row]]\nid = 1\nname = 'class.one'\ncreate_slot = 1\nfavoured = [1]\n\
             [[row]]\nid = 2\nname = 'class.two'\ncreate_slot = 2\nfavoured = [1]\n\
             [[row]]\nid = 3\nname = 'class.three'\nfavoured = [1]\n\
             [[row]]\nid = 4\nnation = 2\nname = 'class.four'\ncreate_slot = 3\nfavoured = [1]\n",
        )
        // The names of the classes above (GST-110).
        .file(
            "strings/en/class.toml",
            "'class.one' = 'One'\n'class.two' = 'Two'\n'class.three' = 'Three'\n'class.four' = 'Four'\n",
        )
        .file(
            "tables/creation.toml",
            "[[row]]\nid = 1\nrace = 1\nclass = 1\nbase = [5, 8]\npoints = 3\nright_hand = 0\n\
             left_hand = 0\nparts = []\n\
             [[row]]\nid = 2\nrace = 2\nclass = 1\nbase = [6, 8]\npoints = 3\nright_hand = 0\n\
             left_hand = 0\nparts = []\n\
             [[row]]\nid = 3\nrace = 3\nclass = 2\nbase = [7, 8]\npoints = 3\nright_hand = 0\n\
             left_hand = 0\nparts = []\n\
             [[row]]\nid = 4\nrace = 1\nclass = 3\nbase = [5, 8]\npoints = 3\nright_hand = 0\n\
             left_hand = 0\nparts = []\n\
             [[row]]\nid = 5\nrace = 1\nclass = 4\nbase = [5, 8]\npoints = 3\nright_hand = 0\n\
             left_hand = 0\nparts = []\n",
        );
    let world = World::start(content).await;
    world.account("Owner", GmLevel::Player).await;
    let (mut bot, _) = world.world_session("Owner").await;
    for class in [3, 4] {
        assert_eq!(
            create(&mut bot, request(0, "Classy", (1, 1, class))).await,
            CreateCharacterReason::NotAllowed,
            "class {class}"
        );
    }
    assert_eq!(
        create(&mut bot, request(0, "Classy", (1, 1, 1))).await,
        CreateCharacterReason::Ok
    );
    world.end().await;
}

/// SES-012, GST-110: the nation is checked against the `nations` table even where no `races` table names one.
/// With nations 2 and 3 only and no race, class or creation tables, the default race (nation 1), class and
/// creation row exist, and a request for nation 1 is still refused `not_allowed`.
#[tokio::test]
async fn ses_012_a_nation_the_nations_table_lacks_is_refused_for_the_default_race() {
    let _timed = Timed::start("ses_012_default_race_nation");
    let content = Content::new()
        .part("characters", "slots = 2\n")
        // The names of the creation tables below (GST-110).
        .file(
            "strings/en/nation.toml",
            "'nation.two' = 'Two'\n'nation.three' = 'Three'\n",
        )
        .file(
            "tables/nations.toml",
            "[[row]]\nid = 2\nname = 'nation.two'\n[[row]]\nid = 3\nname = 'nation.three'\n",
        );
    let world = World::start(content).await;
    world.account("Owner", GmLevel::Player).await;
    let (mut bot, _) = world.world_session("Owner").await;
    let request = CreateCharacter {
        stats: Vec::new(),
        ..request(0, "Stateless", (1, 1, 1))
    };
    let result = bot.create_character(request).await.unwrap();
    assert_eq!(result.result, CreateCharacterReason::NotAllowed);
    world.end().await;
}

/// SES-012, STR-032: a character name the blocked-word filter holds is refused `name_invalid` though the name rule
/// takes it, and nothing is created.
#[tokio::test]
async fn ses_012_str_032_a_blocked_character_name_is_refused_name_invalid() {
    let _timed = Timed::start("ses_012_blocked_name");
    let content = creation("slots = 2\n").file("tables/name_filter.toml", "[[row]]\nword = \"Admin\"\n");
    let world = World::start(content).await;
    world.account("Owner", GmLevel::Player).await;
    let (mut bot, _) = world.world_session("Owner").await;
    let result = bot
        .create_character(request(0, "Admin", (1, 1, 1)))
        .await
        .unwrap();
    assert_eq!(
        (result.result, result.summary.is_none()),
        (CreateCharacterReason::NameInvalid, true)
    );
    assert_eq!(
        create(&mut bot, request(0, "Admiral", (1, 1, 1))).await,
        CreateCharacterReason::Ok
    );
    world.end().await;
}

/// SES-012, STR-031: a character name is at most 32 bytes once normalized, whatever the name rule allows. With
/// `strings.name.max_bytes` 64 and Hebrew allowed, ten U+FB1D (30 bytes on the wire) normalize under NFC to
/// U+05D9 U+05B4 each, 40 bytes, and the name is refused `name_invalid`; a 32-byte name is created.
#[tokio::test]
async fn ses_012_a_character_name_over_32_bytes_once_normalized_is_refused_name_invalid() {
    let _timed = Timed::start("ses_012_name_bytes");
    let content = creation("slots = 2\n").part(
        "strings",
        "[name]\nmax_bytes = 64\nmax_graphemes = 40\nchars = 'scripts'\nscripts = ['Latn', 'Hebr']\n",
    );
    let world = World::start(content).await;
    world.account("Owner", GmLevel::Player).await;
    let (mut bot, _) = world.world_session("Owner").await;
    let widened = "\u{FB1D}".repeat(10);
    assert_eq!(widened.len(), 30);
    assert_eq!(
        create(&mut bot, request(0, &widened, (1, 1, 1))).await,
        CreateCharacterReason::NameInvalid
    );
    assert_eq!(
        create(&mut bot, request(0, &"N".repeat(32), (1, 1, 1))).await,
        CreateCharacterReason::Ok
    );
    world.end().await;
}

/// ISV-013 (ITM-033): the starting equipment of a new character gets serials of its world, the world's id in the
/// top 16 bits and a nonzero counter below.
#[tokio::test]
async fn isv_013_starting_equipment_serials_carry_the_world_id_in_the_top_16_bits() {
    let _timed = Timed::start("isv_013_start_serials");
    let world = World::start(start_equipment("slots = 2\n", "")).await;
    world.account("Owner", GmLevel::Player).await;
    let (mut bot, _) = world.world_session("Owner").await;
    let result = bot
        .create_character(request(0, "Serialed", (1, 1, 1)))
        .await
        .unwrap();
    assert_eq!(result.result, CreateCharacterReason::Ok);
    let saved = world.saved(CharId(result.summary.unwrap().id)).await;
    assert!(!saved.inventory.is_empty());
    for slot in saved.inventory.iter() {
        let serial = slot.item.serial;
        assert_eq!(serial >> 48, u64::from(WORLD), "{serial:#x}");
        assert_ne!(serial & 0xFFFF_FFFF_FFFF, 0, "{serial:#x}");
    }
    world.end().await;
}

/// CHA-002 (Q-1334): a new character carries `characters.start_money`.
#[tokio::test]
async fn cha_002_q_1334_new_character_carries_start_money() {
    let _timed = Timed::start("cha_002_start_money");
    let world = World::start(creation("slots = 2\nstart_money = 1234\n")).await;
    world.account("Owner", GmLevel::Player).await;
    let (mut bot, _) = world.world_session("Owner").await;
    let result = bot
        .create_character(request(0, "Moneyed", (1, 1, 1)))
        .await
        .unwrap();
    assert_eq!(result.result, CreateCharacterReason::Ok);
    let saved = world.saved(CharId(result.summary.unwrap().id)).await;
    assert_eq!(saved.money, 1234);
    world.end().await;
}

/// SES-013 (CHA-001): only a character in one of the account's `characters.slots` slots is listed, so one left
/// in slot 2 when the profile has 2 slots is `not_found` for deletion and stays; one in slot 1 is deleted.
#[tokio::test]
async fn ses_013_a_character_beyond_the_slot_count_is_not_listed_for_deletion() {
    use cs_bot::proto::DeleteCharacterReason as Reason;
    let _timed = Timed::start("ses_013_slot_bound");
    let world = World::start(creation("slots = 2\n")).await;
    let account = world.account("Owner", GmLevel::Player).await;
    let outside = world
        .character(
            account,
            Seed {
                slot: 2,
                ..Seed::new("Outside")
            },
        )
        .await;
    let inside = world
        .character(
            account,
            Seed {
                slot: 1,
                ..Seed::new("Inside")
            },
        )
        .await;
    let (mut bot, _) = world.world_session("Owner").await;
    assert_eq!(
        bot.delete_character(outside.0, "Outside").await.unwrap().result,
        Reason::NotFound
    );
    assert_eq!(
        bot.delete_character(inside.0, "Inside").await.unwrap().result,
        Reason::Ok
    );
    world.end().await;
}

/// SES-012: the request spends points on exactly the creation stats: an extra stat beside the two, though it
/// spends nothing, is refused `not_allowed`.
#[tokio::test]
async fn ses_012_a_request_naming_a_stat_beyond_the_creation_stats_is_refused() {
    let _timed = Timed::start("ses_012_extra_stat");
    let world = World::start(creation("slots = 2\n")).await;
    world.account("Owner", GmLevel::Player).await;
    let (mut bot, _) = world.world_session("Owner").await;
    let mut extra = request(0, "Extra", (1, 1, 1));
    extra.stats.push(CreationStat { id: 9, points: 0 });
    assert_eq!(create(&mut bot, extra).await, CreateCharacterReason::NotAllowed);
    assert_eq!(
        create(&mut bot, request(0, "Exact", (1, 1, 1))).await,
        CreateCharacterReason::Ok
    );
    world.end().await;
}
