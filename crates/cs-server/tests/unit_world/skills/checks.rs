//! The cast checks (specs/47 SKS-031 to SKS-033, SKS-058, SKS-110): state, relation, affects and
//! the `skill_check` rule's codes, each on its own refusal or pass.

use cs_bot::proto::{PartyAnswer, PartyInvite};

use super::*;

/// SKS-058: `disarmed` refuses a skill that strikes (`state`), and only such a skill (or one that
/// needs a weapon): a spell cast while disarmed fires.
#[tokio::test]
async fn sks_058_disarmed_refuses_a_striking_skill_and_lets_a_spell_fire() {
    let _timed = Timed::start("sks_058_disarmed");
    let mut a = Arena::with_effects(1, false, false, true).await;
    let (owner, npc) = (a.owner, a.npc);
    own_status(&mut a.caster, 110, owner).await;
    // Skill 28's one effect is a strike.
    a.caster.skill_cast(request(28, Some(npc), None)).unwrap();
    failed(&mut a.caster, SkillCode::State).await;
    // Skill 6's one effect is a spell (it lands a second after it fires).
    a.caster.skill_cast(request(6, Some(npc), None)).unwrap();
    assert_eq!(fire(&mut a.caster, 6).await.target, Some(npc));
    a.server.shutdown().await.unwrap();
}

/// SKS-032: the `relation` rule's answer is the relation. `self` for another entity passes
/// `friends` but not `friends_other` (that takes `friend` only); `friend` for an NPC that WLD-083
/// would let the caster strike makes it a friend.
#[tokio::test]
async fn sks_032_the_relation_rule_self_and_friend_answers_decide_friends_other() {
    let _timed = Timed::start("sks_032_relation_rule");
    let mut a = Arena::with_rules(
        1,
        false,
        false,
        false,
        r#"
rules.relation = function(a, b)
    if a.id == b.id then return "self" end
    if a.kind == "player" and b.kind == "player" then return "self" end
    return "friend"
end
"#,
        "",
    )
    .await;
    let (peer, npc) = (a.peer, a.npc);
    // Skill 24 aims at a target and affects `friends_other`.
    a.caster.skill_cast(request(24, Some(peer), None)).unwrap();
    failed(&mut a.caster, SkillCode::BadTarget).await;
    a.caster.skill_cast(request(24, Some(npc), None)).unwrap();
    let shot = fire(&mut a.caster, 24).await;
    assert_eq!(shot.target, Some(npc));
    effect(&mut a.caster, shot.cast).await;
    // Skill 3 (`friend_or_self`, `friends`): a target that is `self` but not a `friend` falls
    // back to the caster.
    a.caster.skill_cast(request(3, Some(peer), None)).unwrap();
    let shot = fire(&mut a.caster, 3).await;
    assert_eq!(shot.target, Some(a.owner));
    effect(&mut a.caster, shot.cast).await;
    a.server.shutdown().await.unwrap();
}

