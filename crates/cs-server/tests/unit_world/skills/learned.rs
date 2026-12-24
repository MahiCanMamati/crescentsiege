//! Learned area skills cast by a player (specs/47 SKS-020, SKS-031, SKS-032, SKS-050): a
//! `SkillCast` shaped as the client's hotkey bar sends it, for a promoted class whose skills
//! are gated by points spent on their pages through `SkillPointSpend`, as the skill window
//! spends them.

use cs_bot::proto::{SkillPagePoints, SkillPoints, SkillPointsReason};
use cs_storage::StatValue as StoredStat;

use super::super::release::Release;
use super::*;

/// The base class and the class it is promoted to.
const BASE: u16 = 30;
const PROMOTED: u16 = 31;
const FREE_POINTS: u16 = 240;
const LEVEL: u16 = 80;

/// Six-digit skill numbers: a nova around the caster, an area at a named enemy and an area at a
/// ground point, each gated by points on its own page.
const NOVA: u32 = 731_560;
const AT_ENEMY: u32 = 731_645;
const AT_GROUND: u32 = 731_760;
/// Gated by more points than the page holds.
const UNLEARNED: u32 = 731_790;
/// Listed for the base class only.
const BASE_ONLY: u32 = 730_560;

const RULES: &str = r#"
return {
    derive_stats = function(c)
        return { hp_max = 500, mp_max = 200, attack_interval = 1, attack_reach = 2, values = {} }
    end,
}
"#;

const PAGES: &str = "
[[row]]
id=5
key='flame'
classes=[30, 31]
[[row]]
id=6
key='frost'
classes=[30, 31]
[[row]]
id=7
key='storm'
classes=[30, 31]
";

const SKILLS: &str = "
[[row]]
id=731560
name='skill.nova'
classes=[31]
page=5
required=60
aim='around_self'
affects='enemies'
cast_time=1
mp_cost=10
[[row]]
id=731645
name='skill.at_enemy'
classes=[31]
page=6
required=45
aim='target'
affects='enemies'
range=8
cast_time=1
mp_cost=10
[[row]]
id=731760
name='skill.at_ground'
classes=[31]
page=7
required=60
aim='ground'
affects='enemies'
range=8
cast_time=1
mp_cost=10
[[row]]
id=731790
name='skill.unlearned'
classes=[31]
page=7
required=81
aim='around_self'
affects='enemies'
[[row]]
id=730560
name='skill.base_only'
classes=[30]
page=5
required=60
aim='around_self'
affects='enemies'
";

/// Every area skill harms each enemy within 3 m of its centre (the aim, SKS-050).
const EFFECTS: &str = "
[[row]]
skill=731560
order=0
kind='spell'
hit_mode='always'
amount=-7
radius=3
[[row]]
skill=731645
order=0
kind='spell'
hit_mode='always'
amount=-7
radius=3
[[row]]
skill=731760
order=0
kind='spell'
hit_mode='always'
amount=-7
radius=3
[[row]]
skill=731790
order=0
kind='spell'
hit_mode='always'
amount=-7
radius=3
[[row]]
skill=730560
order=0
kind='spell'
hit_mode='always'
amount=-7
radius=3
";

/// A pack of two hostile monsters 2 m from the caster and one far away.
const SPAWNS: &str = "
format=1
start={position=[4.0, 0.0, 4.0], heading=0.0}
[[spawn]]
template=1
position=[6.0, 0.0, 4.0]
heading=0.0
[[spawn]]
template=1
position=[6.0, 0.0, 5.0]
heading=0.0
[[spawn]]
template=1
position=[30.0, 0.0, 4.0]
heading=0.0
";

fn release() -> Release {
    Content::new()
        .file("profile/rules/skills.luau", RULES)
        .file("profile/rules/regen.luau", NO_REGEN)
        .file("tables/stats.toml", "[[row]]\nid=31\nkey='free_skill_points'")
        // The names of the creation tables below (GST-110).
        .file(
            "strings/en/class.toml",
            "'class.base' = 'Base'\n'class.promoted' = 'Promoted'\n",
        )
        .file(
            "tables/classes.toml",
            &format!("[[row]]\nid={BASE}\nname='class.base'\n[[row]]\nid={PROMOTED}\nname='class.promoted'"),
        )
        .file(
            "tables/class_changes.toml",
            &format!("[[row]]\nfrom={BASE}\nto={PROMOTED}\nlevel=60\nmoney=0"),
        )
        .file("tables/skill_pages.toml", PAGES)
        .file("tables/skills.toml", SKILLS)
        .file("tables/skill_effects.toml", EFFECTS)
        .file("tables/npc_templates.toml", "[[row]]\nid=1\nnation=2\nlevel=23")
        .file(
            "tables/npc_combat.toml",
            "[[row]]\nid=1\nhp_max=100\naggression='peaceful'",
        )
        .file("zones/synthetic.cszsrv", SPAWNS)
        .build()
}

