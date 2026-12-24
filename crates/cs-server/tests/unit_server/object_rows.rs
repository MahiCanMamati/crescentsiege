//! Zone `[[bind]]` and `[[object]]` rows on the running server (TST-007): which bind a saved id
//! names for a character whose nation has none of that id (NQS-102), and an NPC linked to an
//! object row (NQS-002).
use cs_bot::proto::{self, ObjectCode};

use super::*;

/// Id 1: another nation's bind first in file order, then the nation-0 bind. Id 2: two other
/// nations' binds and no nation-0 one. The bind objects take any nation.
const BINDS: &str = "
[[bind]]
id=1
nation=2
position=[7.0,0.0,7.0]
heading=0.0
radius=0.0
[[bind]]
id=1
nation=0
position=[6.0,0.0,6.0]
heading=0.0
radius=0.0
[[bind]]
id=2
nation=3
position=[5.0,0.0,7.0]
heading=0.0
radius=0.0
[[bind]]
id=2
nation=2
position=[7.0,0.0,5.0]
heading=0.0
radius=0.0
[[object]]
event_id=1
position=[4.0,0.0,4.0]
service='bind'
nation=0
bind=1
[[object]]
event_id=2
position=[4.0,0.0,4.0]
service='bind'
nation=0
bind=2
";

const DERIVE: &str = r#"
return { derive_stats = function(c)
    return { hp_max = 100, mp_max = 51, attack_interval = 1.5, attack_reach = 2,
             values = { move_speed = 40 } }
end }
"#;

fn bind_content() -> Content {
    Content::new()
        .file(
            "profile/rules/regen.luau",
            "return { regen = function() return {hp = 0, mp = 0} end }",
        )
        .file("profile/rules/derive_stats.luau", DERIVE)
        .zone(BINDS)
}

async fn bind_then_respawn(world: &World, name: &str, event_id: u32) -> [f32; 3] {
    let id = world
        .player(Seed::new(name).gm(GmLevel::GameMaster).at(4.0, 4.0))
        .await;
    let (mut bot, _, _) = world.join(name, id).await;
    bot.object_use(proto::ObjectUse { event_id }).unwrap();
    let bound = message(&mut bot, |message| match message {
        ServerMessage::ObjectResult(result) => Some(result),
        _ => None,
    })
    .await;
    assert_eq!((bound.event_id, bound.code), (event_id, ObjectCode::Ok));
    assert_eq!(
        world.saved(id).await.events.bind.map(|bind| bind.1),
        Some(event_id as u16)
    );
    gm(&mut bot, &format!("kill {name}")).await;
    bot.respawn_request().unwrap();
    message(&mut bot, |message| match message {
        ServerMessage::Respawn(value) => Some(value.position),
        _ => None,
    })
    .await
}

/// NQS-102 (ZON-101): a saved id names the bind of the character's nation, else the one of
/// nation 0, else the first with that id in file order: a nation-1 character bound to id 1
/// respawns at its nation-0 bind (not the other nation's, first in the file), and bound to id 2
/// at the first of two other nations' binds.
#[tokio::test]
async fn nqs_102_saved_id_prefers_nation_zero_then_the_first_in_file_order() {
    let _timed = Timed::start("nqs_102_bind_order");
    let world = World::start_with(bind_content(), |config| {
        config.worlds[0].simulation_seed = Some(13);
    })
    .await;
    assert_eq!(bind_then_respawn(&world, "Neutral", 1).await, [6.0, 0.0, 6.0]);
    assert_eq!(bind_then_respawn(&world, "Foreign", 2).await, [5.0, 0.0, 7.0]);
    world.end().await;
}

const LINKED: &str = "
[[object]]
event_id=7
position=[4.0,0.0,4.0]
service='event'
nation=0
event=1
[[spawn]]
template=2
position=[4.0,0.0,5.0]
heading=0.0
zone_object=7
";

/// NQS-002 case 1: `Interact` with an NPC linked to a zone object that has an `[[object]]` row
/// acts as `ObjectUse` of that object: its event runs and `ObjectResult { event_id, event, ok }`
/// answers, though the NPC's own `talk` is `none`.
#[tokio::test]
async fn nqs_002_npc_linked_to_an_object_row_acts_as_that_object() {
    let _timed = Timed::start("nqs_002_object_row");
    let content = bind_content()
        .zone(LINKED)
        .templates("[[row]]\nid=2\nkind='npc'\n")
        .combat("[[row]]\nid=2\ntalk='none'\n")
        .file(
            "events/global.csevt",
            "format=1\n[[event]]\nid=1\ndo=[{op='set_var',name='ran',add=1}]\n",
        );
    let world = World::start_with(content, |config| {
        config.worlds[0].simulation_seed = Some(13);
    })
    .await;
    let id = world
        .player(Seed::new("Operator").gm(GmLevel::GameMaster).at(4.0, 4.0))
        .await;
    let (mut bot, _, entry) = world.join("Operator", id).await;
    let linked = entry.npcs().find(|spawn| spawn.position[2] == 5.0).unwrap().id;
    bot.send(proto::ClientMessage::Interact(proto::Interact { target: linked }))
        .unwrap();
    let result = message(&mut bot, |message| match message {
        ServerMessage::ObjectResult(result) => Some(result),
        _ => None,
    })
    .await;
    assert_eq!(
        (result.event_id, result.service, result.code),
        (7, proto::ObjectService::Event, ObjectCode::Ok)
    );
    assert_eq!(gm(&mut bot, "var ran").await, "ran = 1");
    world.end().await;
}