/// SKS-031 step 11, SKS-110: each `SkillCode` the `skill_check` rule names refuses the cast with
/// that code, a `Detail` keeps its text and arguments, and an output that is not a code (`ok`, an
/// unknown kind, a `Detail` whose text is no string ID or missing) lets the cast fire (ARCH-052).
#[tokio::test]
async fn sks_031_sks_110_each_skill_check_rule_code_refuses_with_that_code() {
    let _timed = Timed::start("sks_110_rule_codes");
    let codes = [
        ("unknown", SkillCode::Unknown),
        ("not_known", SkillCode::NotKnown),
        ("dead", SkillCode::Dead),
        ("stunned", SkillCode::Stunned),
        ("silenced", SkillCode::Silenced),
        ("state", SkillCode::State),
        ("busy", SkillCode::Busy),
        ("cooldown", SkillCode::Cooldown),
        ("zone", SkillCode::Zone),
        ("form", SkillCode::Form),
        ("weapon", SkillCode::Weapon),
        ("no_mp", SkillCode::NoMp),
        ("no_hp", SkillCode::NoHp),
        ("no_item", SkillCode::NoItem),
        ("no_target", SkillCode::NoTarget),
        ("bad_target", SkillCode::BadTarget),
        ("too_far", SkillCode::TooFar),
        ("already", SkillCode::Already),
        ("not_allowed", SkillCode::NotAllowed),
        ("other", SkillCode::Other),
    ];
    let kinds: String = codes
        .iter()
        .map(|(kind, _)| format!("{{kind = {kind:?}}}, "))
        .collect();
    // The aim point's z picks the answer: 4.0 the first, each 0.1 m further the next.
    let rules = format!(
        r#"
local answers = {{ {kinds}
    {{kind = "not_allowed", detail = {{text = "skills.test_refused", args = {{"first", "second"}}}}}},
    {{kind = "not_allowed", detail = {{text = "Not An Id", args = {{}}}}}},
    {{kind = "not_allowed", detail = {{args = {{"first"}}}}}},
    {{kind = "no_such_code"}},
    {{kind = "ok"}},
}}
rules.skill_check = function(caster, skill, target, point)
    if skill.id ~= 8 then return {{kind = "ok"}} end
    return answers[math.floor((point.z - 4) * 10 + 0.5) + 1]
end
"#
    );
    let mut a = Arena::with_rules(1, false, false, false, &rules, "").await;
    let at = |index: usize| Some([10.0, 0.0, 4.0 + index as f32 / 10.0]);
    // Skill 8 aims at the ground, has no cooldown and lands 60 s after it fires.
    for (index, (kind, code)) in codes.into_iter().enumerate() {
        a.caster.skill_cast(request(8, None, at(index))).unwrap();
        let refusal = failed(&mut a.caster, code).await;
        assert_eq!((refusal.skill, refusal.detail), (8, None), "{kind}");
    }
    a.caster.skill_cast(request(8, None, at(20))).unwrap();
    let detail = failed(&mut a.caster, SkillCode::NotAllowed).await.detail.unwrap();
    assert_eq!(
        (detail.text.as_str(), detail.args),
        (
            "skills.test_refused",
            vec!["first".to_owned(), "second".to_owned()]
        )
    );
    for index in 21..25 {
        a.caster.skill_cast(request(8, None, at(index))).unwrap();
        assert_eq!(fire(&mut a.caster, 8).await.point, at(index), "answer {index}");
    }
    a.server.shutdown().await.unwrap();
}

/// SKS-031 step 8: a skill with a `weapon` list needs a hand holding one of those kinds
/// (`weapon` until kind 77 is worn, then it fires); a list naming another kind still refuses.
/// A weapon in the bag is not held, even in a place whose index is a hand's. `weapon_hand` reads
/// the hand it names: kind 77 in the right hand passes `right` and fails `left`; `weapon_any` is
/// refused with empty hands and passes with one weapon held.
#[tokio::test]
async fn sks_031_a_weapon_list_needs_a_hand_holding_a_listed_kind() {
    let _timed = Timed::start("sks_031_weapon_list");
    let skills = format!(
        "{}\n{}\n[[row]]\nid = 40\nname = 'test.weapon_list'\naim = 'self'\naffects = 'self'\nweapon = [77]\n\
         [[row]]\nid = 41\nname = 'test.other_weapon'\naim = 'self'\naffects = 'self'\nweapon = [78]\n\
         [[row]]\nid = 46\nname = 'test.right_weapon'\naim = 'self'\naffects = 'self'\nweapon = [77]\nweapon_hand = 'right'\n\
         [[row]]\nid = 47\nname = 'test.left_weapon'\naim = 'self'\naffects = 'self'\nweapon = [77]\nweapon_hand = 'left'\n\
         [[row]]\nid = 53\nname = 'test.any_weapon'\naim = 'self'\naffects = 'self'\nweapon_any = true\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        None,
        ArenaExtras {
            files: &[("tables/skills.toml", &skills)],
            ..ArenaExtras::default()
        },
    )
    .await;
    let move_weapon = async |a: &mut Arena, seq: u16, from: Pos, to: Pos| {
        a.caster
            .move_item(cs_bot::proto::ItemMove {
                seq,
                from,
                to,
                serial: 14,
                count: 0,
            })
            .unwrap();
        item_ok(&mut a.caster, seq).await;
    };
    for skill in [40, 53] {
        a.caster.skill_cast(request(skill, None, None)).unwrap();
        failed(&mut a.caster, SkillCode::Weapon).await;
    }
    // Item 9005 (kind 77) in the bag's first place is not held, though that place's index is
    // the right hand's.
    move_weapon(&mut a, 80, Pos { area: 1, index: 4 }, Pos { area: 1, index: 0 }).await;
    a.caster.skill_cast(request(40, None, None)).unwrap();
    failed(&mut a.caster, SkillCode::Weapon).await;
    // Worn in the first worn place, it is held.
    move_weapon(&mut a, 81, Pos { area: 1, index: 0 }, Pos { area: 0, index: 0 }).await;
    a.caster.skill_cast(request(41, None, None)).unwrap();
    failed(&mut a.caster, SkillCode::Weapon).await;
    // The first worn place is the right hand.
    a.caster.skill_cast(request(47, None, None)).unwrap();
    failed(&mut a.caster, SkillCode::Weapon).await;
    // `weapon_any` needs a weapon in either hand; one in the right hand alone will do.
    for skill in [40, 46, 53] {
        a.caster.skill_cast(request(skill, None, None)).unwrap();
        let shot = fire(&mut a.caster, skill).await;
        effect(&mut a.caster, shot.cast).await;
    }
    a.server.shutdown().await.unwrap();
}

