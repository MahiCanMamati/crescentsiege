//! TST-041's damage probe takes only the characters creation allows: each (nation, race, class) whose creation
//! row exists and whose nation is the race's own. Race 1 is of nation 1, so no nation 2 character is probed.

use super::*;

fn nation_fixture(monster_nation: u8) -> content::ContentCheckReport {
    let (allowed, grade, damage, modifiers, target, options) =
        (true, "'normal'", "hp", SPEED, "self", ProbeOptions::default());
    let rules = options
        .rules
        .replace("ALLOWED", if allowed { "true" } else { "false" })
        .replace("GRADE", grade)
        .replace("DAMAGE", damage);
    let modifiers = modifiers
        .iter()
        .map(|key| format!("{{value = {key:?}, add = 0, percent = 130}}"))
        .collect::<Vec<_>>()
        .join(", ");
    let effect = format!(
        "
[[row]]
skill = 81
order = 0
kind = 'status'
affects = {target:?}
status = 2
duration = 10
mods = [{modifiers}]
"
    );
    let templates = format!(
        "[[row]]\nid = 71\nkind = 'monster'\nlook = 0\nnation = {monster_nation}\nlevel = {}\n[[row]]\nid = 72\nkind = 'monster'\nlook = 0\nnation = {monster_nation}",
        options.monster_level
    );
    let skill = format!(
        "[[row]]\nid = 81\nname = 'skill.speed'\naim = 'self'\naffects = {:?}\ncaster = {:?}",
        options.skill_affects, options.caster
    );
    let status = format!(
        "[[row]]\nid = 2\nkey = 'speed'\nnpc_effect = {}",
        options.npc_effect
    );
    let release = build_synthetic_release(ReleaseOverrides {
        extra_files: BTreeMap::from([
            (
                "profile/profile.toml",
                "name = 'synthetic'\nversion = '1.0.0'\nprofile_api = '3.0'\n[parts]\nvalues = ['looks', 'level', 'check']",
            ),
            ("profile/level.toml", "max = 4"),
            ("profile/check.toml", options.damage_level_max),
            ("profile/rules/playability.luau", rules.as_str()),
            (
                "tables/looks.toml",
                "[[row]]\nid = 0\ncharacter = 'characters/hero/hero.cschr'",
            ),
            ("tables/npc_templates.toml", templates.as_str()),
            (
                "tables/npc_combat.toml",
                "[[row]]\nid = 71\n[[row]]\nid = 72\ncast_skill = 81",
            ),
            (
                "tables/nations.toml",
                "[[row]]\nid = 1\nname = 'nation.one'\n[[row]]\nid = 2\nname = 'nation.two'",
            ),
            (
                "tables/races.toml",
                "[[row]]\nid = 1\nnation = 1\nname = 'race.one'\ndefault_class = 1\nlooks = 0",
            ),
            (
                "tables/classes.toml",
                "[[row]]\nid = 1\nname = 'class.test'\ncreate_slot = 1\nfavoured = [2, 1]",
            ),
            // The class's and creation stats' names (GST-110).
            ("strings/en/class.toml", "'class.test' = 'Test class'"),
            (
                "strings/en/stat.toml",
                "'stat.strength' = 'Strength'\n'stat.focus' = 'Focus'",
            ),
            (
                "strings/en/nation.toml",
                "'nation.one' = 'One'\n'nation.two' = 'Two'",
            ),
            ("strings/en/race.toml", "'race.one' = 'One'"),
            (
                "tables/creation_stats.toml",
                "[[row]]\nid = 1\nname = 'stat.strength'\nui_key = 'strength'\norder = 1\n[[row]]\nid = 2\nname = 'stat.focus'\nui_key = 'focus'\norder = 2",
            ),
            (
                "tables/creation.toml",
                "[[row]]\nid = 1\nrace = 1\nclass = 1\nbase = [10, 20]\npoints = 1\nright_hand = 1001\nleft_hand = 0\nparts = []",
            ),
            (
                "tables/stats.toml",
                "[[row]]\nid = 1\nkey = 'strength'\n[[row]]\nid = 2\nkey = 'focus'",
            ),
            ("tables/skills.toml", skill.as_str()),
            ("tables/skill_effects.toml", effect.as_str()),
            ("tables/statuses.toml", status.as_str()),
        ]),
        replace_assets: BTreeMap::from([
            ("zones/synthetic.cszsrv", options.zone.as_bytes().to_vec()),
            (
                playability::CLIPS,
                playability::clips(&[
                    "idle",
                    "walk",
                    "run",
                    "attack",
                    "hit",
                    "die",
                    "cast_start",
                    "sit_down",
                    "sitting",
                ]),
            ),
        ]),
        ..Default::default()
    });
    let work = TempDir::new().unwrap();
    let (config, _) = write_server_config(work.path(), &release, &work.path().join("server.sqlite"), "");
    let config = ServerConfig::load(Some(&config), &[]).unwrap();
    content::check_content(&config.content).unwrap()
}

/// TST-041 (WLD-083): with `combat.protect_own_nation` (default true) a nation 1 monster cannot be struck by the
/// only creatable characters (race 1, nation 1), and the probe reports class 1 refused; a nation 2 character of
/// race 1 is not creatable and is not probed. A nation 2 monster is damaged and the release passes.
#[test]
fn tst_041_the_damage_probe_takes_only_creatable_nations() {
    let report = nation_fixture(1);
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
    assert!(
        report.problems[0]
            .message
            .contains("monster template IDs 71 (1), class 1, level 4: refused by WLD-083"),
        "{:?}",
        report.problems
    );
    let report = nation_fixture(2);
    assert!(report.is_ok(), "{:?}", report.problems);
}
