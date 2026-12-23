//! SKS-056: the slot policy passes through `status_repeat(target, held, new, area)`; each held
//! instance carries its duration, -1 for an untimed one.

use super::*;

/// Refuses a repeat only while the held instance is untimed (duration -1); else replaces.
const REPEAT: &str = r#"
rules.status_repeat = function(target, held, new, area)
    if #held > 0 and held[1].duration == -1 then
        return "refuse"
    end
    return "replace"
end
"#;

/// The untimed status of skill 102 replaces itself on its caster by default (`repeat_friendly`);
/// the rule sees the held instance's duration -1 and refuses the second one instead.
#[tokio::test]
async fn sks_056_status_repeat_sees_the_held_untimed_duration_and_decides() {
    let _timed = Timed::start("sks_056_status_repeat");
    let mut a = Arena::with_rules(1, false, false, false, REPEAT, "").await;
    let owner = a.owner;
    let first = land(&mut a.caster, 102, Some(owner), None).await;
    assert_eq!(first.entries[0].result, SkillHitResult::Hit);
    assert_eq!(status_update(&mut a.caster).await.set[0].remaining, None);
    let second = land(&mut a.caster, 102, Some(owner), None).await;
    assert_eq!(second.entries[0].result, SkillHitResult::Refused);
    let failure = failed(&mut a.caster, SkillCode::Already).await;
    assert_eq!(failure.cast, Some(second.cast));
    a.server.shutdown().await.unwrap();
}
