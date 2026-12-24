//! SKC-080, SKC-081, SKS-024 (Q-2269): the first job change on a live server, from the quest
//! hand-in to `ClassChanged`.

use cs_client::{
    front::FrontRuntime,
    session::messages::{ClassChangeOfferCode, ClientMessage, ServerMessage},
};
use cs_formats::layout;
use cs_platform::input::{
    ButtonState::{Pressed, Released},
    CursorPosition, InputEvent, MouseButton,
};
use cs_profile::{
    MemorySource,
    engine::{hud::WindowRole, skills_ui::Window},
};
use cs_storage::{CharacterState, GmLevel, NewCharacter};
use tokio::time::timeout;

use super::{
    fixture::{FIRST_ZONE, WAIT, WORLD, seed_character, server_with_files},
    harness::{LiveSession, Presentation, client_source, step_until},
};

/// The quest the hand-in completes, the NPC that takes it, and its fee.
const QUEST: u32 = 406;
const MERCHANT: u32 = 7;
const FEE: u64 = 3_000;

/// Base class and the class its first job change offers, per nation.
const NATIONS: [(u8, u16, u16, &str); 2] = [(1, 1, 5, "Berserker"), (2, 201, 205, "Blade")];

const CLASSES: &str = "[[row]]\nid=1\nname='test.class.base'\n\
    [[row]]\nid=5\nline=1\nname='test.class.berserker'\n\
    [[row]]\nid=201\nname='test.class.base'\n\
    [[row]]\nid=205\nline=201\nname='test.class.blade'\n";

/// The server's side: the merchant's talk runs event 1, which hands in quest 406 when it is active
/// (taking the fee), then opens the class window as the release's job-change event does.
fn add_job_change(files: &mut std::collections::BTreeMap<String, Vec<u8>>) {
    let manifest = String::from_utf8(files["profile/profile.toml"].clone()).unwrap();
    let manifest = manifest.replace(
        "values = [\"looks\", \"logout\"]",
        "values = [\"looks\", \"logout\", \"quests_party\"]",
    );
    files.insert("profile/profile.toml".into(), manifest.into_bytes());
    for (path, data) in [
        ("profile/world/quests_party.toml", String::new()),
        ("tables/classes.toml", CLASSES.to_owned()),
        (
            "tables/class_changes.toml",
            "[[row]]\nfrom=1\nto=5\nlevel=10\nmoney=0\noffered=true\npages_reset=false\n\
             [[row]]\nfrom=201\nto=205\nlevel=10\nmoney=0\noffered=true\npages_reset=false\n"
                .to_owned(),
        ),
        (
            "tables/npc_templates.toml",
            format!("[[row]]\nid={MERCHANT}\nkind='npc'\nnation=0\nrun_speed=0.0\n"),
        ),
        (
            "tables/npc_combat.toml",
            format!(
                "[[row]]\nid={MERCHANT}\naggression='peaceful'\nsearch_range=0.0\ntalk='event'\ntalk_arg=1\n"
            ),
        ),
        (
            "tables/quests.toml",
            format!("[[row]]\nid={QUEST}\ntitle='test.class.base'\nsummary='test.class.base'\n"),
        ),
        (
            "tables/quest_steps.toml",
            format!("[[row]]\nquest={QUEST}\nstep=1\nvariant=0\ntext_offer='test.class.base'\n"),
        ),
        (
            "zones/synthetic.cszsrv",
            format!(
                "format = 1\nstart = {{ position = [12.0, 0.0, 12.0], heading = 0.0 }}\n\
                 [[spawn]]\ntemplate = {MERCHANT}\nposition = [13.0, 0.0, 12.0]\nheading = 0.0\n"
            ),
        ),
        (
            "events/global.csevt",
            format!(
                "format=1\n[[event]]\nid=1\n\
                 when=[{{op='quest',quest={QUEST},status=['active','ready']}}]\n\
                 do=[{{op='take_money',amount={FEE}}},{{op='quest_set',quest={QUEST},status='done',step=1}},\
                 {{op='open',window='class_change',arg=0}}]\n"
            ),
        ),
    ] {
        files.insert(path.into(), data.into_bytes());
    }
    // The class names the classes table refers to (the profile checks them).
    let strings = cs_formats::strings::parse_source(
        "en",
        "test",
        b"'test.class.base'='Base'\n'test.class.berserker'='Berserker'\n'test.class.blade'='Blade'",
    )
    .unwrap();
    files.insert(
        "strings/en/test.csstr".into(),
        cs_formats::strings::write(&strings).unwrap(),
    );
}