/// SKS-037: a request is refused `cooldown` while the key is busy less
/// `skills.cooldown_tolerance`: with 0.25 s, a 1 s cooldown refuses 0.3 s before its end and
/// lets the skill fire 0.25 s before it.
#[tokio::test]
async fn sks_037_the_cooldown_tolerance_lets_a_cast_through_just_before_the_end() {
    let _timed = Timed::start("sks_037_tolerance");
    let mut a = Arena::with_rules(1, false, false, false, "", "cooldown_tolerance = 0.25").await;
    // Skill 3 fires at once and has a 1 s (20 tick) cooldown.
    a.caster.skill_cast(request(3, None, None)).unwrap();
    let shot = fire(&mut a.caster, 3).await;
    effect(&mut a.caster, shot.cast).await;
    a.tick(14).await;
    a.caster.skill_cast(request(3, None, None)).unwrap();
    failed(&mut a.caster, SkillCode::Cooldown).await;
    a.tick(1).await;
    a.caster.skill_cast(request(3, None, None)).unwrap();
    let shot = fire(&mut a.caster, 3).await;
    effect(&mut a.caster, shot.cast).await;
    a.server.shutdown().await.unwrap();
}

/// SKS-031 step 7: a skill whose `forms` lists form 5 is refused `form` in no form and fires once
/// the caster has taken form 5 (skill 214's `transform`).
#[tokio::test]
async fn sks_031_a_form_listed_skill_fires_in_that_form() {
    let _timed = Timed::start("sks_031_form_listed");
    let skills = format!(
        "{}\n{}\n{}\n[[row]]\nid = 42\nname = 'test.form_five'\naim = 'self'\naffects = 'self'\nforms = [5]\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
        include_str!("../../zone/skills_wave_b.toml"),
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        Some(false),
        ArenaExtras {
            files: &[("tables/skills.toml", &skills)],
            ..ArenaExtras::default()
        },
    )
    .await;
    let owner = a.owner;
    a.caster.skill_cast(request(42, None, None)).unwrap();
    failed(&mut a.caster, SkillCode::Form).await;
    assert_eq!(own_status(&mut a.caster, 214, owner).await.form, Some(5));
    a.caster.skill_cast(request(42, None, None)).unwrap();
    let shot = fire(&mut a.caster, 42).await;
    effect(&mut a.caster, shot.cast).await;
    a.server.shutdown().await.unwrap();
}

