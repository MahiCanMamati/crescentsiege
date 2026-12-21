//! Q-2074's server half of the event verbs (specs/48 NQS-021, NQS-022): the `free_places` condition,
//! the `reset` action and `session.` variables, run by a game master's `event <id>` on the running
//! server (as `npc_events.rs` does), with synthetic content; and Q-2075's changes to them: `free_places`
//! counts `bag` areas only, `random` swaps reversed ends, and the GM `var` command honours `session.`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use cs_bot::proto::{SkillPointsReason, StatResetCode};
use cs_storage::StatValue;

use super::npc_events::{Talk, talk_content};
use super::*;

/// A GM run's reply text; the run itself must not be refused.
async fn run(talk: &mut Talk, event: u32) -> (String, Vec<ServerMessage>) {
    let (result, before) = talk.gm(&format!("event {event}")).await;
    assert!(result.ok, "event {event}: {result:?}");
    (result.text, before)
}

fn var(state: &CharacterState, name: &str) -> Option<i64> {
    state.events.vars.get(name).copied()
}

/// No `session.` name reaches the stored variables.
fn no_session_vars(state: &CharacterState) {
    assert!(
        !state.events.vars.keys().any(|name| name.starts_with("session.")),
        "{:?}",
        state.events.vars
    );
}

/// `free_places` cases on 3 empty places, each setting `c<index>` when it holds.
const FREE_PLACE_CASES: &[(&str, bool)] = &[
    ("min=3,max=3", true),
    ("min=3", true),
    ("max=3", true),
    ("min=4", false),
    ("max=2", false),
    ("min=4,not=true", true),
    ("", true),
];