/// The client's side: the class window's controls, its strings and the class names.
fn client() -> MemorySource {
    let mut source = client_source(cs_testdata::hud::HUD, "")
        .with("strings/en/skills.toml", "\"skills.class.offer\" = \"You can change class\"\n")
        .with(
            "strings/en/test.toml",
            "\"test.class.base\" = \"Base\"\n\"test.class.berserker\" = \"Berserker\"\n\"test.class.blade\" = \"Blade\"\n",
        );
    let window = WindowRole::ClassChange.name();
    let mut layout =
        "format=1\ndesign_size=[1024,768]\n[root]\nkind='window'\nrect=[0,0,240,160]\n".to_owned();
    for (id, rect, kind) in [
        (
            "message",
            [5, 10, 235, 30],
            "kind='text'\nfont={role='default',size=12}",
        ),
        (
            "warning",
            [5, 35, 235, 55],
            "kind='text'\nfont={role='default',size=12}",
        ),
        ("accept", [98, 90, 223, 112], "kind='button'"),
        (
            "info",
            [97, 91, 213, 115],
            "kind='text'\nfont={role='default',size=12}",
        ),
        ("ok", [5, 130, 65, 150], "kind='button'"),
        ("cancel", [70, 130, 130, 150], "kind='button'"),
    ] {
        layout += &format!("[[root.children]]\nid='{id}'\nrect={rect:?}\n{kind}\n");
    }
    let layout = layout::write(&layout::read(layout.as_bytes()).unwrap()).unwrap();
    source.insert(format!("ui/hud/{window}.cslayout"), layout);
    let schema = cs_profile::engine::engine_tables().unwrap();
    let compiled = cs_formats::table::source::compile_format(
        schema.get("classes").unwrap(),
        "tables/classes.toml",
        CLASSES.as_bytes(),
        cs_formats::table::source::SourceFormat::Toml,
        &cs_formats::table::NoResolver,
        &cs_formats::table::source::SourceOptions::default(),
    )
    .unwrap();
    source.insert("tables/classes.cstbl", compiled.bytes);
    source
}

fn control_rect(front: &FrontRuntime, control: &str) -> [i32; 4] {
    let hud = front.hud().unwrap();
    let node = hud
        .skill_control(&front.ui.windows, Window::ClassChange, control)
        .unwrap();
    let id = front
        .ui
        .windows
        .named_window(WindowRole::ClassChange.name())
        .unwrap();
    let window = front.ui.windows.window(id).unwrap();
    window.tree.node(node).unwrap().rect
}

fn info(front: &FrontRuntime) -> Option<String> {
    let hud = front.hud().unwrap();
    let node = hud.skill_control(&front.ui.windows, Window::ClassChange, "info")?;
    let id = front.ui.windows.named_window(WindowRole::ClassChange.name())?;
    let window = front.ui.windows.window(id)?;
    window
        .tree
        .is_visible(node)
        .then(|| window.tree.node(node)?.text.clone())?
}

fn click(session: &mut LiveSession<'_>, [left, top, right, bottom]: [i32; 4]) {
    let position = CursorPosition {
        x: f64::from(left + right) / 2.0,
        y: f64::from(top + bottom) / 2.0,
    };
    for state in [Pressed, Released] {
        session.front.queue_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            state,
            position,
            synthetic: false,
        });
        session.step();
    }
}