/// SKS-032 (Q-1434): `party_pick` takes a member of the caster's party: refused `bad_target`
/// before the peer joins, cast at it once the party holds both. The aim decides on its own: a
/// `party_pick` skill whose `affects` (`friends`) passes the friendly peer still refuses it
/// outside the party.
#[tokio::test]
async fn sks_032_party_pick_takes_a_member_of_the_casters_party() {
    let _timed = Timed::start("sks_032_party_member");
    let skills = format!(
        "{}\n{}\n[[row]]\nid = 57\nname = 'test.friend_pick'\naim = 'party_pick'\naffects = 'friends'\nrange_mode = 'unlimited'\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        None,
        ArenaExtras {
            files: &[("tables/skills.toml", &skills)],
            ..ArenaExtras::default()
        },
    )
    .await;
    let peer = a.peer;
    for skill in [39, 57] {
        a.caster.skill_cast(request(skill, Some(peer), None)).unwrap();
        failed(&mut a.caster, SkillCode::BadTarget).await;
    }
    a.caster
        .party_invite(PartyInvite {
            name: "Observer".into(),
        })
        .unwrap();
    let invite = world_message(&mut a.observer, |message| match message {
        ServerMessage::PartyInvited(invite) => Some(invite),
        _ => None,
    })
    .await;
    a.observer
        .party_answer(PartyAnswer {
            from: invite.from,
            accept: true,
            blocked: false,
        })
        .unwrap();
    world_message(&mut a.caster, |message| {
        matches!(message, ServerMessage::PartyInfo(_)).then_some(())
    })
    .await;
    // The zone learns of the party from the world; until then the peer is no member.
    for _ in 0..40 {
        a.caster.skill_cast(request(39, Some(peer), None)).unwrap();
        match next(&mut a.caster).await {
            ServerMessage::SkillFailed(refusal) if refusal.code == SkillCode::BadTarget => a.tick(1).await,
            ServerMessage::SkillFire(shot) => {
                assert_eq!(shot.target, Some(peer));
                effect(&mut a.caster, shot.cast).await;
                a.server.shutdown().await.unwrap();
                return;
            }
            other => panic!("{other:?}"),
        }
    }
    panic!("party_pick never took the party member");
}

/// SKS-032: `target_or_self` uses the named target when it passes `affects`, else the caster:
/// a `friends` skill named at the nation-2 NPC lands on the caster, and named at the friendly
/// peer lands on the peer.
#[tokio::test]
async fn sks_032_target_or_self_falls_back_to_the_caster_for_a_target_failing_affects() {
    let _timed = Timed::start("sks_032_target_or_self");
    let skills = format!(
        "{}\n{}\n[[row]]\nid = 44\nname = 'test.friend_or_caster'\naim = 'target_or_self'\naffects = 'friends'\nrange_mode = 'unlimited'\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        None,
        ArenaExtras {
            files: &[("tables/skills.toml", &skills)],
            ..ArenaExtras::default()
        },
    )
    .await;
    for (named, resolved) in [(a.npc, a.owner), (a.peer, a.peer)] {
        a.caster.skill_cast(request(44, Some(named), None)).unwrap();
        let shot = fire(&mut a.caster, 44).await;
        assert_eq!(shot.target, Some(resolved));
        effect(&mut a.caster, shot.cast).await;
    }
    a.server.shutdown().await.unwrap();
}

/// SKS-031 step 8: a form with `keep_animations` false and its own hand items is checked with
/// those hands: in form 5, whose right hand is item 9005 (kind 77), a skill needing kind 77 fires
/// with nothing worn. SKS-039: automatic attacks read the worn hands only, so the form's hand
/// starts no automatic cast.
#[tokio::test]
async fn sks_031_sks_039_a_forms_own_hands_pass_the_weapon_check_but_start_no_auto_attack() {
    let _timed = Timed::start("sks_031_form_hands");
    let skills = format!(
        "{}\n{}\n{}\n[[row]]\nid = 40\nname = 'test.weapon_list'\naim = 'self'\naffects = 'self'\nweapon = [77]\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
        include_str!("../../zone/skills_wave_b.toml"),
    );
    let forms = include_str!("../../zone/skills_wave_b_forms.toml").replacen(
        "id = 5\n",
        "id = 5\nkeep_animations = false\nright_hand = 9005\n",
        1,
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        Some(false),
        ArenaExtras {
            files: &[("tables/skills.toml", &skills), ("tables/forms.toml", &forms)],
            ..ArenaExtras::default()
        },
    )
    .await;
    let (owner, npc) = (a.owner, a.npc);
    a.caster.skill_cast(request(40, None, None)).unwrap();
    failed(&mut a.caster, SkillCode::Weapon).await;
    assert_eq!(own_status(&mut a.caster, 214, owner).await.form, Some(5));
    a.caster.skill_cast(request(40, None, None)).unwrap();
    let shot = fire(&mut a.caster, 40).await;
    effect(&mut a.caster, shot.cast).await;
    // Skill 34 is the automatic attack of kind 77 for class 1 (range 5).
    a.command(Command::MoveNpc(npc, [7.0, 0.0, 4.0])).await;
    a.caster.attack_start(npc).unwrap();
    zone_barrier(&mut a.caster, npc, casting).await;
    a.tick(20).await;
    zone_barrier(&mut a.caster, npc, |message| {
        matches!(message, ServerMessage::SkillCastStart(cast) if cast.skill == 34)
            || matches!(message, ServerMessage::SkillFire(fire) if fire.skill == 34)
    })
    .await;
    a.server.shutdown().await.unwrap();
}