fn points(reason: SkillPointsReason, free: u16, spent: u16) -> ServerMessage {
    ServerMessage::SkillPoints(SkillPoints {
        reason,
        free,
        pages: (5..=7)
            .map(|page| SkillPagePoints { page, points: spent })
            .collect(),
    })
}

/// Cast `skill` as the hotkey bar sends it and land its area; the `(target, hp)` of each entry.
async fn hotkey_cast(
    server: &Harness,
    bot: &mut Bot,
    skill: u32,
    target: Option<EntityId>,
    point: Option<[f32; 3]>,
) -> Vec<(EntityId, i32)> {
    bot.skill_cast(request(skill, target, point)).unwrap();
    let begun = start(bot, skill).await;
    assert_eq!((begun.seq, begun.cast_time), (Some(skill as u16), 1.0));
    server.tick_zone(WORLD, 1, 20).await.unwrap();
    let shot = fire(bot, skill).await;
    assert_eq!(shot.cast, begun.cast);
    let landing = effect(bot, shot.cast).await;
    landing
        .entries
        .iter()
        .map(|entry| (entry.target, entry.hp))
        .collect()
}

/// #78: a player-sent `SkillCast` for a learned area skill damages the NPCs in its area. The
/// caster is a level 80 character of a promoted class with 80 points spent on each of three pages
/// through `SkillPointSpend`; each skill is listed for the promoted class and gated by `required`
/// points on its page (SKS-020). The requests carry what the client sends for each aim (SKS-032):
/// nothing for `around_self`, the selected enemy for `target`, the picked point for `ground`.
/// Every one of them is known and lands on the pack, not on the far monster. A skill gated above
/// the page's points, and one listed only for the base class, is refused `not_known` with the
/// request's `seq` (SKS-031 step 1, SKS-040).
#[tokio::test]
async fn sks_020_031_032_hotkey_casts_of_learned_area_skills_damage_npcs() {
    let _timed = Timed::start("sks_020_learned_area");
    let release = release();
    let mut config = Harness::config(&release.root, REALM).unwrap();
    // The harness's limits clock never refills a bucket.
    config.limits.rate_combat_burst = 400;
    config.limits.rate_other_burst = 400;
    let harness = Harness::start(config).await.unwrap();
    let store = harness.storage();
    let hash = cs_storage::password::hash(PASSWORD, &harness.server().config().login.password_hash).unwrap();
    let account = store.create_account("Adept", hash).unwrap().await.unwrap();
    let character = store
        .create_character(NewCharacter {
            account_id: account.id,
            world: WORLD,
            slot: 0,
            name: "Adept".to_owned(),
            nation: 1,
            race: 1,
            class: PROMOTED,
            appearance: vec![],
            state: CharacterState {
                zone: 1,
                position: [4.0, 0.0, 4.0],
                level: LEVEL,
                hp: 500,
                mp: 200,
                stats: vec![StoredStat {
                    id: 31,
                    value: FREE_POINTS.into(),
                }],
                ..CharacterState::default()
            },
        })
        .unwrap()
        .await
        .unwrap()
        .id;
    let (mut bot, own, entry) = join(&harness, "Adept", character).await;
    assert_eq!(
        entry.skill_state.last(),
        Some(&points(SkillPointsReason::Enter, FREE_POINTS, 0))
    );
    let pack: Vec<EntityId> = entry
        .npcs()
        .filter(|npc| npc.position[0] == 6.0)
        .map(|npc| npc.id)
        .collect();
    assert_eq!(pack.len(), 2);

    // The skill window spends 80 points on each page.
    for (page, spent) in [(5, 80), (6, 80), (7, 80)] {
        bot.skill_point_spend(page, 80).unwrap();
        let message = world_message(&mut bot, |message| match message {
            message @ ServerMessage::SkillPoints(_) => Some(message),
            _ => None,
        })
        .await;
        let ServerMessage::SkillPoints(update) = message else {
            unreachable!()
        };
        assert_eq!(update.reason, SkillPointsReason::Spend);
        assert_eq!(update.free, FREE_POINTS - spent * u16::from(page - 4));
        assert!(update.pages.contains(&SkillPagePoints { page, points: spent }));
    }

    let mut expected: Vec<(EntityId, i32)> = pack.iter().map(|&id| (id, -7)).collect();
    expected.sort_unstable();
    for (skill, target, point) in [
        (NOVA, None, None),
        (AT_ENEMY, Some(pack[0]), None),
        (AT_GROUND, None, Some([6.0, 0.0, 4.5])),
    ] {
        let mut hits = hotkey_cast(&harness, &mut bot, skill, target, point).await;
        hits.sort_unstable();
        assert_eq!(hits, expected, "skill {skill}");
        assert!(!hits.iter().any(|&(id, _)| id == own));
    }

    for skill in [UNLEARNED, BASE_ONLY] {
        bot.skill_cast(request(skill, None, None)).unwrap();
        let refusal = failed(&mut bot, SkillCode::NotKnown).await;
        assert_eq!(
            (refusal.seq, refusal.cast, refusal.skill),
            (Some(skill as u16), None, skill)
        );
    }
    harness.shutdown().await.unwrap();
}