// The whole first job change, once per nation: the GM sets quest 406 active, the player talks to
// the merchant, whose event takes the fee, completes the quest and opens the class window. The
// offer names no NPC (Q-2269); the window is centred and shows the offered class's name; accept
// sends `ClassChange { npc: 0 }` and the server answers `ClassChanged`.
#[tokio::test]
async fn skc_080_q_2269_the_first_job_change_completes_from_the_quest_hand_in() {
    let (_dir, server) = timeout(WAIT, server_with_files(add_job_change)).await.unwrap();
    let source = client();
    let presentation = Presentation::new();
    for (index, (nation, base, offered, name)) in NATIONS.into_iter().enumerate() {
        let account = format!("Changer{index}");
        seed_character(
            &server,
            &account,
            GmLevel::GameMaster,
            NewCharacter {
                account_id: cs_storage::AccountId(0),
                world: WORLD,
                slot: 0,
                name: format!("ChangerHero{index}"),
                nation,
                race: 1,
                class: base,
                appearance: vec![0, 0],
                state: CharacterState {
                    zone: FIRST_ZONE,
                    position: [12.0, 0.0, 12.0],
                    level: 10,
                    hp: 100,
                    money: 5_000,
                    ..Default::default()
                },
            },
        )
        .await;
        let mut player = LiveSession::enter(&server, &source, &presentation, &account).await;
        let own = player.own();
        player
            .front
            .send_world(ClientMessage::GmCommand {
                line: format!("quest {QUEST} active"),
            })
            .unwrap();
        step_until(&mut [&mut player], "the quest is active", |[player]| {
            player
                .received
                .iter()
                .any(|message| matches!(message, ServerMessage::GmResult { ok: true, .. }))
        })
        .await;
        let merchant = player
            .front
            .world_entities()
            .unwrap()
            .remote()
            .find(|entity| entity.template == MERCHANT)
            .expect("the merchant is in view")
            .id;
        player
            .front
            .send_world(ClientMessage::Interact { target: merchant })
            .unwrap();
        step_until(&mut [&mut player], "the class offer", |[player]| {
            player
                .received
                .iter()
                .any(|message| matches!(message, ServerMessage::ClassChangeOffer { .. }))
        })
        .await;
        let offer = player
            .received
            .iter()
            .find(|message| matches!(message, ServerMessage::ClassChangeOffer { .. }))
            .cloned()
            .unwrap();
        assert_eq!(
            offer,
            ServerMessage::ClassChangeOffer {
                npc: 0,
                code: ClassChangeOfferCode::Offer,
                classes: vec![offered],
            },
            "nation {nation}"
        );
        player.step();
        assert_eq!(info(&player.front).as_deref(), Some(name), "nation {nation}");
        let id = player
            .front
            .ui
            .windows
            .named_window(WindowRole::ClassChange.name())
            .unwrap();
        let [left, top, right, bottom] = player.front.ui.windows.window(id).unwrap().rect();
        let [width, height] = player
            .front
            .ui
            .windows
            .viewport()
            .map(|side| i32::try_from(side).unwrap());
        assert!(
            (left + right - width).abs() <= 1,
            "nation {nation}: {:?} in {width}",
            [left, right]
        );
        assert!(
            (top + bottom - height).abs() <= 1,
            "nation {nation}: {:?} in {height}",
            [top, bottom]
        );

        let accept = control_rect(&player.front, "accept");
        click(&mut player, accept);
        step_until(&mut [&mut player], "ClassChanged", |[player]| {
            player.received.iter().any(|message| {
                matches!(message, ServerMessage::ClassChanged { id, class } if *id == own && *class == offered)
            })
        })
        .await;
        assert!(player.sent.borrow().iter().any(|request| {
            *request
                == ClientMessage::ClassChange {
                    npc: 0,
                    class: offered,
                }
        }));
        assert_eq!(
            player.entity(own).player.map(|own| own.class),
            Some(offered),
            "nation {nation}"
        );
        drop(player);
    }
    timeout(WAIT, server.shutdown()).await.unwrap().unwrap();
}