/// SKS-032: a GM of GM level 2 or more cannot be targeted by others, whatever the skill's
/// `affects` (`no_target`, as for an entity out of reach); a helper of level 1 can. A dead target
/// is `no_target` too, though the skill is `usable_dead`: that flag lets only the caster itself be
/// a dead target; and so is one outside the caster's interest area, though the range is unlimited.
#[tokio::test]
async fn sks_032_a_gm_of_level_two_a_dead_other_and_a_distant_one_cannot_be_targeted() {
    let _timed = Timed::start("sks_032_gm_target");
    let skills = format!(
        "{}\n{}\n[[row]]\nid = 48\nname = 'test.anyone'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'unlimited'\n\
         [[row]]\nid = 49\nname = 'test.owner_only'\naim = 'target'\naffects = 'owner'\nrange_mode = 'unlimited'\n\
         [[row]]\nid = 50\nname = 'test.anyone_dead'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'unlimited'\nflags = ['usable_dead']\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        None,
        ArenaExtras {
            files: &[("tables/skills.toml", &skills)],
            ..ArenaExtras::default()
        },
    )
    .await;
    let mut joined = Vec::new();
    for (name, level, x) in [
        ("Warden", GmLevel::GameMaster, 6.0),
        ("Steward", GmLevel::Helper, 7.0),
    ] {
        let id = seed(&a.server.0, name, level, placed([x, 0.0, 4.0])).await;
        let (bot, entity, _) = join(&a.server.0, name, id).await;
        zone_barrier(&mut a.caster, entity, |_| false).await;
        joined.push((bot, entity));
    }
    let (warden, steward) = (joined[0].1, joined[1].1);
    for skill in [48, 49] {
        a.caster.skill_cast(request(skill, Some(warden), None)).unwrap();
        failed(&mut a.caster, SkillCode::NoTarget).await;
    }
    a.caster.skill_cast(request(48, Some(steward), None)).unwrap();
    let shot = fire(&mut a.caster, 48).await;
    assert_eq!(shot.target, Some(steward));
    effect(&mut a.caster, shot.cast).await;
    a.command(Command::Kill(steward)).await;
    a.caster.skill_cast(request(50, Some(steward), None)).unwrap();
    failed(&mut a.caster, SkillCode::NoTarget).await;
    // Beyond the caster's interest area, a target is not reached whatever the range.
    let id = seed(&a.server.0, "Wanderer", GmLevel::Player, placed([60.0, 0.0, 4.0])).await;
    let (wanderer_bot, wanderer, _) = join(&a.server.0, "Wanderer", id).await;
    a.caster.skill_cast(request(48, Some(wanderer), None)).unwrap();
    failed(&mut a.caster, SkillCode::NoTarget).await;
    drop((joined, wanderer_bot));
    a.server.shutdown().await.unwrap();
}