/// NQS-021 `free_places` (Q-2074, Q-2075): min ≤ the empty places of the areas of kind `bag` only
/// (not `extra`) ≤ max, each bound included, absent bounds unbounded; the places an earlier action
/// of the same run filled count as filled.
#[tokio::test]
async fn nqs_021_q2074_free_places_counts_empty_bag_places_at_min_and_max() {
    let _timed = Timed::start("nqs_021_free_places");
    let mut events = String::new();
    for (index, (bounds, _)) in FREE_PLACE_CASES.iter().enumerate() {
        let bounds = if bounds.is_empty() {
            String::new()
        } else {
            format!(",{bounds}")
        };
        writeln!(
            events,
            "[[event]]\nid={}\nwhen=[{{op='free_places'{bounds}}}]\ndo=[{{op='set_var',name='c{index}',value=1}}]",
            100 + index
        )
        .unwrap();
    }
    // One more item fills one more place; the same run then sees 2 empty places.
    events.push_str(
        "[[event]]\nid=90\ndo=[{op='give_item',item=502},{op='run',event=91}]\n\
         [[event]]\nid=91\nwhen=[{op='free_places',min=2,max=2}]\ndo=[{op='set_var',name='staged',value=1}]\n\
         [[event]]\nid=92\nwhen=[{op='free_places',min=3}]\ndo=[{op='set_var',name='after',value=1}]\n\
         [[event]]\nid=93\nwhen=[{op='free_places',min=2,max=2}]\ndo=[{op='set_var',name='after',value=2}]\n\
         [[event]]\nid=94\ndo=[{op='give_item',item=502},{op='give_item',item=502},{op='run',event=95}]\n\
         [[event]]\nid=95\nwhen=[{op='free_places',max=0}]\ndo=[{op='set_var',name='full',value=1}]\n",
    );
    // A bag of 4 places and an extra area of 2 (always present); neither storage nor the extra
    // area counts (Q-2075).
    let areas = "[[row]]\nid=0\nkey='equipment'\nkind='worn'\n\
                 [[row]]\nid=1\nkey='bag'\nkind='bag'\nsize=4\n\
                 [[row]]\nid=2\nkey='vault'\nkind='storage'\nsize=4\npages=1\n\
                 [[row]]\nid=6\nkey='cellar'\nkind='extra'\nsize=2\n";
    let content = talk_content(&events, "return {}", "[dialogue]\nmax_runs=100", "")
        .file(
            "tables/items.toml",
            "[[row]]\nid=501\nname='test.item'\nweight=0\nstack_max=99\n\
             [[row]]\nid=502\nname='test.item'\nweight=0",
        )
        .file("tables/inventory_areas.toml", areas);
    let world = Talk::world(content).await;
    // One place filled in the bag and one in the extra area: 3 empty bag places; the extra area's
    // empty place does not count.
    let sage = world
        .player(
            Seed::new("StorySage")
                .at(4.0, 4.0)
                .gm(GmLevel::GameMaster)
                .items(vec![
                    instance(1, 0, (1 << 48) + 900, 502, 1),
                    instance(6, 0, (1 << 48) + 901, 501, 5),
                ]),
        )
        .await;
    let mut talk = Talk::enter(world, "StorySage", sage).await;
    for index in 0..FREE_PLACE_CASES.len() {
        assert_eq!(run(&mut talk, 100 + index as u32).await.0, "event completed");
    }
    let state = talk.stored().await;
    let wrong: Vec<_> = FREE_PLACE_CASES
        .iter()
        .enumerate()
        .filter(|(index, (_, expected))| var(&state, &format!("c{index}")).is_some() != *expected)
        .map(|(_, (case, expected))| format!("free_places {{{case}}} should be {expected}"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");

    run(&mut talk, 90).await;
    run(&mut talk, 92).await;
    run(&mut talk, 93).await;
    let state = talk.stored().await;
    assert_eq!((var(&state, "staged"), var(&state, "after")), (Some(1), Some(2)));

    // The bag fills up: no empty place counts though the extra area still has one.
    run(&mut talk, 94).await;
    let state = talk.stored().await;
    assert_eq!(var(&state, "full"), Some(1));
    let held = |area: u8| {
        state
            .inventory
            .iter()
            .filter(|slot| slot.place.area == area)
            .count()
    };
    assert_eq!((held(1), held(6)), (4, 1), "the extra area keeps its empty place");
    talk.end().await;
}

/// NQS-021 `random` (Q-2075): `rng.rand(from, to) < lt` with WLD-110's `rand`, so reversed ends are
/// swapped instead of reading false: from 3 to 1 draws each of 1, 2 and 3, and `lt` decides as it
/// does for 1 to 3; reversed negative ends too.
#[tokio::test]
async fn nqs_021_q2075_random_swaps_reversed_ends() {
    let _timed = Timed::start("nqs_021_random");
    // (condition, flag, runs): each run of the case adds 1 to its flag when the condition holds.
    let cases: &[(&str, &str, usize)] = &[
        ("from=3,to=1,lt=4", "all", 1),
        ("from=3,to=1,lt=1", "none", 1),
        ("from=-2,to=-5,lt=-1", "negative", 1),
        ("from=-2,to=-5,lt=-5", "below", 1),
        ("from=3,to=1,lt=2", "low", 24),
        ("from=3,to=1,lt=3", "not_top", 24),
    ];
    let mut events = String::new();
    let mut runs = Vec::new();
    for (index, (bounds, flag, count)) in cases.iter().enumerate() {
        writeln!(
            events,
            "[[event]]\nid={}\nwhen=[{{op='random',{bounds}}}]\ndo=[{{op='set_var',name='{flag}',add=1}}]",
            200 + index
        )
        .unwrap();
        runs.extend(std::iter::repeat_n(
            format!("{{op='run',event={}}}", 200 + index),
            *count,
        ));
    }
    writeln!(events, "[[event]]\nid=199\ndo=[{}]", runs.join(",")).unwrap();
    let mut talk = Talk::start_as(talk_content(&events, "return {}", "", ""), GmLevel::GameMaster).await;
    assert_eq!(run(&mut talk, 199).await.0, "event completed");
    let state = talk.stored().await;
    let flags: Vec<_> = ["all", "none", "negative", "below"]
        .into_iter()
        .map(|flag| var(&state, flag))
        .collect();
    assert_eq!(flags, [Some(1), None, Some(1), None]);
    // 1 is drawn (some `lt=2` holds) and so are 2 or 3 (not all hold); 3 is drawn (not every `lt=3`
    // holds) and so is 1 or 2.
    let (low, not_top) = (
        var(&state, "low").unwrap_or(0),
        var(&state, "not_top").unwrap_or(0),
    );
    assert!((1..24).contains(&low), "low {low}");
    assert!((1..24).contains(&not_top), "not_top {not_top}");
    talk.end().await;
}

const RESETS: &str = "
[[event]]
id=60
do=[{op='reset',kind='skills',on_fail=69},{op='set_var',name='skills',add=1},{op='run',event=64}]
[[event]]
id=61
do=[{op='reset',kind='stats',on_fail=69},{op='set_var',name='stats',add=1},{op='run',event=65}]
[[event]]
id=62
do=[{op='give_money',amount=7}]
[[event]]
id=63
do=[{op='take_money',amount=7}]
[[event]]
id=64
when=[{op='skill_points',page=1,max=0},{op='stat',stat='free_skill_points',min=9,max=9}]
do=[{op='set_var',name='seen_skills',add=1}]
[[event]]
id=65
when=[{op='stat',stat='power',min=21,max=21},{op='stat',stat='free_stat_points',min=9,max=9}]
do=[{op='set_var',name='seen_stats',add=1}]
[[event]]
id=69
do=[{op='set_var',name='refused',add=1}]
";

/// Both point pools, two base stats and two skill pages; the price rules ask 500, which a reset by
/// an event ignores, and money 7 makes both resets' checks refuse.
const RESET_RULES: &str = "
return {
  skill_reset_price = function() return 500 end,
  skill_reset_allowed = function(c)
    if c.money == 7 then return 'not_allowed' end
    return 'ok'
  end,
  stat_reset_price = function() return 500 end,
  stat_reset_check = function(c)
    if c.money == 7 then return 'class' end
    if c.money < 500 then return 'not_enough_money' end
    return 'ok'
  end,
  stat_reset = function(c)
    return { base_stats = { power = 20 + c.level, grace = 15 }, free_points = 9 }
  end,
}
";

/// The pools (30 stat, 31 skill), `power` 40 and `grace` 41: 2 free skill points and 7 on page 1.
async fn reset_character(world: &World) -> CharId {
    let account = world.account("StorySage", GmLevel::GameMaster).await;
    world
        .storage()
        .create_character(NewCharacter {
            account_id: account,
            world: WORLD,
            slot: 0,
            name: "StorySage".to_owned(),
            nation: 1,
            race: 1,
            class: 1,
            appearance: vec![],
            state: CharacterState {
                zone: 1,
                position: [4.0, 0.0, 4.0],
                hp: 100,
                mp: 50,
                stats: vec![
                    StatValue { id: 30, value: 0 },
                    StatValue { id: 31, value: 2 },
                    StatValue { id: 40, value: 30 },
                    StatValue { id: 41, value: 20 },
                ],
                skill_points: BTreeMap::from([(1, 7), (2, 0)]),
                ..CharacterState::default()
            },
        })
        .unwrap()
        .await
        .unwrap()
        .id
}

fn stat_value(state: &CharacterState, id: u16) -> Option<i32> {
    state
        .stats
        .iter()
        .find(|stat| stat.id == id)
        .map(|stat| stat.value)
}

/// NQS-022 `reset` (Q-2074): `skills` is SKS-023's reset at price 0 with no NPC (every page 0, the
/// pool `skill_points_total`, by default pool plus pages), `stats` NQS-091's (the base stats and free
/// points of `stat_reset`, `StatResetResult { ok, price 0 }`), as the `skillreset` and `statreset`
/// GM commands: money is untouched whatever the price rules say, the change is saved with the run and
/// logged at price 0 (ISV-110 `skill` and `fee`), and later conditions of the run see it. The
/// action fails (its `on_fail` runs) with their refusals: `skill_reset_allowed`'s `not_allowed`, no
/// points on any page (`nothing`), `stat_reset_check`'s codes other than `not_enough_money`.
#[tokio::test]
async fn nqs_022_q2074_reset_skills_and_stats_at_price_zero_with_their_refusals() {
    let _timed = Timed::start("nqs_022_reset");
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let content = talk_content(RESETS, RESET_RULES, "", "")
        .file(
            "tables/stats.toml",
            "[[row]]\nid = 30\nkey = 'free_stat_points'\n[[row]]\nid = 31\nkey = 'free_skill_points'\n\
             [[row]]\nid = 40\nkey = 'power'\n[[row]]\nid = 41\nkey = 'grace'\n",
        )
        .file(
            "tables/skill_pages.toml",
            "[[row]]\nid=1\nkey='practice'\n[[row]]\nid=2\nkey='craft'",
        );
    let world = World::start_on_file(
        content,
        |config| config.worlds[0].simulation_seed = Some(10_002),
        &db,
    )
    .await;
    let sage = reset_character(&world).await;
    let mut talk = Talk::enter(world, "StorySage", sage).await;
    let logged = || -> Vec<(String, i64)> {
        let sql = rusqlite::Connection::open(&db).unwrap();
        sql.prepare("SELECT kind, money FROM item_log WHERE kind IN ('skill', 'fee') ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };

    // Refusals: the rules' `not_allowed` and `class`. Nothing changes.
    run(&mut talk, 62).await;
    assert_eq!(run(&mut talk, 60).await.0, "event stopped");
    let (_, seen) = run(&mut talk, 61).await;
    assert!(
        !seen.iter().any(|message| matches!(
            message,
            ServerMessage::StatResetResult(_) | ServerMessage::SkillPoints(_)
        )),
        "{seen:?}"
    );
    let state = talk.stored().await;
    assert_eq!(var(&state, "refused"), Some(2));
    assert_eq!((var(&state, "skills"), var(&state, "stats")), (None, None));
    assert_eq!(state.skill_points.get(&1), Some(&7));
    assert_eq!(
        (stat_value(&state, 31), stat_value(&state, 40)),
        (Some(2), Some(30))
    );
    run(&mut talk, 63).await;

    // Skills: page 1's 7 points return to the pool of 2; the price rule's 500 is not taken.
    let (_, seen) = run(&mut talk, 60).await;
    assert!(
        seen.iter().any(|message| matches!(message,
            ServerMessage::SkillPoints(points) if points.free == 9
                && points.pages.iter().all(|page| page.points == 0)
                && points.reason != SkillPointsReason::Refused)),
        "{seen:?}"
    );
    let state = talk.stored().await;
    assert!(
        state.skill_points.values().all(|&points| points == 0),
        "{state:?}"
    );
    assert_eq!(stat_value(&state, 31), Some(9));
    assert_eq!(state.money, 0);
    assert_eq!(
        (var(&state, "skills"), var(&state, "seen_skills")),
        (Some(1), Some(1))
    );
    // No page holds points now: `nothing`.
    assert_eq!(run(&mut talk, 60).await.0, "event stopped");
    assert_eq!(var(&talk.stored().await, "refused"), Some(3));

    // Stats: `stat_reset`'s answer (level 1: power 21, grace 15, 9 free points).
    let (_, seen) = run(&mut talk, 61).await;
    let result = seen
        .iter()
        .find_map(|message| match message {
            ServerMessage::StatResetResult(result) => Some(result),
            _ => None,
        })
        .expect("no StatResetResult");
    assert_eq!(
        (result.query, result.code, result.price, result.free_points),
        (false, StatResetCode::Ok, 0, 9)
    );
    let stats_at = seen
        .iter()
        .rposition(|message| matches!(message, ServerMessage::SelfStats(_)))
        .expect("no SelfStats");
    let result_at = seen
        .iter()
        .position(|message| matches!(message, ServerMessage::StatResetResult(_)))
        .unwrap();
    assert!(stats_at < result_at, "SelfStats then StatResetResult: {seen:?}");
    let state = talk.stored().await;
    assert_eq!(
        (
            stat_value(&state, 40),
            stat_value(&state, 41),
            stat_value(&state, 30)
        ),
        (Some(21), Some(15), Some(9))
    );
    assert_eq!(state.money, 0);
    assert_eq!(
        (var(&state, "stats"), var(&state, "seen_stats")),
        (Some(1), Some(1))
    );
    // Each reset is logged once, at price 0, in its run's commit.
    assert_eq!(logged(), [("skill".to_owned(), 0), ("fee".to_owned(), 0)]);
    talk.end().await;
}

const SESSIONS: &str = "
[[event]]
id=80
do=[{op='set_var',name='session.dice',value=4}]
[[event]]
id=81
do=[{op='set_var',name='session.dice',add=1},{op='set_var',name='kept',add=1},{op='run',event=82}]
[[event]]
id=82
when=[{op='var',name='session.dice',min=5,max=5}]
do=[{op='set_var',name='seen',add=1}]
[[event]]
id=83
when=[{op='var',name='session.dice',min=0,max=0}]
do=[{op='set_var',name='unset',add=1}]
[[event]]
id=84
do=[{op='teleport',zone=2,position=[4.0,0.0,4.0]}]
[[event]]
id=85
when=[{op='rule',name='session_seen',args=[5]}]
do=[{op='set_var',name='ruled',add=1}]
[[event]]
id=86
when=[{op='var',name='dice',min=0,max=0}]
do=[{op='set_var',name='plain',add=1}]
";

/// NQS-021 `var` and NQS-022 `set_var` (Q-2074): a name beginning `session.` is a session variable.
/// An unset one reads 0; a run sees its own writes; a rule's character `vars` shows it; it is never
/// written to storage (alone or beside stored variables) and does not touch the stored name without
/// the prefix; it survives a zone change; entering the world again starts without it.
#[tokio::test]
async fn nqs_021_022_q2074_session_variables_live_in_the_session_only() {
    let _timed = Timed::start("nqs_021_session_vars");
    let rules = "return {
      session_seen = function(c, n, a) return c.vars['session.dice'] == a[1] end,
    }";
    let content = talk_content(SESSIONS, rules, "", "");
    let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
    // Unset reads 0.
    run(&mut talk, 83).await;
    assert_eq!(var(&talk.stored().await, "unset"), Some(1));

    // A run that only sets a session variable writes nothing; one beside a stored variable writes
    // only that one, and its own later condition sees 4 + 1.
    run(&mut talk, 80).await;
    run(&mut talk, 81).await;
    run(&mut talk, 83).await;
    run(&mut talk, 85).await;
    run(&mut talk, 86).await;
    let state = talk.stored().await;
    no_session_vars(&state);
    assert_eq!(
        (
            var(&state, "kept"),
            var(&state, "seen"),
            var(&state, "unset"),
            var(&state, "ruled"),
            var(&state, "plain")
        ),
        (Some(1), Some(1), Some(1), Some(1), Some(1))
    );

    // A zone change keeps it.
    run(&mut talk, 84).await;
    let zone = talk
        .receive(|message| match message {
            ServerMessage::ZoneChange(change) => Some(change.zone),
            _ => None,
        })
        .await;
    assert_eq!(zone, 2);
    talk.bot.zone_ready(2).await.unwrap();
    run(&mut talk, 82).await;
    let state = talk.stored().await;
    no_session_vars(&state);
    assert_eq!(var(&state, "seen"), Some(2));

    // Entering the world again starts without it.
    let mut left = talk.bot.return_to_character_select().await.unwrap();
    while let cs_bot::LeaveAnswer::Countdown(_) = left {
        left = talk.bot.leave_answer().await.unwrap();
    }
    assert!(matches!(left, cs_bot::LeaveAnswer::CharacterList(_)), "{left:?}");
    let enter = talk.bot.select_character(talk.character.0).await.unwrap();
    talk.bot.zone_ready(enter.zone).await.unwrap();
    run(&mut talk, 82).await;
    run(&mut talk, 83).await;
    let state = talk.stored().await;
    no_session_vars(&state);
    assert_eq!((var(&state, "seen"), var(&state, "unset")), (Some(2), Some(2)));
    talk.end().await;
}

/// A GM line's reply; `ok` must be as given.
async fn gm(talk: &mut Talk, line: &str, ok: bool) -> String {
    let (result, _) = talk.gm(line).await;
    assert_eq!(result.ok, ok, "{line}: {result:?}");
    result.text
}

/// GM-002 `var` with a `session.` name (specs/48 NQS-021; Q-2075) means what it means to the `var`
/// condition: it reads and writes the character's session variable, never storage (nor the stored name
/// without the prefix); a later run's `var` condition sees the GM's value and the GM sees a run's; an
/// invalid name is refused; a character that is not online answers `ok = false` (GM-002); entering the
/// world again starts without it.
#[tokio::test]
async fn nqs_021_gm_002_q2075_gm_var_with_a_session_name_sets_the_session_variable() {
    let _timed = Timed::start("nqs_021_gm_session_var");
    let content = talk_content(SESSIONS, "return {}", "", "");
    let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
    assert_eq!(gm(&mut talk, "var session.dice", true).await, "session.dice = 0");
    assert_eq!(
        gm(&mut talk, "var session.dice 5", true).await,
        "session.dice = 5"
    );
    assert_eq!(gm(&mut talk, "var session.dice", true).await, "session.dice = 5");
    assert_eq!(gm(&mut talk, "var dice", true).await, "dice = 0");
    gm(&mut talk, "var session.Dice 5", false).await;
    gm(&mut talk, "var session.dice 5 Nobody", false).await;
    let state = talk.stored().await;
    no_session_vars(&state);
    assert_eq!(var(&state, "dice"), None);

    // A later run's condition sees 5; a run's `add` is then seen by the GM.
    run(&mut talk, 82).await;
    assert_eq!(var(&talk.stored().await, "seen"), Some(1));
    run(&mut talk, 81).await;
    assert_eq!(gm(&mut talk, "var session.dice", true).await, "session.dice = 6");
    assert_eq!(
        gm(&mut talk, "var session.dice 0 StorySage", true).await,
        "session.dice = 0"
    );
    run(&mut talk, 83).await;
    let state = talk.stored().await;
    no_session_vars(&state);
    assert_eq!((var(&state, "seen"), var(&state, "unset")), (Some(1), Some(1)));

    // Entering the world again starts without it.
    gm(&mut talk, "var session.dice 5", true).await;
    let mut left = talk.bot.return_to_character_select().await.unwrap();
    while let cs_bot::LeaveAnswer::Countdown(_) = left {
        left = talk.bot.leave_answer().await.unwrap();
    }
    assert!(matches!(left, cs_bot::LeaveAnswer::CharacterList(_)), "{left:?}");
    let enter = talk.bot.select_character(talk.character.0).await.unwrap();
    talk.bot.zone_ready(enter.zone).await.unwrap();
    assert_eq!(gm(&mut talk, "var session.dice", true).await, "session.dice = 0");
    run(&mut talk, 82).await;
    let state = talk.stored().await;
    no_session_vars(&state);
    assert_eq!(var(&state, "seen"), Some(1));
    talk.end().await;
}

/// `fits { items }` cases (Q-2079) for a bag of 3 places holding a stack of 5 of item 501 (stacks to 99); 502 does
/// not stack. Each place taken by one entry is not free for the next, and an existing stack is counted.
const FITS_CASES: &[(&str, bool)] = &[
    ("item=502,count=2", true),
    ("item=502,count=3", false),
    ("items=[{item=502,count=1},{item=502,count=1}]", true),
    (
        "items=[{item=502,count=1},{item=502,count=1},{item=502,count=1}]",
        false,
    ),
    (
        "items=[{item=501,count=94},{item=502,count=1},{item=502,count=1}]",
        true,
    ),
    (
        "items=[{item=501,count=95},{item=502,count=1},{item=502,count=1}]",
        false,
    ),
    ("items=[{item=502,count=2},{item=501,count=10}]", true),
];

/// specs/48 NQS-021 `fits` (Q-2079): `items` are checked together by the free-place rule, existing stacks counted
/// and each place used once; a lone `item` keeps its meaning.
#[tokio::test]
async fn nqs_021_q2079_fits_checks_items_together() {
    let _timed = Timed::start("nqs_021_fits_items");
    let mut events = String::new();
    for (index, (fields, _)) in FITS_CASES.iter().enumerate() {
        writeln!(
            events,
            "[[event]]\nid={}\nwhen=[{{op='fits',{fields}}}]\ndo=[{{op='set_var',name='f{index}',value=1}}]",
            300 + index
        )
        .unwrap();
    }
    let areas = "[[row]]\nid=0\nkey='equipment'\nkind='worn'\n\
                 [[row]]\nid=1\nkey='bag'\nkind='bag'\nsize=3\n";
    let content = talk_content(&events, "return {}", "[dialogue]\nmax_runs=100", "")
        .file(
            "tables/items.toml",
            "[[row]]\nid=501\nname='test.item'\nweight=0\nstack_max=99\n\
             [[row]]\nid=502\nname='test.item'\nweight=0",
        )
        .file("tables/inventory_areas.toml", areas);
    let world = Talk::world(content).await;
    let sage = world
        .player(
            Seed::new("StorySage")
                .at(4.0, 4.0)
                .gm(GmLevel::GameMaster)
                .items(vec![instance(1, 0, (1 << 48) + 900, 501, 5)]),
        )
        .await;
    let mut talk = Talk::enter(world, "StorySage", sage).await;
    for index in 0..FITS_CASES.len() {
        assert_eq!(run(&mut talk, 300 + index as u32).await.0, "event completed");
    }
    let state = talk.stored().await;
    let wrong: Vec<_> = FITS_CASES
        .iter()
        .enumerate()
        .filter(|(index, (_, expected))| var(&state, &format!("f{index}")).is_some() != *expected)
        .map(|(_, (case, expected))| format!("fits {{{case}}} should be {expected}"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
    talk.end().await;
}