/// SKS-033: a named target's range adds `skills.range_margin` (0.5 m here), the target's radius
/// and, with `skills.range_caster_radius`, the caster's own (a player's `combat.player_radius`,
/// 0.5 m): the peer 3 m away is reached by a 1.7 m skill (3.2 m) and not by a 1.3 m one (2.8 m);
/// with `reach`, by `range_scale` 1.5 (3 m + 1.5 m) and not by 0.5 (1 m + 1.5 m). An aim point is
/// measured with `skills.range_margin_ground` added instead, and no radius.
#[tokio::test]
async fn sks_033_the_casters_radius_adds_to_the_range_when_configured() {
    let _timed = Timed::start("sks_033_caster_radius");
    let skills = format!(
        "{}\n{}\n[[row]]\nid = 51\nname = 'test.short_reach'\naim = 'target'\naffects = 'everyone'\nrange = 1.3\n\
         [[row]]\nid = 52\nname = 'test.long_reach'\naim = 'target'\naffects = 'everyone'\nrange = 1.7\n\
         [[row]]\nid = 54\nname = 'test.long_arm'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'reach'\nrange_scale = 1.5\n\
         [[row]]\nid = 55\nname = 'test.short_arm'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'reach'\nrange_scale = 0.5\n\
         [[row]]\nid = 56\nname = 'test.near_ground'\naim = 'ground'\naffects = 'everyone'\nrange = 2.0\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        None,
        ArenaExtras {
            settings: "range_caster_radius = true\nrange_tolerance = 0.0\nrange_margin = 0.5\nrange_margin_ground = 1.0\n",
            files: &[("tables/skills.toml", &skills)],
            ..ArenaExtras::default()
        },
    )
    .await;
    let peer = a.peer;
    a.caster.skill_cast(request(51, Some(peer), None)).unwrap();
    failed(&mut a.caster, SkillCode::TooFar).await;
    a.caster.skill_cast(request(52, Some(peer), None)).unwrap();
    let shot = fire(&mut a.caster, 52).await;
    assert_eq!(shot.target, Some(peer));
    effect(&mut a.caster, shot.cast).await;
    // `reach`: the caster's `attack_reach` (2 m) times `range_scale`, plus the margin and radii.
    a.caster.skill_cast(request(55, Some(peer), None)).unwrap();
    failed(&mut a.caster, SkillCode::TooFar).await;
    a.caster.skill_cast(request(54, Some(peer), None)).unwrap();
    let shot = fire(&mut a.caster, 54).await;
    assert_eq!(shot.target, Some(peer));
    effect(&mut a.caster, shot.cast).await;
    // An aim point adds `skills.range_margin_ground` and no radius: 2.5 m is within 2 m + 1 m.
    a.caster
        .skill_cast(request(56, None, Some([8.5, 0.0, 4.0])))
        .unwrap();
    let shot = fire(&mut a.caster, 56).await;
    effect(&mut a.caster, shot.cast).await;
    a.server.shutdown().await.unwrap();
}

/// SKS-069: the heal notice reaches only an NPC hostile to the healer: an NPC of the healer's own
/// nation, fighting the patient, does not run `retarget` when the patient is healed.
#[tokio::test]
async fn sks_069_a_heal_raises_no_notice_for_an_npc_friendly_to_the_healer() {
    let _timed = Timed::start("sks_069_friendly");
    let mut a = Arena::start(1, false, false).await;
    let (patient, npc) = (a.peer, a.npc);
    a.command(Command::SetNpcNation(npc, 1)).await;
    a.command(Command::OrderNpc {
        npc,
        target: patient,
        leash: 20.0,
    })
    .await;
    land(&mut a.caster, 126, Some(patient), None).await;
    a.command(Command::WatchRuleInputs(vec!["retarget".into()])).await;
    let heal = land(&mut a.caster, 127, Some(patient), None).await;
    assert!(
        heal.entries
            .iter()
            .any(|entry| entry.target == patient && entry.hp > 0)
    );
    let Reply::RuleInputs(rules) = a.command(Command::TakeRuleInputs).await else {
        unreachable!()
    };
    assert!(rules.get("retarget").is_none_or(Vec::is_empty), "{rules:?}");
    a.server.shutdown().await.unwrap();
}

/// SKS-064: friends always receive a stealth holder, with the `hidden` bit: a friendly observer
/// gets the bit and, past `skills.stealth_despawn_delay`, no `EntityDespawn`.
#[tokio::test]
async fn sks_064_a_friend_keeps_seeing_a_stealth_holder() {
    use cs_bot::proto::entity_state_bits::HIDDEN;
    let _timed = Timed::start("sks_064_friend");
    let mut a = Arena::wave_b(false).await;
    let owner = a.owner;
    let npc = match a
        .command(Command::SpawnCopy {
            template: 3,
            at: [6., 0., 5.],
        })
        .await
    {
        Reply::Spawned(id) => id,
        other => panic!("{other:?}"),
    };
    a.command(Command::SetNpcNation(npc, 2)).await;
    land(&mut a.caster, 208, Some(npc), None).await;
    let status = own_status(&mut a.caster, 217, owner).await;
    world_message(&mut a.observer, |message| match message {
        ServerMessage::EntityState(state) if state.id == owner && state.state & HIDDEN != 0 => Some(()),
        _ => None,
    })
    .await;
    a.tick(20).await;
    zone_barrier(
        &mut a.observer,
        owner,
        |message| matches!(message, ServerMessage::EntityDespawn(event) if event.id == owner),
    )
    .await;
    a.caster.status_cancel(status.instance).unwrap();
    a.server.shutdown().await.unwrap();
}

/// SKS-032 (Q-2162): under `friend_or_self` and `target_or_self` a named target that is gone or
/// outside the caster's interest area is `no_target`; it does not fall back to the caster.
#[tokio::test]
async fn sks_032_q_2162_a_gone_or_distant_named_target_is_no_target_not_the_caster() {
    let _timed = Timed::start("sks_032_q_2162_gone");
    let skills = format!(
        "{}\n{}\n[[row]]\nid = 60\nname = 'test.helper_or_self'\naim = 'target_or_self'\naffects = 'friends'\nrange_mode = 'unlimited'\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        None,
        ArenaExtras {
            files: &[("tables/skills.toml", &skills)],
            ..ArenaExtras::default()
        },
    )
    .await;
    let id = seed(&a.server.0, "Wanderer", GmLevel::Player, placed([60.0, 0.0, 4.0])).await;
    let (wanderer_bot, wanderer, _) = join(&a.server.0, "Wanderer", id).await;
    // Skill 3 is `friend_or_self`, skill 60 `target_or_self`; 999999 names no entity.
    for skill in [3, 60] {
        for named in [wanderer, 999_999] {
            a.caster.skill_cast(request(skill, Some(named), None)).unwrap();
            failed(&mut a.caster, SkillCode::NoTarget).await;
        }
    }
    drop(wanderer_bot);
    a.server.shutdown().await.unwrap();
}

/// SKS-036 (Q-2162): at fire the aim is resolved again, so under `friend_or_self` and
/// `target_or_self` a named target that stopped qualifying during the cast time gives the
/// caster: the NPC named while it is of the caster's nation turns to nation 2 before fire, and
/// the cast fires at the caster.
#[tokio::test]
async fn sks_036_q_2162_at_fire_a_target_that_no_longer_qualifies_gives_the_caster() {
    let _timed = Timed::start("sks_036_q_2162_fire");
    let skills = format!(
        "{}\n{}\n[[row]]\nid = 58\nname = 'test.slow_mend'\naim = 'friend_or_self'\naffects = 'friends'\nrange_mode = 'unlimited'\ncast_time = 0.5\ncast_keep = 100\n\
         [[row]]\nid = 59\nname = 'test.slow_aid'\naim = 'target_or_self'\naffects = 'friends'\nrange_mode = 'unlimited'\ncast_time = 0.5\ncast_keep = 100\n",
        include_str!("../../zone/skills_cast.toml"),
        include_str!("../../zone/skills_effects.toml"),
    );
    let mut a = Arena::configured(
        1,
        false,
        false,
        false,
        None,
        ArenaExtras {
            files: &[("tables/skills.toml", &skills)],
            ..ArenaExtras::default()
        },
    )
    .await;
    let (owner, npc) = (a.owner, a.npc);
    for skill in [58, 59] {
        a.command(Command::SetNpcNation(npc, 1)).await;
        a.caster.skill_cast(request(skill, Some(npc), None)).unwrap();
        assert_eq!(start(&mut a.caster, skill).await.target, Some(npc));
        a.command(Command::SetNpcNation(npc, 2)).await;
        a.tick(10).await;
        let shot = fire(&mut a.caster, skill).await;
        assert_eq!(shot.target, Some(owner));
        effect(&mut a.caster, shot.cast).await;
    }
    a.server.shutdown().await.unwrap();
}
