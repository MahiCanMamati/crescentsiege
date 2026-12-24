//! T-REF-02 through the developer CLI, real transport, and off-screen renderer.

use std::{collections::BTreeMap, fs, path::Path, process::Output};

use cs_formats::{layout, strings};
use cs_profile::ProfileSource;
use cs_render::passes::categories::WorldCategory;
use cs_storage::{CharacterState, GmLevel, InventorySlot, ItemInstance, ItemPlace, NewCharacter};

use crate::fixture;

const ACCOUNT: &str = "ReplayFixture";
const PLAYER: &str = "ReplayWalker";
const MANIFEST: &str = r#"
id = "synthetic-walk"
kind = "session"
viewport = { width = 1024, height = 768 }

[session]
rate = 20
steps = "steps.toml"
video = "frames/frame-%05d.png"

[session.start]
account = { name = "ReplayFixture", password = "SyntheticTest9!", world = 1 }
character = { name = "ReplayWalker", race = 1, class = 1, level = 1, zone = 1, position = [5, 0, 5], heading = 0 }
time_of_day = "12:00"

[tolerance]
channel = 8
within = 0.99
mean = 2
reason = "Allow small changes from live server sampling"
"#;

const STEPS: &str = r#"
[session]
rate = 20

[[step]]
t = 0.2
action = "mark"
name = "arrival"
kind = "still"
settle = 0
[[step]]
t = 0.3
action = "click"
x = 0
y = 0
control = "task_bar.base_task01/base_right/btn_00"
hold = 0.2
[[step]]
t = 0.55
action = "mark"
name = "inventory-open"
[[step]]
t = 0.6
action = "click"
x = 0
y = 0
control = "task_bar.base_task01/base_right/btn_00"
[[step]]
t = 0.75
action = "mark"
name = "inventory-closed"
[[step]]
t = 0.9
action = "key"
name = "W"
hold = 0.35
[[step]]
t = 0.95
action = "mark"
name = "walk"
kind = "motion"
settle = 0.3
[[step]]
t = 1.45
action = "key"
name = "F"
[[step]]
t = 1.65
action = "mark"
name = "key-action"
[[step]]
t = 1.75
action = "drag"
x1 = 350
y1 = 400
x2 = 650
y2 = 400
button = "right"
duration = 1
[[step]]
t = 2.85
action = "mark"
name = "after-drag"
kind = "still"
settle = 0
"#;

const CHECKPOINTS: &str = "name,t,frame,kind,settle,draw_rate\n\
arrival,0.2,4,still,0,20\n\
inventory-open,0.55,11,still,0,20\n\
inventory-closed,0.75,15,still,0.05,20\n\
walk,0.95,19,motion,0.3,20\n\
key-action,1.65,33,still,0.05,20\n\
after-drag,2.85,57,still,0,20\n";

fn fixture_files(files: &mut BTreeMap<String, Vec<u8>>, moved: bool) {
    for (id, bytes) in cs_testdata::build_files().unwrap() {
        if ["characters/", "textures/", "meshes/", "shapes/", "environment/"]
            .iter()
            .any(|prefix| id.starts_with(prefix))
        {
            files.insert(id, bytes);
        }
    }
    let hud_settings = cs_testdata::hud::HUD
        .lines()
        .filter(|line| !line.starts_with("exp.bonus_effects") && !line.starts_with("alerts.sounds"))
        .collect::<Vec<_>>()
        .join("\n");
    let hud = cs_testdata::hud::source(&hud_settings, false).unwrap();
    for prefix in ["ui/", "strings/", "profile/", "audio/"] {
        for id in hud.list(prefix).unwrap() {
            if matches!(
                id.as_str(),
                "profile/profile.toml" | "profile/effects.toml" | "profile/front/front.toml"
            ) {
                continue;
            }
            let bytes = hud.read(&id, cs_profile::MAX_FILE_BYTES).unwrap();
            if let Some(file) = id
                .strip_prefix("strings/en/")
                .and_then(|file| file.strip_suffix(".toml"))
            {
                let table = strings::parse_source("en", file, &bytes).unwrap();
                files.insert(
                    format!("strings/en/{file}.csstr"),
                    strings::write(&table).unwrap(),
                );
            } else {
                files.insert(id, bytes);
            }
        }
    }
    let texture = files.get("textures/rgba8_nomips.ktx2").unwrap().clone();
    for name in [
        "ui/mark.ktx2",
        "ui/gauge.ktx2",
        "ui/unlisted.ktx2",
        "ui/logo-1.ktx2",
        "ui/logo-2.ktx2",
        "ui/logo-3.ktx2",
        "ui/cursor-a.ktx2",
        "ui/click-a.ktx2",
        "ui/cursor-b.ktx2",
        "ui/click-b.ktx2",
        "ui/hud/placeholder.ktx2",
        "ui/hud/map-frame.ktx2",
        "ui/hud/map-button.ktx2",
        "ui/hud/map-slider.ktx2",
        "ui/hud/notice-left.ktx2",
        "ui/hud/notice-right.ktx2",
    ] {
        files.insert(name.into(), texture.clone());
    }
    files.insert(
        "tables/looks.toml".into(),
        br#"
[[row]]
id = 1
label = "ReplayWalker"
character = "characters/hero/hero.cschr"
body = 1
"#
        .to_vec(),
    );
    let manifest = files.get_mut("profile/profile.toml").unwrap();
    *manifest = std::str::from_utf8(manifest)
        .unwrap()
        .replace("\"logout\"", "\"logout\", \"hud\"")
        .into_bytes();
    let bindings = files.get_mut("profile/controls/bindings.toml").unwrap();
    bindings.extend(b"\n[[bind]]\naction = 'move_forward'\nkeys = ['KeyW']\n");
    let registry = files.get_mut(layout::registry::ASSET_ID).unwrap();
    if moved {
        let mut value: toml::Table = toml::from_slice(registry).unwrap();
        let place = toml::from_str::<toml::Table>("place = { centre = { offset = [20, 0] } }")
            .unwrap()
            .remove("place")
            .unwrap();
        value
            .get_mut("inventory")
            .and_then(toml::Value::as_table_mut)
            .unwrap()
            .insert("place".into(), place);
        *registry = toml::to_string(&value).unwrap().into_bytes();
    }
    let file = files.get_mut("ui/hud/inventory.cslayout").unwrap();
    let mut value = layout::read(file).unwrap();
    value.root.children.push(layout::LayoutNode {
        kind: layout::NodeKind::Image {
            texture: Some("textures/rgba8_nomips.ktx2".into()),
            uv: [0.0, 0.0, 1.0, 1.0],
            animated: false,
            fps: 0.0,
        },
        id: "panel".into(),
        rect: [0, 0, 160, 140],
        drag: None,
        role: 0,
        tooltip: None,
        sounds: Default::default(),
        resident: Default::default(),
        hidden: false,
        children: vec![],
    });
    *file = layout::write(&value).unwrap().into_bytes();
    opaque_window_backdrops(files);
}

/// An opaque colour behind each synthetic HUD window.
const BACKDROP: [u8; 4] = [40, 44, 52, 255];
const BACKDROP_TEXTURE: &str = "ui/hud/backdrop.ktx2";

/// The task bar's region spans the 1024-pixel replay viewport, wider than its layout (HUD task bar).
const TASK_BAR_WIDTH: i32 = 1024;

/// The synthetic windows draw little of their own, so each window layout under `ui/hud/` and `ui/m10/` gets an opaque
/// image over its whole rectangle, behind its controls, for the reference frames to show; the window rectangles are
/// unchanged.
/// Layouts that already have one are left as they are, so fixtures that add windows can call this again.
fn opaque_window_backdrops(files: &mut BTreeMap<String, Vec<u8>>) {
    use cs_formats::texture::{
        self, ColorSpace, Payload, PixelFormat, Supercompression, TextureInfo, TextureShape, WriteTexture,
    };

    let backdrop = texture::write(&WriteTexture {
        info: TextureInfo {
            width: 1,
            height: 1,
            shape: TextureShape::D2,
            payload: Payload::Native(PixelFormat::Rgba8),
            color_space: ColorSpace::Srgb,
            color_primaries: 1,
            premultiplied_alpha: false,
            metadata: Default::default(),
        },
        supercompression: Supercompression::None,
        levels: &[&BACKDROP],
        global_data: &[],
    })
    .unwrap();
    files.insert(BACKDROP_TEXTURE.into(), backdrop);
    for (id, file) in files.iter_mut() {
        if !((id.starts_with("ui/hud/") || id.starts_with("ui/m10/")) && id.ends_with(".cslayout")) {
            continue;
        }
        let mut value = layout::read(file).unwrap();
        if value.root.children.iter().any(|child| child.id == "backdrop") {
            continue;
        }
        let [left, top, right, bottom] = value.root.rect;
        let width = if id == "ui/hud/task_bar.cslayout" {
            TASK_BAR_WIDTH
        } else {
            right - left
        };
        value.root.children.insert(
            0,
            layout::LayoutNode {
                kind: layout::NodeKind::Image {
                    texture: Some(BACKDROP_TEXTURE.into()),
                    uv: [0.0, 0.0, 1.0, 1.0],
                    animated: false,
                    fps: 0.0,
                },
                id: "backdrop".into(),
                rect: [0, 0, width, bottom - top],
                drag: None,
                role: 0,
                tooltip: None,
                sounds: Default::default(),
                resident: Default::default(),
                hidden: false,
                children: vec![],
            },
        );
        *file = layout::write(&value).unwrap().into_bytes();
    }
}

async fn run(input: &Path, output: &Path, record: bool, moved: bool, coords: &str) -> Output {
    let (temp, server) = fixture::server_with_files(|files| {
        fixture_files(files, moved);
        let hud = files.get_mut(cs_profile::engine::hud::FILE).unwrap();
        *hud = std::str::from_utf8(hud)
            .unwrap()
            .replace("coords.z_sign = 1", coords)
            .into_bytes();
    })
    .await;
    fixture::seed_with_gm(
        &server,
        ACCOUNT,
        PLAYER,
        [5.0, 0.0, 5.0],
        [100, 20],
        GmLevel::GameMaster,
    )
    .await;
    run_against(&server, temp.path(), input, output, record).await
}

/// Runs the session at `input` against the test's own `server`, whose files are under `server_root`, as
/// [`fixture::server_with_files`] wrote them.
async fn run_against(
    server: &cs_server::server::Server,
    server_root: &Path,
    input: &Path,
    output: &Path,
    record: bool,
) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_cs-client"));
    command
        .arg("--dev")
        .arg("--run-session")
        .arg(input)
        .arg("--server")
        .arg(server.login_addr().unwrap().to_string())
        .arg("--content")
        .arg(server_root.join("content/channels/live.release"))
        .arg("--report")
        .arg(output);
    if record {
        command.arg("--record");
    }
    tokio::task::spawn_blocking(move || command.output())
        .await
        .unwrap()
        .unwrap()
}

fn describe(output: &Output) -> String {
    format!(
        "{}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[tokio::test]
async fn gm_002_external_capture_sends_displayed_z_at_full_precision() {
    let temp = tempfile::tempdir().unwrap();
    let template = temp.path().join("template");
    fs::create_dir(&template).unwrap();
    let manifest = MANIFEST
        .replace("[session.start]", "[session.start]\nscreen = 'character_select'")
        .replace("[5, 0, 5]", "[6.125, 0, 8.123456]");
    fs::write(template.join("capture.toml"), manifest).unwrap();
    fs::write(
        template.join("steps.toml"),
        r#"
[[step]]
t = 0.1
action = "key"
name = "Enter"
[[step]]
t = 1.0
action = "arrive"
what = "world"
[[step]]
t = 1.5
action = "mark"
name = "arrival"
"#,
    )
    .unwrap();
    fs::write(
        template.join("checkpoints.csv"),
        "name,t,frame,kind,settle,draw_rate\narrival,1.5,30,still,0,20\n",
    )
    .unwrap();

    for (case, setting, expected) in [
        ("default", "", "goto 1 6.125 8.123456"),
        ("negative", "coords.z_sign = -1", "goto 1 6.125 -8.123456"),
    ] {
        let recorded = temp.path().join(case);
        let output = run(&template, &recorded, true, false, setting).await;
        assert!(output.status.success(), "{}", describe(&output));
        let input = recorded.join("session/synthetic-walk");
        let traffic = fs::read_to_string(input.join("traffic.csv")).unwrap();
        let commands: Vec<_> = traffic
            .lines()
            .filter(|line| line.contains(",out,GmCommand,") && line.contains("goto "))
            .collect();
        assert_eq!(commands.len(), 1, "{traffic}");
        assert!(
            commands.first().unwrap().contains(&format!("\"\"{expected}\"\"")),
            "{traffic}"
        );
        assert!(
            traffic.lines().any(|line| line.contains(",in,GmResult,")
                && line.contains("ok: true")
                && line.contains("teleported to zone 1")),
            "{traffic}"
        );
    }
}

#[tokio::test]
async fn t_ref_02_records_and_replays_a_live_session_with_named_windows() {
    // T-REF-03 also exercises held clicks, timed right drags and mark metadata.
    let temp = tempfile::tempdir().unwrap();
    let template = temp.path().join("template");
    fs::create_dir(&template).unwrap();
    fs::write(template.join("capture.toml"), MANIFEST).unwrap();
    fs::write(template.join("steps.toml"), STEPS).unwrap();
    fs::write(template.join("checkpoints.csv"), CHECKPOINTS).unwrap();
    let recorded = temp.path().join("recorded");
    let output = run(&template, &recorded, true, false, "").await;
    assert!(output.status.success(), "{}", describe(&output));
    let input = recorded.join("session/synthetic-walk");
    let traffic = fs::read_to_string(input.join("traffic.csv")).unwrap();
    assert!(traffic.contains("MoveInput"), "{traffic}");
    let report = temp.path().join("report");
    let output = run(&input, &report, false, false, "").await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("synthetic-walk/summary.json")).unwrap()).unwrap();
    let checkpoints = summary["checkpoints"].as_array().unwrap();
    assert_eq!(checkpoints.len(), 6);
    assert!(
        checkpoints
            .iter()
            .all(|checkpoint| checkpoint["status"] == "passed"),
        "{summary}"
    );
    assert!(
        checkpoints[1]["frames"][0]["regions"]["inventory"].is_object(),
        "{summary}"
    );
    assert!(
        checkpoints[2]["frames"][0]["regions"]["inventory"].is_null(),
        "{summary}"
    );
    assert!(
        checkpoints[3]["frames"].as_array().unwrap().len() > 1,
        "{summary}"
    );
    let arrival = &checkpoints[0]["frames"][0];
    assert!(arrival["regions"]["sky"].is_object(), "{arrival}");
    assert!(arrival["regions"]["terrain"].is_object(), "{arrival}");

    // Edit only reference pixels the unmodified replay identified as sky.
    let categories = image::open(report.join("synthetic-walk/arrival/categories.png"))
        .unwrap()
        .into_rgba8();
    let frame = input.join(arrival["file"].as_str().unwrap());
    let mut stock = image::open(&frame).unwrap().into_rgba8();
    assert_eq!(stock.dimensions(), categories.dimensions());
    let mut changed_pixels = 0;
    for (pixel, category) in stock.pixels_mut().zip(categories.pixels()) {
        if category.0 == WorldCategory::Sky.colour() {
            for channel in &mut pixel.0[..3] {
                *channel ^= 0x80;
            }
            changed_pixels += 1;
        }
    }
    assert!(changed_pixels > 0);
    stock.save(&frame).unwrap();

    let changed = temp.path().join("changed");
    let output = run(&input, &changed, false, true, "").await;
    assert!(!output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(changed.join("synthetic-walk/summary.json")).unwrap()).unwrap();
    let sky = &summary["checkpoints"][0]["frames"][0]["regions"]["sky"];
    assert_eq!(sky["passed"], false, "{sky}");
    assert!(sky["score"].as_f64().unwrap() > 0.9, "{sky}");
    assert_eq!(
        summary["checkpoints"][0]["frames"][0]["regions"]["terrain"]["passed"],
        true
    );
    assert!(
        summary["largest_differences"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| {
                row["checkpoint"] == "arrival" && row["region"] == "sky" && row["passed"] == false
            }),
        "{summary}"
    );
    assert!(
        summary["largest_differences"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| {
                row["checkpoint"] == "inventory-open"
                    && row["region"] == "inventory"
                    && row["passed"] == false
            }),
        "{summary}"
    );
}

const SEEDED_START: &str = r#"
account = { name = "ReplayFixture", password = "SyntheticTest9!", world = 1 }
time_of_day = "12:00"
weather = [{ t = 0, type = 1, amount = 10 }, { t = 0.3, type = 1, amount = 25 }]
camera = { yaw = 0, pitch = 25, distance = 6 }
hotkey_page = 2
hotkeys = [{ page = 2, slot = 1, skill = 300 }]

[character]
name = "ReplayWalker"
race = 1
class = 1
level = 2
zone = 2
position = [8.25, 0, 7.5]
heading = 235
money = 42
bag = [[5, 1001, 1]]
equipment = [["right_hand", 1001]]
skill_points = { tactics = 1 }
skills = [300, 301]
"#;

const SEEDED_STEPS: &str = r#"
[[step]]
t = 0.2
action = "key"
name = "1"

[[step]]
t = 0.35
action = "click"
x = 0
y = 0
control = "task_bar.base_task01/base_right/btn_00"

[[step]]
t = 0.5
action = "mark"
name = "image"
"#;

fn seeded_files(files: &mut BTreeMap<String, Vec<u8>>) {
    fixture_files(files, false);
    let raw = files.get_mut(layout::registry::ASSET_ID).unwrap();
    let mut registry = toml::from_slice::<toml::Table>(raw).unwrap();
    registry.insert(
        "hotkeys".into(),
        toml::Value::Table(toml::Table::from_iter([
            ("layout".into(), "ui/hud/inventory.cslayout".into()),
            ("place".into(), "centre".into()),
        ])),
    );
    *raw = toml::to_string(&registry).unwrap().into_bytes();
    files.insert(
        "tables/skill_pages.toml".into(),
        br#"
[[row]]
id = 1
key = "tactics"
"#
        .to_vec(),
    );
    files.insert(
        "tables/skills.toml".into(),
        br#"
[[row]]
id = 300
name = "skill.synthetic"
page = 1
required = 1
aim = "self"
affects = "self"

[[row]]
id = 301
name = "skill.synthetic_locked"
page = 1
required = 2
"#
        .to_vec(),
    );
    files.get_mut("profile/controls/bindings.toml").unwrap().extend(
        b"
[[bind]]
action = 'hotkey:1'
keys = ['Digit1']
",
    );
}

const SEEDED_ICON: [u8; 4] = [255, 0, 255, 255];

fn seeded_inventory_files(files: &mut BTreeMap<String, Vec<u8>>) {
    use cs_formats::texture::{
        self, ColorSpace, Payload, PixelFormat, Supercompression, TextureInfo, TextureShape, WriteTexture,
    };

    let file = files.get_mut(layout::registry::ASSET_ID).unwrap();
    let mut registry: toml::Table = toml::from_slice(file).unwrap();
    let place = toml::from_str::<toml::Table>("place = { centre = { offset = [200, 0] } }")
        .unwrap()
        .remove("place")
        .unwrap();
    registry
        .get_mut("inventory")
        .and_then(toml::Value::as_table_mut)
        .unwrap()
        .insert("place".into(), place);
    *file = toml::to_string(&registry).unwrap().into_bytes();
    let file = files.get_mut("ui/hud/inventory.cslayout").unwrap();
    let mut inventory = layout::read(file).unwrap();
    let panel = inventory.root.children.first().unwrap().clone();
    for (id, kind, rect) in [("gear4", 1, [10, 10, 30, 30]), ("bag5", 2, [40, 10, 60, 30])] {
        let mut cell = panel.clone();
        cell.id = id.into();
        cell.rect = rect;
        cell.kind = layout::NodeKind::Area {
            area_kind: layout::AreaKind::Number(kind),
        };
        inventory.root.children.push(cell);
    }
    *file = layout::write(&inventory).unwrap().into_bytes();
    files.insert(
        "tables/inventory_areas.toml".into(),
        br#"
[[row]]
id = 4
key = "worn"
kind = "worn"

[[row]]
id = 7
key = "bag"
kind = "bag"
size = 8
"#
        .to_vec(),
    );
    files.insert(
        "profile/ui/items.toml".into(),
        br#"
[iwn]
area_kinds = [
    { window = "inventory", kind = 1, role = "inv", area = 4, slots = { "4" = 0 } },
    { window = "inventory", kind = 2, role = "inv", area = 7 },
]
"#
        .to_vec(),
    );
    let item_strings = strings::parse_source(
        "en",
        "items",
        br#"
"items.cannot_equip" = "Cannot equip this item."
"items.destroy_confirm" = "Destroy this item?"
"items.count.quantity" = "Quantity"
"#,
    )
    .unwrap();
    files.insert(
        "strings/en/items.csstr".into(),
        strings::write(&item_strings).unwrap(),
    );
    let items = files.get_mut("tables/items.toml").unwrap();
    *items = std::str::from_utf8(items)
        .unwrap()
        .replace("id = 1001", "id = 1001\nicon = 'textures/seeded_icon.ktx2'")
        .into_bytes();
    let icon = texture::write(&WriteTexture {
        info: TextureInfo {
            width: 1,
            height: 1,
            shape: TextureShape::D2,
            payload: Payload::Native(PixelFormat::Rgba8),
            color_space: ColorSpace::Srgb,
            color_primaries: 1,
            premultiplied_alpha: false,
            metadata: Default::default(),
        },
        supercompression: Supercompression::None,
        levels: &[&SEEDED_ICON],
        global_data: &[],
    })
    .unwrap();
    files.insert("textures/seeded_icon.ktx2".into(), icon);
}

async fn capture_cli(mode: &str, input: &Path, release: &Path, report: &Path, extra: &[&str]) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_cs-client"));
    command
        .arg("--dev")
        .arg(mode)
        .arg(input)
        .arg("--content")
        .arg(release)
        .arg("--report")
        .arg(report)
        .args(extra);
    tokio::task::spawn_blocking(move || command.output())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn ref_030_embedded_arrival_opens_notice_only_with_authored_lines() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, |files| fixture_files(files, false), &BTreeMap::new());
    let root = fixture.path().join("reference");
    let sessions = [
        ("with-notices", "notices = ['Welcome', '#Event', 'Today']", true),
        ("without-notices", "", false),
    ];
    for (id, notices, _) in sessions {
        let folder = root.join("session").join(id);
        fs::create_dir_all(folder.join("frames")).unwrap();
        fs::write(
            folder.join("capture.toml"),
            format!(
                r#"
id = "{id}"
kind = "session"
[session]
rate = 20
steps = "steps.toml"
video = "frames/frame-%05d.png"
[session.start]
character = {{ race = 1, class = 1, level = 1, zone = 1, position = [5, 0, 5], heading = 0 }}
{notices}
[tolerance]
channel = 255
within = 1
mean = 255
reason = "Check which windows open on arrival"
"#
            ),
        )
        .unwrap();
        fs::write(
            folder.join("steps.toml"),
            "[[step]]\nt = 0\naction = 'mark'\nname = 'arrival'\n",
        )
        .unwrap();
        fs::write(
            folder.join("checkpoints.csv"),
            "name,t,frame,kind,settle,draw_rate\narrival,0,0,still,0,20\n",
        )
        .unwrap();
        fs::write(folder.join("frames.csv"), "file,t\nframes/frame-00000.png,0\n").unwrap();
        fs::write(folder.join("traffic.csv"), "t,direction,message,fields,bundled\n").unwrap();
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join("frames/frame-00000.png"))
            .unwrap();
    }

    let report = fixture.path().join("report");
    let release = content.join("channels/live.release");
    let output = capture_cli("--run-captures", &root, &release, &report, &[]).await;
    assert!(output.status.success(), "{}", describe(&output));
    for (id, _, expected) in sessions {
        let summary: serde_json::Value =
            serde_json::from_slice(&fs::read(report.join(id).join("summary.json")).unwrap()).unwrap();
        let windows = summary["checkpoints"][0]["frames"][0]["windows"]
            .as_array()
            .unwrap();
        assert_eq!(
            windows.iter().any(|window| window["name"] == "notice"),
            expected,
            "{summary}"
        );
    }
}

#[tokio::test]
async fn t_ref_02_replays_recorded_manifest_shape() {
    // T-REF-03 reads the recorded frame layout; every pixel of every checkpoint is scored (Q-1978).
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            seeded_files(files);
            let text = strings::parse_source(
                "en",
                "replay",
                br#"
replay.nation = "nation_a"
replay.training = "Training"
"#,
            )
            .unwrap();
            files.insert("strings/en/replay.csstr".into(), strings::write(&text).unwrap());
            files.insert(
                "tables/skill_trees.toml".into(),
                br#"
[[row]]
id = 1
label = "replay.training"
page = 1
"#
                .to_vec(),
            );
            files.insert(
                "tables/nations.toml".into(),
                br#"[[row]]
id = 1
name = "replay.nation"
select_scene = "profile/front/scenes/replay.toml"
"#
                .to_vec(),
            );
            files.insert(
                "profile/front/scenes/replay.toml".into(),
                (0..3).map(|index| format!("[[slots]]\nindex = {index}\nposition = [0, 0, 0]\nheading = 0\ncreate_heading = 0\nspot_from = [0, 1, 0]\n")).collect::<String>().into_bytes(),
            );
        },
        &BTreeMap::new(),
    );
    let reference = fixture.path().join("reference");
    let session = reference.join("session/example");
    for subdir in ["csv", "frames"] {
        fs::create_dir_all(session.join(subdir)).unwrap();
    }
    // Keep the recorded field shapes and replace placeholders with valid synthetic content and timings.
    let manifest = include_str!("../fixtures/session-manifest-shape.toml")
        .lines()
        .map(|line| {
            if line.starts_with("skills =") {
                "skills = [300, 301]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .replace("rate = 1\n", "rate = 20\n")
        .replace("zone_row = 1", "zone_row = 99")
        .replace("t = 1.5", "t = 0.0")
        .replace(
            "{ page = 1, slot = 1, skill = 1 }, { page = 1, slot = 1, skill = 1 }",
            "{ page = 1, slot = 1, skill = 300 }, { page = 1, slot = 2, skill = 301 }",
        )
        .replace("[[0, 1, 9999], [1, 1, 5]]", "[[0, 1001, 1], [1, 2001, 1]]")
        .replace("[0.0, 0.0, 0.0]", "[5.0, 0.0, 5.0]")
        .replace(
            "[[\"upper\", 1], [\"hands\", 1]]",
            "[[\"right_hand\", 1001], [\"back\", 2001]]",
        )
        .replace("tree_a = 1", "Training = 1")
        .replace(
            "[settings]\n",
            "[settings]\n\"input.bindings\" = { move_forward = [\"KeyW\"] }\n",
        )
        .replace("resolution = [1, 1]", "resolution = [1024, 768]")
        .replace("view_distance = 1", "view_distance = 256")
        .replace("effect_distance = 1", "effect_distance = 32")
        .replace("window_mode = \"text\"", "window_mode = \"windowed\"")
        .replace("cursor = \"text\"", "cursor = \"system\"")
        .replace("\"checkpoints.csv\"", "\"csv/marks.csv\"")
        .replace("\"traffic.csv\"", "\"csv/messages.csv\"")
        .replace("\"frames.csv\"", "\"csv/times.csv\"")
        .replace("[15.0, 104.0]", "[0.1, 0.2]");
    let (start, end) = manifest.rsplit_once("\nname = \"text\"").unwrap();
    let manifest = format!(
        "{start}\nname = \"outside\"{end}\n[tolerance]\nchannel = 255\nwithin = 1.0\nmean = 255\nreason = 'Measure every pixel against a synthetic image'\n"
    ).replacen("\nname = \"text\"", "\nname = \"inside\"", 1);
    fs::write(session.join("capture.toml"), manifest).unwrap();
    fs::write(
        session.join("steps.toml"),
        r#"
[[step]]
t = 0.2
action = "mark"
name = "inside"
[[step]]
t = 0.4
action = "mark"
name = "outside"
"#,
    )
    .unwrap();
    fs::write(
        session.join("csv/marks.csv"),
        concat!(
            "name,t,frame,kind,settle,draw_rate\n",
            "inside,0.2,4,still,0,20\n",
            "outside,0.4,8,still,0,20\n",
        ),
    )
    .unwrap();
    fs::write(
        session.join("csv/messages.csv"),
        "t,direction,message,fields,bundled\n",
    )
    .unwrap();
    fs::write(
        session.join("csv/times.csv"),
        "frame,t,grab,recorded_frame\n4,0.2,0.21,5\n8,0.4,0.41,9\n",
    )
    .unwrap();
    for index in [4, 8] {
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(session.join(format!("frames/frame-{index:05}.png")))
            .unwrap();
    }

    let report = fixture.path().join("report");
    let release = content.join("channels/live.release");
    let output = capture_cli("--run-captures", &reference, &release, &report, &[]).await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("example/summary.json")).unwrap()).unwrap();
    let checkpoints = &summary["checkpoints"];
    let inside = &checkpoints[0]["frames"][0];
    let outside = &checkpoints[1]["frames"][0];
    assert_eq!(checkpoints[0]["status"], "passed", "{summary}");
    assert_eq!(checkpoints[1]["status"], "passed", "{summary}");
    for frame in [inside, outside] {
        assert_eq!(frame["total"]["pixels"].as_u64(), Some(1024 * 768), "{summary}");
        assert!(frame.get("mask_reasons").is_none(), "{summary}");
    }
    let notes = summary["setup_notes"].as_array().unwrap();
    for field in ["tree_b", "custom.sound_duplicate"] {
        assert!(
            notes.iter().any(|note| note.as_str().unwrap().contains(field)),
            "{summary}"
        );
    }
    for field in [
        "Training",
        "skill 300",
        "wanted money",
        "wanted bag slot",
        "input.bindings",
        "audio.music",
        "video.shadows",
    ] {
        assert!(
            !notes.iter().any(|note| note.as_str().unwrap().contains(field)),
            "{summary}"
        );
    }
}

#[tokio::test]
async fn t_ref_02_replays_storage_seed_and_ref_020a_single_capture() {
    let fixture = tempfile::tempdir().unwrap();
    let template = fixture.path().join("template");
    fs::create_dir(&template).unwrap();
    let manifest = format!(
        r#"
id = "seeded-walk"
kind = "session"
viewport = {{ width = 1024, height = 768 }}
[session]
rate = 60
steps = "steps.toml"
video = "frames/frame-%05d.png"
[session.start]
{start}
"#,
        start = SEEDED_START.replace("[character]", "[session.start.character]")
    );
    fs::write(template.join("capture.toml"), manifest).unwrap();
    fs::write(template.join("steps.toml"), SEEDED_STEPS).unwrap();
    fs::write(
        template.join("checkpoints.csv"),
        "name,t,frame,kind,settle,draw_rate
image,0.5,30,still,0,60
",
    )
    .unwrap();

    let (content, server) = fixture::server_with_files(|files| {
        seeded_files(files);
        seeded_inventory_files(files);
    })
    .await;
    let storage = server.storage();
    let serials = storage.reserve_item_serials(1).unwrap().await.unwrap();
    let inventory = [(4, 0), (7, 5)]
        .into_iter()
        .zip(serials)
        .map(|((area, index), serial)| InventorySlot {
            place: ItemPlace { area, index },
            item: ItemInstance {
                serial: (1 << 48) | serial,
                item: 1001,
                count: 1,
                durability: 0,
                state: 0,
                expires: None,
                props: vec![],
            },
        })
        .collect::<Vec<_>>();
    assert_eq!(inventory.len(), 2);
    fixture::seed_character(
        &server,
        ACCOUNT,
        GmLevel::GameMaster,
        NewCharacter {
            account_id: cs_storage::AccountId(0),
            world: 1,
            slot: 0,
            name: PLAYER.into(),
            nation: 1,
            race: 1,
            class: 1,
            appearance: vec![0, 0],
            state: CharacterState {
                zone: 2,
                position: [8.25, 0.0, 7.5],
                heading: 125_f32.to_radians(),
                level: 2,
                hp: u32::MAX,
                mp: u32::MAX,
                money: 42,
                skill_points: BTreeMap::from([(1, 1)]),
                inventory: inventory.into(),
                ..Default::default()
            },
        },
    )
    .await;

    let release = content.path().join("content/channels/live.release");
    let reference = fixture.path().join("reference");
    let output = capture_cli(
        "--run-session",
        &template,
        &release,
        &reference,
        &["--server", &server.login_addr().unwrap().to_string(), "--record"],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let session = reference.join("session/seeded-walk");
    let traffic = fs::read_to_string(session.join("traffic.csv")).unwrap();
    assert!(
        traffic
            .lines()
            .any(|line| line.contains(",out,SkillCast,") && line.contains("300")),
        "{traffic}\n{}",
        fs::read_to_string(session.join("recording.json")).unwrap()
    );
    assert!(
        traffic
            .lines()
            .any(|line| line.starts_with("0.300000000,out,GmCommand,") && line.contains("weather 1 25")),
        "{traffic}"
    );

    let single = reference.join("hud/synthetic-still");
    let no_setup = reference.join("windows/missing-setup");
    let screenshot = "kind = 'screenshot'
viewport = { width = 1024, height = 768 }";
    for folder in [&single, &no_setup] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("capture.toml"), screenshot).unwrap();
    }
    fs::write(
        single.join("start.toml"),
        // Q-1730: `premium` is recorded state; the replay notes it and does not seed it.
        format!(
            "premium = 5
{SEEDED_START}"
        ),
    )
    .unwrap();
    fs::write(single.join("steps.toml"), SEEDED_STEPS).unwrap();
    let frames = fs::read_to_string(session.join("frames.csv")).unwrap();
    let (still, _) = frames.lines().last().unwrap().split_once(',').unwrap();
    fs::copy(session.join(still), single.join("image.png")).unwrap();

    let report = fixture.path().join("report");
    let output = capture_cli("--run-captures", &reference, &release, &report, &[]).await;
    assert!(output.status.success(), "{}", describe(&output));
    let load = |name: &str| -> serde_json::Value {
        serde_json::from_slice(&fs::read(report.join(name)).unwrap()).unwrap()
    };
    let suite = load("report.json");
    assert_eq!(
        (suite["passed"].as_u64(), suite["skipped"].as_u64()),
        (Some(2), Some(1)),
        "{suite}"
    );
    assert_eq!(suite["captures"][2]["reason"], "no setup");
    for id in ["seeded-walk", "synthetic-still"] {
        let summary = load(&format!("{id}/summary.json"));
        assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
        assert_eq!(summary["checkpoints"][0]["name"], "image");
        let notes = summary["setup_notes"].as_array().unwrap();
        assert!(
            notes
                .iter()
                .any(|note| note.as_str().unwrap().contains("skill 301 is not learned")),
            "{summary}"
        );
        assert_eq!(
            notes
                .iter()
                .any(|note| note == "premium 5 is recorded state and is not seeded (Q-1730)"),
            id == "synthetic-still",
            "{summary}"
        );
        for field in [
            "skill 300",
            "wanted zone",
            "wanted heading",
            "wanted money",
            "wanted bag slot",
        ] {
            assert!(
                !notes.iter().any(|note| note.as_str().unwrap().contains(field)),
                "{summary}"
            );
        }
        let actual = image::open(report.join(id).join("image/actual.png"))
            .unwrap()
            .into_rgba8();
        let windows = summary["checkpoints"][0]["frames"][0]["windows"]
            .as_array()
            .unwrap();
        let inventory = windows
            .iter()
            .find(|window| window["name"] == "inventory")
            .unwrap();
        let [left, top, _, _]: [u32; 4] = serde_json::from_value(inventory["rect"].clone()).unwrap();
        let icons = [20, 50].map(|x| actual.get_pixel(left + x, top + 20).0);
        assert_eq!(icons, [SEEDED_ICON; 2], "{id}: worn and bag cells");
    }
    let ui = load("synthetic-still/summary.json");
    assert!(
        ui["checkpoints"][0]["frames"][0]["regions"]["world"].is_null(),
        "{ui}"
    );
}

/// REF-017 (Q-2098, Q-2100): a capture larger than 1024 × 768 with `start.toml` and `steps.toml` replays its steps at
/// its own viewport, a plain `move` at its recorded pixel, and is never scored by pixels: it reports `replayed`, counted
/// apart from passed, skipped and failed, when every window its `windows` lists is open at each mark, though every
/// pixel of its reference differs; a listed window closed at a mark fails it, naming the window and the mark.
#[tokio::test]
async fn ref_017_larger_setup_capture_is_replayed_with_its_listed_windows_open() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, |files| fixture_files(files, false), &BTreeMap::new());
    let root = fixture.path().join("reference");
    for (id, windows) in [
        ("wide-open", "['task_bar']"),
        ("wide-closed", "['task_bar', 'inventory']"),
    ] {
        let folder = root.join("hud").join(id);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("capture.toml"),
            format!(
                "id = '{id}'\nkind = 'screenshot'\nwindows = {windows}\nviewport = {{ width = 1920, height = 1080 }}\n"
            ),
        )
        .unwrap();
        fs::write(
            folder.join("start.toml"),
            "character = { name = 'WideWalker', race = 1, class = 1, level = 1, zone = 1, position = [12, 0, 12], heading = 0 }\n",
        )
        .unwrap();
        fs::write(
            folder.join("steps.toml"),
            "[[step]]\nt = 0.2\naction = 'move'\nx = 1500\ny = 900\n[[step]]\nt = 0.5\naction = 'mark'\nname = 'image'\n",
        )
        .unwrap();
        // Every pixel far from anything the client draws.
        image::RgbaImage::from_fn(1920, 1080, |x, y| {
            let on = (x / 3 + y / 5) % 2 == 0;
            image::Rgba(if on { [255, 0, 255, 255] } else { [0, 255, 0, 255] })
        })
        .save(folder.join("image.png"))
        .unwrap();
    }
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(!output.status.success(), "{}", describe(&output));
    let suite: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("report.json")).unwrap()).unwrap();
    assert_eq!(
        (
            suite["replayed"].as_u64(),
            suite["passed"].as_u64(),
            suite["failed"].as_u64(),
            suite["skipped"].as_u64()
        ),
        (Some(1), Some(0), Some(1), Some(0)),
        "{suite}"
    );
    let entry = |id: &str| {
        suite["captures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap_or_else(|| panic!("{id}: {suite}"))
            .clone()
    };
    assert_eq!(entry("wide-open")["status"], "replayed", "{suite}");
    let closed = entry("wide-closed");
    assert_eq!(closed["status"], "failed", "{suite}");
    assert_eq!(
        closed["reason"], "listed window \"inventory\" is not open at mark \"image\" (REF-017, Q-2100)",
        "{suite}"
    );
    for id in ["wide-open", "wide-closed"] {
        assert!(!report.join(id).join("summary.json").exists(), "{suite}");
    }
}

#[tokio::test]
async fn t_ref_02_replays_timed_setup_and_each_listed_still() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            files.insert(
                "tables/npc_templates.toml".into(),
                fixture::M6_NPC_TEMPLATES.as_bytes().to_vec(),
            );
            files.insert("tables/npc_combat.toml".into(), b"[[row]]\nid = 1\nhp_max = 300\naggression = 'passive'\n[[row]]\nid = 2\nhp_max = 300\naggression = 'passive'\n".to_vec());
            // Q-1728: an `experience` event's `percent` takes the server's experience for the level.
            files.insert(
                "tables/levels.toml".into(),
                b"[[row]]\nlevel = 1\nexperience = 100\n[[row]]\nlevel = 2\nexperience = 200\n".to_vec(),
            );
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/timed-setup");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        r#"
id = "timed-setup"
kind = "sequence"
viewport = { width = 1024, height = 768 }
[tolerance]
channel = 255
within = 1
mean = 255
reason = "Verify that the synthetic setup reaches the marked stills"
[[frames]]
file = "notice.png"
t = 0.0
[[frames]]
file = "arrival.png"
t = 0.5
[[frames]]
file = "death.png"
t = 1.0
"#,
    )
    .unwrap();
    fs::write(folder.join("start.toml"), r#"
letters = [{ from = "Synthetic Sender", title = "Parcel", text = "Ready", coins = 10, read = true }]
character = { name = "ReplayWalker", race = 1, class = 1, race_name = "Synthetic", class_name = "Tester", level = 1, zone = 1, position = [12, 0, 12], heading = 0 }
party = { size = 2 }
clan = { grade = 3, role = "member" }
[[placements]]
id = "guard"
kind = "monster"
template = 1
ahead = 2
hold = true
[[placements]]
id = "companion"
kind = "player"
name = "Replay Friend"
ground = [13, 12]
party = true
friend = true
[[server_events]]
t = 0.05
event = "remote_turn"
entity = "guard"
heading = 90
[[server_events]]
t = 0.10
event = "release_npc"
entity = "guard"
[[server_events]]
t = 0.15
event = "notice_top"
text = "Synthetic replay notice"
[[server_events]]
t = 0.20
event = "experience"
amount = 10
[[server_events]]
t = 0.25
event = "experience"
percent = 50
notes = "half the bar"
[[server_events]]
t = 0.35
event = "remote_move"
entity = "companion"
x = 13.3
z = 12
speed = 1
kind = "move"
[[server_events]]
t = 0.70
event = "zone_change"
zone = 2
position = [15, 0, 15]
heading = 180
[[server_events]]
t = 1.4
event = "die"
"#).unwrap();
    fs::write(
        folder.join("steps.toml"),
        r#"
[[step]]
t = 0.60
action = "mark"
name = "notice"
[[step]]
t = 1.0
action = "arrive"
what = "zone"
[[step]]
t = 1.25
action = "mark"
name = "arrival"
[[step]]
t = 1.75
action = "mark"
name = "death"
"#,
    )
    .unwrap();
    for file in ["notice.png", "arrival.png", "death.png"] {
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join(file))
            .unwrap();
    }
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("timed-setup/summary.json")).unwrap()).unwrap();
    // Q-1768: the setup states no time_of_day, so the replay sets 12:00 and notes it; Q-1880: nor a cloud_offset;
    // Q-1802: the fixed seed. Q-1994: the zone change's `arrive` step notes the run's arrival.
    let (arrivals, notes): (Vec<_>, Vec<_>) = setup_notes(&summary)
        .into_iter()
        .partition(|note| note.starts_with("arrive step 2 (zone): the run drew its first zone frame at "));
    assert_eq!(
        notes,
        [
            "embedded server world.simulation_seed = 1592596482 (Q-1802)",
            "time_of_day not given: the replay sets 12:00 (Q-1768)",
            "cloud_offset not given: the replay sets [0, 0, 0, 0] at t = 0 (Q-1880)"
        ],
        "{summary}"
    );
    assert_eq!(arrivals.len(), 1, "{summary}");
    for (checkpoint, name) in summary["checkpoints"]
        .as_array()
        .unwrap()
        .iter()
        .zip(["notice", "arrival", "death"])
    {
        assert_eq!(checkpoint["name"], name);
        assert_eq!(checkpoint["kind"], "still");
        assert_eq!(checkpoint["status"], "passed", "{checkpoint}");
        assert_eq!(checkpoint["frames"][0]["file"], format!("{name}.png"));
        assert!(
            checkpoint["frames"][0]["regions"]["world"].is_null(),
            "{checkpoint}"
        );
    }
    assert_eq!(summary["checkpoints"].as_array().unwrap().len(), 3);
}

/// NQS-061 (REF-020A): a setup that starts in a party forms it before the capture: the replay invites each placed
/// level-1 member in turn, at the server's `party.invite_interval` (the server ignores an inviter's invitations sent
/// closer together, without an answer), and waits for each member to join. A party of eight (seven placed members)
/// forms as a party of two does, and both captures are compared.
#[tokio::test]
async fn ref_020a_setup_party_of_eight_forms_before_the_capture() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, |files| fixture_files(files, false), &BTreeMap::new());
    let root = fixture.path().join("reference");
    for members in [1, 7] {
        let folder = root.join(format!("hud/party-{}", members + 1));
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("capture.toml"),
            r#"
kind = "screenshot"
viewport = { width = 1024, height = 768 }
[tolerance]
channel = 255
within = 1
mean = 255
reason = "Check that the setup's party forms before the capture"
"#,
        )
        .unwrap();
        let placements: String = (1..=members)
            .map(|n| {
                format!(
                    "[[session.start.placements]]\nid = \"member-{n}\"\nkind = \"player\"\nlevel = 1\n\
                     equipment = []\nparty = true\nwithin = 10.0\n"
                )
            })
            .collect();
        fs::write(
            folder.join("start.toml"),
            format!(
                "[session.start]\n[session.start.character]\nrace = 1\nclass = 1\nlevel = 1\n\
                 zone = 1\nposition = [12, 0, 12]\nheading = 0\n[session.start.party]\nsize = {}\n{placements}",
                members + 1
            ),
        )
        .unwrap();
        fs::write(
            folder.join("steps.toml"),
            "[[step]]\nt = 0.1\naction = \"mark\"\nname = \"image\"\n",
        )
        .unwrap();
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join("image.png"))
            .unwrap();
    }
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    for size in [2, 8] {
        let summary: serde_json::Value =
            serde_json::from_slice(&fs::read(report.join(format!("party-{size}/summary.json"))).unwrap())
                .unwrap();
        let checkpoints = summary["checkpoints"].as_array().unwrap();
        assert_eq!(checkpoints.len(), 1, "{summary}");
        assert_eq!(checkpoints[0]["status"], "passed", "{summary}");
    }
}

/// Q-1906 (REF-020A, NQP-060): a placed party member's `hp_fraction` and `mp_fraction` reach the party window: the
/// client's party row for it has those shares of its maximums, rounded down, so its bars are part-full, and the report
/// says what the row has. A member that leaves both out gets no note.
#[tokio::test]
async fn q1906_party_row_of_a_placed_member_shows_its_fractions() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, |files| fixture_files(files, false), &BTreeMap::new());
    let root = fixture.path().join("reference");
    let folder = root.join("hud/party-bars");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\n\
         within = 1\nmean = 255\nreason = 'The party rows are checked through the setup notes'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        "[session.start]\n[session.start.character]\nrace = 1\nclass = 1\nlevel = 1\nzone = 1\n\
         position = [12, 0, 12]\nheading = 0\n[session.start.party]\nsize = 3\n\
         [[session.start.placements]]\nid = \"mate\"\nkind = \"player\"\nname = \"Mate\"\nlevel = 1\n\
         equipment = []\nparty = true\nwithin = 10.0\nhp_fraction = 0.75\nmp_fraction = 0.25\n\
         [[session.start.placements]]\nid = \"other\"\nkind = \"player\"\nname = \"Other\"\nlevel = 1\n\
         equipment = []\nparty = true\nwithin = 10.0\n",
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.1\naction = \"mark\"\nname = \"image\"\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("party-bars/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
    let notes: Vec<_> = summary["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .filter(|note| note.contains("Q-1906"))
        .collect();
    assert_eq!(notes.len(), 1, "{summary}");
    let numbers: Vec<u32> = notes[0]
        .strip_prefix("placement \"mate\": the client's party row has HP ")
        .and_then(|rest| rest.strip_suffix(" (Q-1906)"))
        .unwrap_or_else(|| panic!("{}", notes[0]))
        .split([' ', '/'])
        .filter_map(|word| word.parse().ok())
        .collect();
    let [hp, hp_max, mp, mp_max] = numbers[..] else {
        panic!("{}", notes[0]);
    };
    // Part-full: the member enters at three quarters of the maximum HP and a quarter of the maximum MP, each rounded
    // down. The realm's rules may regenerate both between the party forming and the note, so the row holds at least
    // those values and stays below full.
    assert!(hp_max >= 4 && mp_max >= 4, "{}", notes[0]);
    assert!((hp_max * 3 / 4..hp_max).contains(&hp), "{}", notes[0]);
    assert!((mp_max / 4..mp_max).contains(&mp), "{}", notes[0]);
}

/// Q-1890 (REF-020A, NQP-065, NQP-066): a start whose `party.leader` names a placed member forms the party with that
/// member leading: it invites the character, whose client accepts as its invitation box's Yes button does, and then
/// the other member, who accepts. The client's party copy, built from the server's messages, lists the leader first
/// with the leader mark, then the character, then the later joiner, and the report says so. A start without a
/// `leader` keeps the character leading: its party forms as before, with no note.
#[tokio::test]
async fn q1890_start_party_led_by_a_placed_member_lists_the_leader_first() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, |files| fixture_files(files, false), &BTreeMap::new());
    let root = fixture.path().join("reference");
    let member = |id: &str, name: &str| {
        format!(
            "[[session.start.placements]]\nid = \"{id}\"\nkind = \"player\"\nname = \"{name}\"\nlevel = 1\n\
             equipment = []\nparty = true\nwithin = 10.0\n"
        )
    };
    for (id, party) in [
        ("led", "size = 3\nleader = \"mate\"\n"),
        ("default", "size = 3\n"),
    ] {
        let folder = root.join(format!("hud/{id}"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("capture.toml"),
            "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\n\
             within = 1\nmean = 255\nreason = 'The party is checked through the setup notes'\n",
        )
        .unwrap();
        fs::write(
            folder.join("start.toml"),
            format!(
                "[session.start]\n[session.start.character]\nname = \"{PLAYER}\"\nrace = 1\n\
                 class = 1\nlevel = 1\nzone = 1\nposition = [12, 0, 12]\nheading = 0\n[session.start.party]\n\
                 {party}{}{}",
                member("mate", "Mate"),
                member("other", "Other")
            ),
        )
        .unwrap();
        fs::write(
            folder.join("steps.toml"),
            "[[step]]\nt = 0.1\naction = \"mark\"\nname = \"image\"\n",
        )
        .unwrap();
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join("image.png"))
            .unwrap();
    }
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    for (id, note) in [
        (
            "led",
            Some(format!(
                "party.leader \"mate\" leads the start's party; the client lists [\"Mate\" (leader), \"{PLAYER}\", \
                 \"Other\"] (Q-1890)"
            )),
        ),
        ("default", None),
    ] {
        let summary: serde_json::Value =
            serde_json::from_slice(&fs::read(report.join(format!("{id}/summary.json"))).unwrap()).unwrap();
        assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
        let party: Vec<_> = summary["setup_notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter(|note| note.starts_with("party"))
            .collect();
        assert_eq!(party, note.as_slice(), "{id}: {summary}");
    }
}

/// REF-020A, REF-033: a placed player's `party_invite` and `trade_request` are its client's requests; the replay waits
/// until the character's client has the invitation box's `PartyInvited` and the trade request box's `TradeAsked`,
/// and the capture is compared.
#[tokio::test]
async fn ref_020a_placed_player_requests_reach_the_character_client() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, |files| fixture_files(files, false), &BTreeMap::new());
    let root = fixture.path().join("reference");
    let folder = root.join("hud/requests");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The requests are checked through the replay waiting for them'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        r#"
[session.start]
[session.start.character]
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
[[session.start.placements]]
id = "host"
kind = "player"
name = "Host"
ground = [13, 12]
[[session.start.server_events]]
t = 0.1
event = "party_invite"
from = "host"
[[session.start.server_events]]
t = 0.2
event = "trade_request"
from = "host"
"#,
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.5\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("requests/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
}

/// REF-020A, REF-033: a `dead` placement is a corpse before the capture starts; `die` of a placed NPC with the
/// character as its killer runs the zone's death path; `party_status` turns a placed party member's status layer on;
/// `quest_menu` sends a quest giver's list. The replay waits until the character's client has each death, the member's
/// `PartyStatus` and the quest list, and the capture is compared. A second `party_status` that changes nothing sends
/// nothing: it is skipped with a note, not waited for (Q-1749).
#[tokio::test]
async fn ref_020a_setup_hook_events_reach_the_character_client() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            for (path, text) in [
                (
                    "tables/npc_templates.toml",
                    "[[row]]\nid = 2\nkind = 'monster'\nname = 'npc.quarry'\n\
                     [[row]]\nid = 4\nkind = 'npc'\nname = 'npc.sage'\n",
                ),
                (
                    "tables/npc_combat.toml",
                    "[[row]]\nid = 2\nhp_max = 50\nexperience = 20\naggression = 'passive'\n\
                     [[row]]\nid = 4\nhp_max = 50\naggression = 'peaceful'\ntalk = 'quests'\n",
                ),
                (
                    "tables/statuses.toml",
                    "[[row]]\nid = 3\nkey = 'synthetic_ailment'\nlayer = 1\n",
                ),
                (
                    "tables/quests.toml",
                    "[[row]]\nid = 42\ntitle = 'test.quest'\ngiver = [{ template = 4 }]\n",
                ),
                (
                    "tables/quest_steps.toml",
                    "[[row]]\nquest = 42\nstep = 1\nvariant = 0\ntext_offer = 'test.quest'\n",
                ),
            ] {
                files.insert(path.into(), text.as_bytes().to_vec());
            }
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/corpse");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The deaths are checked through the replay waiting for them'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        r#"
[session.start]
[session.start.character]
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
[[session.start.placements]]
id = "corpse"
kind = "monster"
template = 2
ground = [12, 13]
dead = true
[[session.start.placements]]
id = "quarry"
kind = "monster"
template = 2
ground = [13, 12]
[[session.start.placements]]
id = "ally"
kind = "player"
name = "Ally"
ground = [11, 12]
party = true
[[session.start.server_events]]
t = 0.1
event = "die"
entity = "quarry"
killer = "character"
[[session.start.server_events]]
t = 0.2
event = "party_status"
member = "ally"
kind = 1
value = 1
[[session.start.server_events]]
t = 0.22
event = "party_status"
member = "ally"
kind = 1
value = 1
[[session.start.server_events]]
t = 0.3
event = "quest_menu"
greeting = 4
npc = 0
"#,
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.5\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("corpse/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
    let skipped: Vec<_> = summary["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|note| note.as_str().filter(|note| note.starts_with("party_status")))
        .collect();
    assert_eq!(
        skipped,
        [
            "party_status 1 of \"ally\": the layer is already on, so the event changes nothing and is skipped (0.2 s)"
        ],
        "{summary}"
    );
}

/// REF-020A (Q-1749), MSG-001, ENT-014: the replay's typed NPC hooks reach the character's client as the spawn's
/// `npc_type`. The typed adoption of the zone's own spawn sends that NPC again with the type, which replaces the
/// client's record in place; a typed spawn carries its type from the start.
#[tokio::test]
async fn ref_020a_typed_npc_hooks_reach_the_character_client_npc_type() {
    use crate::harness::{LiveSession, Presentation, client_source, step_until};

    let (_dir, server) =
        tokio::time::timeout(fixture::WAIT, fixture::server_with_files(fixture::add_exit_fight))
            .await
            .unwrap();
    fixture::seed(&server, "Typed", "TypedHero", [18.5, 0.0, 11.8], 100).await;
    let source = client_source(cs_testdata::hud::HUD, "");
    let presentation = Presentation::new();
    let mut client = LiveSession::enter(&server, &source, &presentation, "Typed").await;
    let guard = client
        .front
        .world_entities()
        .unwrap()
        .remote()
        .find(|entity| entity.template == 1)
        .expect("the zone's own spawn arrives before ZoneEntered")
        .id;
    assert_eq!(client.entity(guard).npc_type, None);
    let (adopted, ..) = server
        .adopt_zone_npc_typed_for_test(fixture::WORLD, fixture::FIRST_ZONE, 1, 9)
        .await
        .unwrap();
    assert_eq!(adopted, guard);
    step_until(&mut [&mut client], "the adopted NPC's typed spawn", |[client]| {
        client.entity(guard).npc_type == Some(9)
    })
    .await;
    let spawned = server
        .spawn_npc_typed_for_test(
            fixture::WORLD,
            fixture::FIRST_ZONE,
            2,
            [17.0, 0.0, 11.0],
            0.0,
            true,
            5,
        )
        .await
        .unwrap();
    step_until(&mut [&mut client], "the typed spawn", |[client]| {
        client
            .front
            .world_entities()
            .unwrap()
            .get(spawned)
            .is_some_and(|entity| entity.npc_type == Some(5))
    })
    .await;
    drop(client);
    tokio::time::timeout(fixture::WAIT, server.shutdown())
        .await
        .unwrap()
        .unwrap();
}

/// Q-1728 (REF-020A): a `first_session = true` setup keeps the client's first-session behaviour: a tip the experience
/// change matches is shown and recorded as seen (BLC-030 to BLC-033), and the entry opens the status warning box
/// (IWN-033) a new character's state holds, as the National Point box is. The report names both.
#[tokio::test]
async fn q1728_first_session_setup_shows_the_tips_and_the_national_point_box() {
    const TIP: u32 = 7;
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            files.insert(
                "tables/levels.toml".into(),
                b"[[row]]\nlevel = 1\nexperience = 100\n[[row]]\nlevel = 2\nexperience = 200\n".to_vec(),
            );
            files.insert(
                "tables/tips.toml".into(),
                format!(
                    "[[row]]\nid = {TIP}\ntitle = 'hud.fixture.zone'\nlines = []\nlevels = [1, 1]\nexperience = [5, 50]\n"
                )
                .into_bytes(),
            );
            // A status warning box as the release's National Point box is one (whose `stat.` condition needs a
            // stats table this fixture's profile load does not read): a new character's level opens it.
            assert!(!files.contains_key("profile/ui/items.toml"));
            files.insert(
                "profile/ui/items.toml".into(),
                b"[iwn.status]\nwarnings = [{ when = 'level <= 1', text = 'hud.fixture.zone', box = true }]\n".to_vec(),
            );
            let table = strings::parse_source(
                "en",
                "items",
                b"\"items.cannot_equip\" = \"Cannot equip\"\n\"items.destroy_confirm\" = \"Destroy?\"\n\
                  \"items.count.quantity\" = \"Quantity\"\n",
            )
            .unwrap();
            files.insert("strings/en/items.csstr".into(), strings::write(&table).unwrap());
        },
        &BTreeMap::from([("tables/tips.cstbl", cs_pack_core::Role::Client)]),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/first-session");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The first-session elements are checked through the report notes'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        r#"
[session.start]
[session.start.character]
name = "ReplayWalker"
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
first_session = true
[[session.start.server_events]]
t = 0.2
event = "experience"
amount = 10
"#,
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.8\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("first-session/summary.json")).unwrap()).unwrap();
    let notes = summary["setup_notes"].as_array().unwrap();
    let zone = "Practice Field";
    assert!(
        notes.iter().any(|note| {
            let note = note.as_str().unwrap();
            note.starts_with(&format!(
                "first session (Q-1728): tips seen [{TIP}]; status warning boxes shown"
            )) && note.contains(zone)
        }),
        "{summary}"
    );
}

/// Q-1745 (REF-020A): a setup whose `first_session` is absent closes a status warning box that holds from entry
/// (IWN-033, as the National Point box does) before its first step, as an entry pop-up, and names it in the report.
#[tokio::test]
async fn q1745_setup_without_first_session_closes_the_entry_warning_box() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            assert!(!files.contains_key("profile/ui/items.toml"));
            files.insert(
                "profile/ui/items.toml".into(),
                b"[iwn.status]\nwarnings = [{ when = 'level <= 1', text = 'hud.fixture.zone', box = true }]\n".to_vec(),
            );
            let table = strings::parse_source(
                "en",
                "items",
                b"\"items.cannot_equip\" = \"Cannot equip\"\n\"items.destroy_confirm\" = \"Destroy?\"\n\
                  \"items.count.quantity\" = \"Quantity\"\n",
            )
            .unwrap();
            files.insert("strings/en/items.csstr".into(), strings::write(&table).unwrap());
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/entry-warning");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The closed box is checked through the report notes'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        r#"
[session.start]
[session.start.character]
name = "ReplayWalker"
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
"#,
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.8\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("entry-warning/summary.json")).unwrap()).unwrap();
    let notes = summary["setup_notes"].as_array().unwrap();
    let closed = notes
        .iter()
        .filter_map(|note| note.as_str())
        .filter(|note| {
            note.starts_with("closed the status warning box \"Practice Field\" shown on entry at ")
        })
        .count();
    assert_eq!(closed, 1, "{summary}");
    assert!(
        !notes.iter().any(|note| note
            .as_str()
            .is_some_and(|note| note.starts_with("first session"))),
        "{summary}"
    );
}

/// REF-030, Q-1005, Q-2136: a `first_session = true` start still has the entry intro (NQP-051) closed before its first
/// checkpoint. The embedded server sends the new character's quest list on entry, which holds no record of the intro's
/// quest, so the intro's story text overlay opens; the replay closes it, its story windows are gone at the
/// checkpoint, and the report names it.
#[tokio::test]
async fn q2136_first_session_entry_intro_is_closed_and_noted() {
    const STORY_WINDOWS: [(&str, &str); 3] = [
        ("story_top", "str_story"),
        ("story_middle", "str_intro"),
        ("story_bottom", "txt_skip"),
    ];
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            let manifest = files.get_mut("profile/profile.toml").unwrap();
            *manifest = std::str::from_utf8(manifest)
                .unwrap()
                .replace("\"hud\"", "\"hud\", \"quests_party_ui\"")
                .into_bytes();
            assert!(!files.contains_key("profile/ui/quests_party.toml"));
            files.insert(
                "profile/ui/quests_party.toml".into(),
                b"[nqp.intro]\nquest = 1\ntext = 'hud.fixture.zone'\nleft = 'ui/mark.ktx2'\nright = 'ui/mark.ktx2'\n\
                  rate = 0.12\nhold = 1.0\n"
                    .to_vec(),
            );
            let mut registry = toml::from_slice::<toml::Table>(&files[layout::registry::ASSET_ID]).unwrap();
            for (name, control) in STORY_WINDOWS {
                let asset = format!("ui/m10/{name}.cslayout");
                registry.insert(
                    name.into(),
                    toml::Value::Table(toml::Table::from_iter([("layout".into(), asset.clone().into())])),
                );
                files.insert(
                    asset,
                    format!(
                        "format = 1\ndesign_size = [800, 600]\n[root]\nid = 'root'\nkind = 'window'\n\
                         rect = [100, 100, 500, 400]\n[[root.children]]\nid = '{control}'\nkind = 'text'\n\
                         rect = [10, 5, 310, 25]\nfont = {{ role = 'ui', size = 12 }}\n"
                    )
                    .into_bytes(),
                );
            }
            files.insert(
                layout::registry::ASSET_ID.into(),
                toml::to_string(&registry).unwrap().into_bytes(),
            );
            opaque_window_backdrops(files);
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/entry-intro");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The closed intro is checked through the report windows and notes'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        r#"
[session.start]
[session.start.character]
name = "ReplayWalker"
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
first_session = true
"#,
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.8\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("entry-intro/summary.json")).unwrap()).unwrap();
    let closed = setup_notes(&summary)
        .into_iter()
        .filter(|note| {
            note.starts_with(
                "closed a story text overlay the release opened on the new character's entry at ",
            ) && note.ends_with(" s (Q-1005, Q-2136)")
        })
        .count();
    assert_eq!(closed, 1, "{summary}");
    let windows = still_windows(&summary);
    assert!(
        !STORY_WINDOWS
            .iter()
            .any(|(name, _)| windows.iter().any(|window| window == name)),
        "{windows:?}"
    );
}

/// A synthetic journal (`helper`) whose opening needs quest 500 done (NQP-048), bound to F10 (HUD-118).
fn helper_files(files: &mut BTreeMap<String, Vec<u8>>) {
    fixture_files(files, false);
    let manifest = files.get_mut("profile/profile.toml").unwrap();
    *manifest = std::str::from_utf8(manifest)
        .unwrap()
        .replace("\"hud\"", "\"hud\", \"quests_party_ui\"")
        .into_bytes();
    files.insert(
        "profile/ui/quests_party.toml".into(),
        br#"
[nqp.helper]
tabs = [{ tab = "quests", button = "btn_tab_quests", groups = ["quests"] }]
requires = { quest = 500, status = "done" }
"#
        .to_vec(),
    );
    files.get_mut("profile/controls/bindings.toml").unwrap().extend(
        b"
[[bind]]
action = 'window:helper'
keys = ['F10']
",
    );
    let raw = files.get_mut(layout::registry::ASSET_ID).unwrap();
    let mut registry = toml::from_slice::<toml::Table>(raw).unwrap();
    registry.insert(
        "helper".into(),
        toml::Value::Table(toml::Table::from_iter([
            (
                "layout".into(),
                toml::Value::Table(toml::Table::from_iter([
                    ("1".into(), "ui/m10/helper.cslayout".into()),
                    ("2".into(), "ui/m10/helper.cslayout".into()),
                ])),
            ),
            ("place".into(), "centre".into()),
        ])),
    );
    *raw = toml::to_string(&registry).unwrap().into_bytes();
    files.insert(
        "ui/m10/helper.cslayout".into(),
        br#"format = 1
design_size = [800, 600]
[root]
id = "root"
kind = "window"
rect = [100, 100, 500, 400]
[[root.children]]
id = "btn_tab_quests"
kind = "button"
rect = [0, 0, 65, 25]
[[root.children]]
id = "btn_close"
kind = "button"
rect = [350, 0, 390, 25]
[[root.children]]
id = "quests"
kind = "window"
rect = [0, 30, 350, 260]
"#
        .to_vec(),
    );
    files.insert(
        "tables/quests.toml".into(),
        b"[[row]]\nid = 500\ntitle = 'quests.synthetic'\n".to_vec(),
    );
    files.insert(
        "tables/quest_steps.toml".into(),
        b"[[row]]\nquest = 500\nstep = 1\nvariant = 0\n".to_vec(),
    );
    opaque_window_backdrops(files);
}

/// Replays a REF-020A setup whose character has the journal's required quest in `state`, presses the journal's key
/// and then a control in it; returns the run's output and the capture's summary.
async fn helper_key_replay(state: u8) -> (Output, serde_json::Value) {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, helper_files, &BTreeMap::new());
    let root = fixture.path().join("reference");
    let folder = root.join("windows/helper-key");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The journal is checked through the report windows'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        format!(
            "[character]\nrace = 1\nclass = 1\nlevel = 75\nzone = 1\nposition = [5, 0, 5]\n\
             heading = 0\nquests = [{{ id = 500, state = {state} }}]\n"
        ),
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.3\naction = 'key'\nname = 'F10'\n\
         [[step]]\nt = 0.6\naction = 'click'\nx = 0\ny = 0\ncontrol = 'helper.btn_tab_quests'\n\
         [[step]]\nt = 0.9\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    let summary = fs::read(report.join("helper-key/summary.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    (output, summary)
}

/// REF-020A, NQP-048: a setup whose character has the journal's required quest done (state 2) opens the journal with
/// its bound key (HUD-118), and a later step presses a control in it.
#[tokio::test]
async fn ref_020a_bound_key_opens_the_journal_a_done_quest_allows() {
    let (output, summary) = helper_key_replay(2).await;
    assert!(output.status.success(), "{}\n{summary}", describe(&output));
    let windows = summary["checkpoints"][0]["frames"][0]["windows"]
        .as_array()
        .unwrap();
    assert!(
        windows.iter().any(|window| window["name"] == "helper"),
        "{summary}"
    );
}

/// REF-033 (Q-1735): a step naming a control that is not shown is reported, not failed. Here the client refused to
/// open the journal, whose required quest (NQP-048) the setup leaves active: the step's note names the closed window
/// and the refusal's rule, the step presses its window pixel, and the replay goes on to its checkpoint.
#[tokio::test]
async fn q1735_hidden_control_step_is_reported_with_the_refusal_and_the_replay_goes_on() {
    let (output, summary) = helper_key_replay(1).await;
    assert!(output.status.success(), "{}\n{summary}", describe(&output));
    assert!(summary["interruption"].is_null(), "{summary}");
    let notes: Vec<_> = summary["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .filter(|note| note.contains("helper.btn_tab_quests"))
        .collect();
    let [note] = notes.as_slice() else {
        panic!("{summary}")
    };
    assert!(
        note.starts_with("step 2 (Click {")
            && note.ends_with(
                ": window \"helper\" is closed for control \"helper.btn_tab_quests\" (the client refused to open it: \
                 nqp.helper.requires); pressed the step's pixel [0, 0]"
            ),
        "{note}"
    );
    let windows = summary["checkpoints"][0]["frames"][0]["windows"]
        .as_array()
        .unwrap();
    assert!(
        !windows.iter().any(|window| window["name"] == "helper"),
        "{summary}"
    );
}

/// The event strip (WKC-050) with one `notice` style item window, `event_strip_notice`, 120 × 20 pixels.
fn strip_files(files: &mut BTreeMap<String, Vec<u8>>) {
    fixture_files(files, false);
    let manifest = files.get_mut("profile/profile.toml").unwrap();
    *manifest = std::str::from_utf8(manifest)
        .unwrap()
        .replace("\"hud\"", "\"hud\", \"wkc\"")
        .into_bytes();
    files.insert(
        "profile/wkc.toml".into(),
        b"[wkc.strip]\nstyles = ['notice']\n".to_vec(),
    );
    let raw = files.get_mut(layout::registry::ASSET_ID).unwrap();
    let mut registry = toml::from_slice::<toml::Table>(raw).unwrap();
    registry.insert(
        "event_strip_notice".into(),
        toml::Value::Table(toml::Table::from_iter([(
            "layout".into(),
            "ui/m10/event_strip_notice.cslayout".into(),
        )])),
    );
    *raw = toml::to_string(&registry).unwrap().into_bytes();
    let mut item = String::from(
        "format = 1\ndesign_size = [800, 600]\n[root]\nid = 'root'\nkind = 'window'\nrect = [0, 0, 120, 20]\n\
         [[root.children]]\nid = 'btn_item'\nkind = 'button'\nrect = [0, 0, 120, 20]\n",
    );
    for text in ["text_normal", "text_down", "text_on", "text_disable"] {
        item.push_str(&format!(
            "[[root.children.children]]\nid = '{text}'\nkind = 'text'\nrect = [0, 0, 120, 20]\n\
             font = {{ role = 'ui', size = 12 }}\n"
        ));
    }
    files.insert("ui/m10/event_strip_notice.cslayout".into(), item.into_bytes());
    opaque_window_backdrops(files);
}

/// Replays a REF-020A setup whose start's root has `strip` (TOML), and returns the run's output and the capture's
/// summary.
async fn strip_replay(strip: &str) -> (Output, serde_json::Value) {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, strip_files, &BTreeMap::new());
    let root = fixture.path().join("reference");
    let folder = root.join("windows/strip");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The strip is checked through the report windows'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        format!(
            "{strip}\n[character]\nrace = 1\nclass = 1\nlevel = 1\nzone = 1\nposition = [5, 0, 5]\n\
             heading = 0\n"
        ),
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.3\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    let summary = fs::read(report.join("strip/summary.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    (output, summary)
}

/// Q-1735 (REF-020A, WAR-112): a start's `strip` items reach the client at entry as `notice` items of the event strip,
/// one item window each, stacked from the top in order; a start without them shows no strip.
#[tokio::test]
async fn q1735_start_strip_items_reach_the_client_at_entry() {
    let (output, summary) =
        strip_replay("strip = [{ title = 'Event', text = 'One|Two' }, { title = 'Notice', text = 'Three' }]")
            .await;
    assert!(output.status.success(), "{}\n{summary}", describe(&output));
    let windows = summary["checkpoints"][0]["frames"][0]["windows"]
        .as_array()
        .unwrap();
    let mut strip: Vec<[i64; 4]> = windows
        .iter()
        .filter(|window| window["name"] == "event_strip_notice")
        .map(|window| serde_json::from_value(window["rect"].clone()).unwrap())
        .collect();
    strip.sort_by_key(|rect| rect[1]);
    // Right-aligned to the 1024-pixel viewport, the first at the top and the second under it.
    let [
        [_, first_top, first_right, first_bottom],
        [_, second_top, second_right, _],
    ] = strip.as_slice()
    else {
        panic!("{summary}")
    };
    assert_eq!(
        (*first_top, *first_right, *second_top, *second_right),
        (0, 1024, *first_bottom, 1024),
        "{summary}"
    );
    let (output, summary) = strip_replay("").await;
    assert!(output.status.success(), "{}\n{summary}", describe(&output));
    let windows = summary["checkpoints"][0]["frames"][0]["windows"]
        .as_array()
        .unwrap();
    assert!(
        !windows
            .iter()
            .any(|window| window["name"] == "event_strip_notice"),
        "{summary}"
    );
}

/// Q-1898 (REF-030): a session start's `notices_at` (machine form, a float next to `notices` in `[session.start]`)
/// sends its `notices` that many seconds after entry on the replay's clock instead of at entry: with
/// `notices_at = 26.0` the notice window is closed at entry and just before 26 s, and open after it. Without
/// `notices_at` (0, the default) the notices are sent at entry, as before.
#[tokio::test]
async fn q1898_notices_at_sends_the_start_notices_after_entry() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, |files| fixture_files(files, false), &BTreeMap::new());
    let root = fixture.path().join("reference");
    let sessions = [
        (
            "delayed",
            "notices_at = 26.0\n",
            &[("entry", 1.0), ("before", 25.5), ("after", 26.5)][..],
        ),
        ("at-entry", "", &[("entry", 1.0)][..]),
    ];
    for (id, delay, marks) in sessions {
        let folder = root.join("session").join(id);
        fs::create_dir_all(folder.join("frames")).unwrap();
        fs::write(
            folder.join("capture.toml"),
            format!(
                r#"
id = "{id}"
kind = "session"
[session]
rate = 20
steps = "steps.toml"
video = "frames/frame-%05d.png"
[session.start]
character = {{ race = 1, class = 1, level = 1, zone = 1, position = [5, 0, 5], heading = 0 }}
notices = ['Welcome', '#Event', 'Today']
{delay}
[tolerance]
channel = 255
within = 1
mean = 255
reason = "The notice window is checked through the report windows"
"#
            ),
        )
        .unwrap();
        let mut steps = String::new();
        let mut checkpoints = String::from("name,t,frame,kind,settle,draw_rate\n");
        let mut frames = String::from("file,t\n");
        for (index, (name, t)) in marks.iter().enumerate() {
            let file = format!("frames/frame-{index:05}.png");
            steps.push_str(&format!(
                "[[step]]\nt = {t:?}\naction = 'mark'\nname = '{name}'\n"
            ));
            checkpoints.push_str(&format!("{name},{t:?},{file},still,0,20\n"));
            frames.push_str(&format!("{file},{t:?}\n"));
            image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
                .save(folder.join(&file))
                .unwrap();
        }
        fs::write(folder.join("steps.toml"), steps).unwrap();
        fs::write(folder.join("checkpoints.csv"), checkpoints).unwrap();
        fs::write(folder.join("frames.csv"), frames).unwrap();
        fs::write(folder.join("traffic.csv"), "t,direction,message,fields,bundled\n").unwrap();
    }
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let opened = |id: &str| -> Vec<(String, bool)> {
        let summary: serde_json::Value =
            serde_json::from_slice(&fs::read(report.join(id).join("summary.json")).unwrap()).unwrap();
        summary["checkpoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|checkpoint| {
                let windows = checkpoint["frames"][0]["windows"].as_array().unwrap();
                (
                    checkpoint["name"].as_str().unwrap().to_owned(),
                    windows.iter().any(|window| window["name"] == "notice"),
                )
            })
            .collect()
    };
    assert_eq!(
        opened("delayed"),
        [
            ("entry".to_owned(), false),
            ("before".to_owned(), false),
            ("after".to_owned(), true)
        ]
    );
    assert_eq!(opened("at-entry"), [("entry".to_owned(), true)]);
}

/// Q-1734 (REF-020A): a setup's `durability` event whose `max` differs from the equipped item's release maximum
/// opens: the GM durability command sets the value against the release maximum, and the report notes the difference.
#[tokio::test]
async fn q1734_durability_max_other_than_the_release_is_noted() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            let items = files.get_mut("tables/items.toml").unwrap();
            *items = std::str::from_utf8(items)
                .unwrap()
                .replace("id = 1001", "id = 1001\ndurability_max = 50")
                .into_bytes();
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/durability");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The durability setup is checked through the report notes'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        r#"
[session.start]
[session.start.character]
name = "ReplayWalker"
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
equipment = [["right_hand", 1001]]
[[session.start.server_events]]
t = 0.2
event = "durability"
slot = "right_hand"
value = 30
max = 70
"#,
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.8\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("durability/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
    assert_eq!(
        summary["setup_notes"],
        serde_json::json!([
            "embedded server world.simulation_seed = 1592596482 (Q-1802)",
            "time_of_day not given: the replay sets 12:00 (Q-1768)",
            "cloud_offset not given: the replay sets [0, 0, 0, 0] at t = 0 (Q-1880)",
            "durability.max 70 differs from the release maximum 50 for item 1001; the replay uses the release \
             maximum (Q-1734)"
        ]),
        "{summary}"
    );
}

/// Writes a synthetic session `session/<id>` under `root`: rate 20, black frames at `times`, and every comparison
/// passing, so the report's times carry the test.
fn arrive_session(root: &Path, id: &str, start: &str, steps: &str, checkpoints: &str, times: &[f64]) {
    let folder = root.join("session").join(id);
    fs::create_dir_all(folder.join("frames")).unwrap();
    fs::write(
        folder.join("capture.toml"),
        format!(
            r#"
id = "{id}"
kind = "session"
[session]
rate = 20
steps = "steps.toml"
video = "frames/frame-%05d.png"
[session.start]
{start}
[tolerance]
channel = 255
within = 1
mean = 255
reason = "The arrival alignment is checked through the report's times"
"#
        ),
    )
    .unwrap();
    fs::write(folder.join("steps.toml"), steps).unwrap();
    fs::write(
        folder.join("checkpoints.csv"),
        format!("name,t,frame,kind,settle,draw_rate\n{checkpoints}"),
    )
    .unwrap();
    let mut frames = String::from("file,t\n");
    for t in times {
        let file = format!("frames/frame-{:05}.png", (t * 20.0).round() as u32);
        frames += &format!("{file},{t}\n");
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join(file))
            .unwrap();
    }
    fs::write(folder.join("frames.csv"), frames).unwrap();
    fs::write(folder.join("traffic.csv"), "t,direction,message,fields,bundled\n").unwrap();
}

/// Builds the fixture release and replays the sessions under `root` on the embedded server, writing the reports
/// under `fixture/report`.
async fn arrive_replay(
    fixture: &Path,
    root: &Path,
    files: impl FnOnce(&mut BTreeMap<String, Vec<u8>>),
) -> Output {
    let content = fixture.join("content");
    fixture::release_with_roles(&content, files, &BTreeMap::new());
    capture_cli(
        "--run-captures",
        root,
        &content.join("channels/live.release"),
        &fixture.join("report"),
        &[],
    )
    .await
}

/// The run's arrival time an `arrive` step's report note gives, in seconds.
fn run_arrival(summary: &serde_json::Value, prefix: &str) -> f64 {
    summary["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|note| {
            note.as_str()?
                .strip_prefix(prefix)?
                .split_once(" s, ")?
                .0
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("no note {prefix:?}: {summary}"))
}

/// Each compared frame's recorded and run times in a checkpoint.
fn compared_times(checkpoint: &serde_json::Value) -> Vec<(f64, f64)> {
    checkpoint["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| {
            (
                frame["stock_time"].as_f64().unwrap(),
                frame["run_time"].as_f64().unwrap(),
            )
        })
        .collect()
}

/// Q-1746 (REF-030, REF-033, REF-034): a session that logs in from character select, whose recording drew its first
/// world frame later (5 s) than the run does. The later checkpoint is sampled at the run's arrival + (T − 5 s); in the
/// motion checkpoint spanning the arrival, the frames before 5 s are compared with the run's last frame before its
/// own arrival and noted as waiting, and those from 5 s on follow the run's arrival.
#[tokio::test]
async fn q1746_world_arrive_aligns_the_frames_after_it_on_the_runs_own_arrival() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("reference");
    arrive_session(
        &root,
        "arrive-world",
        "screen = 'character_select'\n\
         character = { name = 'ReplayWalker', race = 1, class = 1, level = 1, zone = 1, position = [5, 0, 5], heading = 0 }",
        "[[step]]\nt = 0.1\naction = 'key'\nname = 'Enter'\n\
         [[step]]\nt = 4.8\naction = 'mark'\nname = 'login'\nkind = 'motion'\nsettle = 0.4\n\
         [[step]]\nt = 5.0\naction = 'arrive'\nwhat = 'world'\n\
         [[step]]\nt = 6.0\naction = 'mark'\nname = 'after'\n",
        "login,4.8,96,motion,0.4,20\nafter,6.0,120,still,0,20\n",
        &[4.8, 4.9, 5.0, 5.1, 5.2, 6.0],
    );
    let output = arrive_replay(fixture.path(), &root, |files| fixture_files(files, false)).await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.path().join("report/arrive-world/summary.json")).unwrap())
            .unwrap();
    let arrival = run_arrival(
        &summary,
        "arrive step 3 (world): the run drew its first world frame at ",
    );
    // The run plays the key at 0.15 s and arrives before the recording's 5 s.
    assert!(arrival > 0.15 && arrival < 5.0, "{summary}");
    let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
    let [login, after] = [0, 1].map(|index| summary["checkpoints"][index].clone());
    let last_before = arrival - 0.05;
    let expected = [
        (4.8, last_before),
        (4.9, last_before),
        (5.0, arrival),
        (5.1, arrival + 0.1),
        (5.2, arrival + 0.2),
    ];
    let times = compared_times(&login);
    assert_eq!(times.len(), expected.len(), "{login}");
    for ((recorded, run), (want_recorded, want_run)) in times.into_iter().zip(expected) {
        assert!(close(recorded, want_recorded) && close(run, want_run), "{login}");
    }
    let waiting = &login["waiting"];
    assert_eq!(waiting["recorded_from"].as_f64(), Some(4.8), "{login}");
    assert_eq!(waiting["recorded_to"].as_f64(), Some(4.9), "{login}");
    assert!(
        close(waiting["run_time"].as_f64().unwrap(), last_before),
        "{login}"
    );
    assert!(
        waiting["note"]
            .as_str()
            .unwrap()
            .contains("wait for the world arrival at 5 s (step 3)"),
        "{login}"
    );
    let [(recorded, run)] = compared_times(&after)[..] else {
        panic!("{after}")
    };
    assert!(close(recorded, 6.0) && close(run, arrival + 1.0), "{after}");
    assert!(after["waiting"].is_null(), "{after}");
    for checkpoint in [&login, &after] {
        assert_eq!(checkpoint["status"], "passed", "{checkpoint}");
    }
}

/// Q-1746 (REF-033): after a `zone_change` server event, an `arrive` step with `what = "zone"` waits for the run's
/// first frame of the new zone, and the checkpoint after it is sampled at that arrival + (T − `t`).
#[tokio::test]
async fn q1746_zone_arrive_aligns_on_the_runs_first_frame_of_the_new_zone() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("reference");
    arrive_session(
        &root,
        "arrive-zone",
        "character = { name = 'ReplayWalker', race = 1, class = 1, level = 1, zone = 1, position = [12, 0, 12], heading = 0 }\n\
         [[session.start.server_events]]\nt = 0.5\nevent = 'zone_change'\nzone = 2\nposition = [15, 0, 15]\nheading = 180",
        "[[step]]\nt = 3.0\naction = 'arrive'\nwhat = 'zone'\n\
         [[step]]\nt = 3.5\naction = 'mark'\nname = 'zoned'\n",
        "zoned,3.5,70,still,0,20\n",
        &[3.5],
    );
    let output = arrive_replay(fixture.path(), &root, |files| fixture_files(files, false)).await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.path().join("report/arrive-zone/summary.json")).unwrap())
            .unwrap();
    let arrival = run_arrival(
        &summary,
        "arrive step 1 (zone): the run drew its first zone frame at ",
    );
    // The zone change is sent at 0.5 s; its loading ends after it.
    assert!(arrival > 0.5, "{summary}");
    let zoned = &summary["checkpoints"][0];
    let [(recorded, run)] = compared_times(zoned)[..] else {
        panic!("{zoned}")
    };
    assert!((recorded - 3.5).abs() < 1e-6, "{zoned}");
    assert!((run - (arrival + 0.5)).abs() < 1e-6, "{zoned}");
    assert_eq!(zoned["status"], "passed", "{zoned}");
}

/// Marks the synthetic session `session/<id>` under `root` as recorded from the shared setup (`setup = "shared"`,
/// REF-035, Q-1996).
fn shared_setup(root: &Path, id: &str) {
    let file = root.join("session").join(id).join("capture.toml");
    let manifest = fs::read_to_string(&file).unwrap();
    let shared = manifest.replacen(
        "kind = \"session\"\n",
        "kind = \"session\"\nsetup = \"shared\"\n",
        1,
    );
    assert_ne!(shared, manifest);
    fs::write(file, shared).unwrap();
}

/// Q-1994 (REF-033), Q-1996: a zone change the files do not show as one (the start gives its zone as a row, the
/// `zone_change` event as an asset path) is found by the run. Its first frame in the new zone without an awaited
/// `arrive` step with what = "zone" fails a shared-setup capture as NO_ARRIVE; an older capture (no `setup`) replays
/// unaligned and its report entry carries the NO_ARRIVE warning once, as does one whose files show the change (a row
/// to a row), which the run does not warn of again. The same session with the step replays.
#[tokio::test]
async fn q1994_a_zone_change_without_an_arrive_step_fails_the_run_as_no_arrive() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("reference");
    let start = "character = { name = 'ReplayWalker', race = 1, class = 1, level = 1, zone = 2, position = [15, 0, 15], heading = 0 }\n\
         [[session.start.server_events]]\nt = 0.5\nevent = 'zone_change'\nzone = 'zones/synthetic.cszone'\nposition = [12, 0, 12]\nheading = 180";
    let mark = "[[step]]\nt = 3.5\naction = 'mark'\nname = 'zoned'\n";
    let checkpoint = "zoned,3.5,70,still,0,20\n";
    arrive_session(&root, "zone-unannounced", start, mark, checkpoint, &[3.5]);
    shared_setup(&root, "zone-unannounced");
    arrive_session(&root, "zone-older", start, mark, checkpoint, &[3.5]);
    arrive_session(
        &root,
        "zone-older-files",
        &start.replace("zone = 'zones/synthetic.cszone'", "zone = 1"),
        mark,
        checkpoint,
        &[3.5],
    );
    arrive_session(
        &root,
        "zone-announced",
        start,
        &format!("[[step]]\nt = 3.0\naction = 'arrive'\nwhat = 'zone'\n{mark}"),
        checkpoint,
        &[3.5],
    );
    shared_setup(&root, "zone-announced");
    let output = arrive_replay(fixture.path(), &root, |files| fixture_files(files, false)).await;
    assert!(!output.status.success(), "{}", describe(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let reason = stdout
        .lines()
        .find_map(|line| line.strip_prefix("FAILED session/zone-unannounced/capture.toml ("))
        .unwrap_or_else(|| panic!("{}", describe(&output)));
    assert!(
        reason.starts_with("NO_ARRIVE: the run entered the zone at ")
            && reason.contains(
                "without an `arrive` step with what = \"zone\" awaiting it; no `arrive` step is left"
            )
            && reason.ends_with("(Q-1994))"),
        "{}",
        describe(&output)
    );
    for id in ["zone-announced", "zone-older", "zone-older-files"] {
        assert!(
            stdout
                .lines()
                .any(|line| line == format!("PASS session/{id}/capture.toml")),
            "{id}: {}",
            describe(&output)
        );
    }
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.path().join("report/zone-announced/summary.json")).unwrap())
            .unwrap();
    run_arrival(
        &summary,
        "arrive step 1 (zone): the run drew its first zone frame at ",
    );
    assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
    // Q-1996: each older capture's report entry warns once, with the NO_ARRIVE text.
    let suite: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.path().join("report/report.json")).unwrap()).unwrap();
    let warnings = |id: &str| -> Vec<String> {
        let entry = suite["captures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == format!("session/{id}/capture.toml"))
            .unwrap_or_else(|| panic!("{id}: {suite}"));
        entry["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|warning| warning.as_str().unwrap().to_owned())
            .collect()
    };
    let suffix = "; a warning, as the capture has no setup = \"shared\" (Q-1996)";
    let [run] = &warnings("zone-older")[..] else {
        panic!("{suite}")
    };
    assert!(
        run.starts_with("NO_ARRIVE: the run entered the zone at ") && run.ends_with(suffix),
        "{run}"
    );
    let [files] = &warnings("zone-older-files")[..] else {
        panic!("{suite}")
    };
    assert!(
        files.starts_with("NO_ARRIVE: server_events entry 1 (zone_change at t = 0.5) ")
            && files.ends_with(suffix),
        "{files}"
    );
    assert!(warnings("zone-announced").is_empty(), "{suite}");
    for id in ["zone-older", "zone-older-files"] {
        let summary: serde_json::Value = serde_json::from_slice(
            &fs::read(fixture.path().join(format!("report/{id}/summary.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(summary["checkpoints"][0]["status"], "passed", "{id}: {summary}");
    }
}

/// The fill colour of the synthetic loading window's progress bar.
const LOADING_FILL: [u8; 4] = [200, 40, 40, 255];
/// The synthetic loading window's size: all progress bar, centred in the 1024 × 768 viewport (GST-150).
const LOADING_WINDOW: [u32; 2] = [400, 40];

/// The reference fixture with GST-150's default loading window, `loading`: a progress bar (`progress`, GST-150's
/// role) over the whole window, its fill an opaque colour, so a frame shows the bar's value as a run of filled pixels.
fn loading_window_files(files: &mut BTreeMap<String, Vec<u8>>) {
    use cs_formats::texture::{
        self, ColorSpace, Payload, PixelFormat, Supercompression, TextureInfo, TextureShape, WriteTexture,
    };

    fixture_files(files, false);
    let fill = texture::write(&WriteTexture {
        info: TextureInfo {
            width: 1,
            height: 1,
            shape: TextureShape::D2,
            payload: Payload::Native(PixelFormat::Rgba8),
            color_space: ColorSpace::Srgb,
            color_primaries: 1,
            premultiplied_alpha: false,
            metadata: Default::default(),
        },
        supercompression: Supercompression::None,
        levels: &[&LOADING_FILL],
        global_data: &[],
    })
    .unwrap();
    files.insert("ui/loading-fill.ktx2".into(), fill);
    let [width, height] = LOADING_WINDOW;
    files.insert(
        "ui/loading.cslayout".into(),
        format!(
            "format = 1\ndesign_size = [1024, 768]\n[root]\nkind = 'window'\nrect = [0, 0, {width}, {height}]\n\
             [[root.children]]\nkind = 'progress'\nid = 'progress'\nrect = [0, 0, {width}, {height}]\n\
             direction = 'right'\n[[root.children.children]]\nkind = 'image'\nid = 'fill'\nrole = 1\n\
             rect = [0, 0, {width}, {height}]\ntexture = 'ui/loading-fill.ktx2'\nuv = [0, 0, 1, 1]\n"
        )
        .into_bytes(),
    );
    files
        .get_mut(layout::registry::ASSET_ID)
        .unwrap()
        .extend(b"\n[loading]\nlayout = 'ui/loading.cslayout'\n");
}

/// REF-014 (Q-1920): a session mark with `state = { loading = { phase, percent } }`, timed just after a `zone_change`
/// server event, is compared with the run's loading screen of that zone change held at the state: the frame shows the
/// loading bar at the mark's percent, not the loader's own value and not the new zone after loading. The loading then
/// goes on, and the `arrive` step after it finds the new zone.
#[tokio::test]
async fn q1920_session_mark_compares_the_zone_changes_loading_screen_held_at_its_state() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("reference");
    arrive_session(
        &root,
        "loading-mark",
        "character = { name = 'ReplayWalker', race = 1, class = 1, level = 1, zone = 1, position = [12, 0, 12], heading = 0 }\n\
         [[session.start.server_events]]\nt = 0.5\nevent = 'zone_change'\nzone = 2\nposition = [15, 0, 15]\nheading = 180",
        "[[step]]\nt = 0.75\naction = 'mark'\nname = 'image'\nkind = 'still'\nsettle = 0.0\n\
         state = { loading = { phase = 'objects', percent = 56 } }\n\
         [[step]]\nt = 3.0\naction = 'arrive'\nwhat = 'zone'\n\
         [[step]]\nt = 3.5\naction = 'mark'\nname = 'zoned'\n",
        "image,0.75,15,still,0,20\nzoned,3.5,70,still,0,20\n",
        &[0.75, 3.5],
    );
    let output = arrive_replay(fixture.path(), &root, loading_window_files).await;
    assert!(output.status.success(), "{}", describe(&output));
    let report = fixture.path().join("report/loading-mark");
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("summary.json")).unwrap()).unwrap();
    let held = &summary["checkpoints"][0];
    assert_eq!(held["name"], "image", "{summary}");
    assert_eq!(
        held["state"],
        serde_json::json!({ "loading": { "phase": "objects", "percent": 56 } }),
        "{held}"
    );
    // The run's first frame of the zone change's loading screen, at or after the event, whatever the mark's `t`.
    let [(recorded, run)] = compared_times(held)[..] else {
        panic!("{held}")
    };
    assert!((recorded - 0.75).abs() < 1e-6, "{held}");
    assert!((0.5..=0.75).contains(&run), "{held}");
    let arrival = run_arrival(
        &summary,
        "arrive step 2 (zone): the run drew its first zone frame at ",
    );
    assert!(arrival > run, "{summary}");
    assert!(
        summary["setup_notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().is_some_and(
                |note| note.starts_with("mark \"image\" (REF-014): compared held at its loading state")
            )),
        "{summary}"
    );
    // The frame is the loading window alone on black (GST-152), its bar filled to 56 % of its width.
    let actual = image::open(report.join("image/actual.png")).unwrap().to_rgba8();
    let [width, height] = LOADING_WINDOW;
    let [left, top] = [(1024 - width) / 2, (768 - height) / 2];
    let filled = |y: u32| {
        (0..1024)
            .filter(|&x| {
                let [r, g, b, _] = actual.get_pixel(x, y).0;
                r > 100 && g < 100 && b < 100
            })
            .collect::<Vec<_>>()
    };
    let row = filled(top + height / 2);
    let expected = width * 56 / 100;
    assert!(
        row.first() == Some(&left) && row.len().abs_diff(expected as usize) <= 1,
        "bar row {:?}..{:?} ({} pixels), expected {expected} from x = {left}",
        row.first(),
        row.last(),
        row.len()
    );
    assert!(filled(top - 2).is_empty() && filled(top + height + 2).is_empty());
    // Outside the window, black but for the cursor at most.
    let outside = actual
        .enumerate_pixels()
        .filter(|&(x, y, pixel)| {
            !((left..left + width).contains(&x) && (top..top + height).contains(&y))
                && pixel.0[..3] != [0, 0, 0]
        })
        .count();
    assert!(
        outside <= 64 * 64,
        "{outside} lit pixels outside the loading window"
    );
    assert_eq!(summary["checkpoints"][1]["status"], "passed", "{summary}");
}

/// The reference fixture with war 3 holding zone 2, and zone 1 the home of nation 1 (the replay character's): a
/// character entering zone 2 while the war is closed is sent home to zone 1 (WAR-022).
fn closed_war_zone_files(files: &mut BTreeMap<String, Vec<u8>>) {
    fixture_files(files, false);
    let manifest = files.get_mut("profile/profile.toml").unwrap();
    *manifest = std::str::from_utf8(manifest)
        .unwrap()
        .replace("\"hud\"", "\"hud\", \"war\"")
        .into_bytes();
    files.insert(
        "profile/war.toml".into(),
        b"[[war]]\nid = 3\nname = 'war.closed'\nzones = [2]\n".to_vec(),
    );
    let zones = files.get_mut("tables/zones.toml").unwrap();
    *zones = std::str::from_utf8(zones)
        .unwrap()
        .replacen("id = 1\n", "id = 1\nhome_nation = 1\n", 1)
        .into_bytes();
}

/// Writes a one-still session `session/war-zone-start` under `root` whose game-master character starts in the closed
/// war zone 2 at `position`, facing `heading` degrees; `account` is the start's account line, if any.
fn closed_war_zone_session(root: &Path, account: &str, position: &str, heading: u16) {
    arrive_session(
        root,
        "war-zone-start",
        &format!(
            "{account}\ncharacter = {{ name = 'ReplayWalker', race = 1, class = 1, level = 1, zone = 2, \
             position = {position}, heading = {heading}, gm = true }}"
        ),
        "[[step]]\nt = 0\naction = 'mark'\nname = 'arrival'\n",
        "arrival,0,0,still,0,20\n",
        &[0.0],
    );
}

/// The setup notes of a run's summary.
fn setup_notes(summary: &serde_json::Value) -> Vec<&str> {
    summary["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|note| note.as_str())
        .collect()
}

/// Replays a one-still session whose game-master character starts in the closed war zone 2 at `position`, facing
/// `heading` degrees, and returns the run's output and summary.
async fn closed_war_zone_replay(position: &str, heading: u16) -> (Output, serde_json::Value) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("reference");
    closed_war_zone_session(&root, "", position, heading);
    let output = arrive_replay(fixture.path(), &root, closed_war_zone_files).await;
    // A replay that fails before its first step writes no summary.
    let summary = fs::read(fixture.path().join("report/war-zone-start/summary.json"))
        .map_or(serde_json::Value::Null, |summary| {
            serde_json::from_slice(&summary).unwrap()
        });
    (output, summary)
}

/// REF-033 (Q-1888): the server sends a start in a war zone with no war open home at login (WAR-022). The replay
/// logs in there, then reaches the start's zone and position with the GM zone move before the first step, and notes
/// it.
#[tokio::test]
async fn q1888_closed_war_zone_start_is_reached_by_a_gm_move() {
    let (output, summary) = closed_war_zone_replay("[5, 0, 5]", 0).await;
    assert!(output.status.success(), "{}", describe(&output));
    let notes: Vec<_> = summary["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|note| note.as_str())
        .collect();
    assert!(
        notes.iter().any(|note| note.starts_with("start zone 2: ")
            && note.contains("reached by the GM move `goto 2 5 ")
            && note.contains("(Q-1888)")),
        "{summary}"
    );
    // The setup's own check finds the character at the start's zone and position.
    assert!(
        !notes.iter().any(|note| note.starts_with("wanted zone")),
        "{summary}"
    );
    assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
}

/// REF-033 (Q-1888): a closed war zone start the GM move cannot reach (a point off the zone's terrain, which the move
/// refuses) fails the replay as a setup error instead of replaying from the home zone.
#[tokio::test]
async fn q1888_unreachable_war_zone_start_is_a_setup_error() {
    let (output, summary) = closed_war_zone_replay("[500, 0, 500]", 0).await;
    assert!(!output.status.success(), "{}", describe(&output));
    // The setup fails before the first step, so the run reports the failure and writes no summary.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let reason = stdout
        .lines()
        .find_map(|line| line.strip_prefix("FAILED session/war-zone-start/capture.toml ("))
        .unwrap_or_else(|| panic!("{}", describe(&output)));
    assert!(
        reason.starts_with("session.start.character.zone 2 is unreachable (Q-1888): ")
            && reason.contains("outside the terrain"),
        "{}",
        describe(&output)
    );
    assert!(summary.is_null(), "{summary}");
}

/// REF-033 (Q-1924): the GM zone move to a closed war zone start keeps the heading the character had at home; the
/// replay then turns it in place to the start's `heading` with the client's own heading update. On the embedded
/// server, the setup's own check finds the client showing the start heading, and the turn is noted.
#[tokio::test]
async fn q1924_closed_war_zone_start_turns_to_the_start_heading_after_the_gm_move() {
    let (output, summary) = closed_war_zone_replay("[5, 0, 5]", 180).await;
    assert!(output.status.success(), "{}", describe(&output));
    let notes = setup_notes(&summary);
    assert!(
        notes.iter().any(
            |note| note.starts_with("start heading 180°: the replay turned the character")
                && note.contains("(Q-1924)")
        ),
        "{summary}"
    );
    assert!(
        !notes.iter().any(|note| note.starts_with("wanted heading")),
        "{summary}"
    );
    assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
}

/// REF-033 (Q-1924): the turn after the GM move reaches the server, not only the client's own view: against the
/// test's server, the character the replay leaves in the closed war zone is saved facing the start's heading.
#[tokio::test]
async fn q1924_start_heading_turn_reaches_the_server() {
    let (server_root, server) = fixture::server_with_files(closed_war_zone_files).await;
    let character = fixture::seed_with_gm(
        &server,
        ACCOUNT,
        PLAYER,
        [5.0, 0.0, 5.0],
        [100, 20],
        GmLevel::GameMaster,
    )
    .await;
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("reference");
    closed_war_zone_session(
        &root,
        "account = { name = 'ReplayFixture', password = 'SyntheticTest9!', world = 1 }",
        "[5, 0, 5]",
        180,
    );
    let report = fixture.path().join("report");
    let output = run_against(
        &server,
        server_root.path(),
        &root.join("session/war-zone-start"),
        &report,
        false,
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("war-zone-start/summary.json")).unwrap()).unwrap();
    let notes = setup_notes(&summary);
    assert!(
        notes.iter().any(|note| note.starts_with("start zone 2: "))
            && notes
                .iter()
                .any(|note| note.starts_with("start heading 180°: the replay turned")),
        "{summary}"
    );
    assert!(
        !notes.iter().any(|note| note.starts_with("wanted heading")),
        "{summary}"
    );
    // The server saves the character when the replay logs out (CHA-005); its heading is the one the server holds.
    // 180 degrees clockwise is a heading of pi radians, within the setup's tolerance.
    let at_start_heading =
        |heading: f32| cs_world::movement::angle_delta(heading, std::f32::consts::PI).abs() <= 0.01;
    let storage = server.storage();
    let deadline = std::time::Instant::now() + fixture::WAIT;
    let mut state = None;
    while std::time::Instant::now() < deadline {
        let saved = storage
            .load_character(cs_storage::CharId(character))
            .unwrap()
            .await
            .unwrap()
            .unwrap()
            .state;
        let turned = saved.zone == 2 && at_start_heading(saved.heading);
        state = Some(saved);
        if turned {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let state = state.unwrap();
    assert!(
        state.zone == 2 && at_start_heading(state.heading),
        "saved zone {} heading {}, wanted zone 2 heading {}",
        state.zone,
        state.heading,
        std::f32::consts::PI
    );
}

/// The zone of [`object_npc_replay`]: the fixture's flat zone with one server-owned object of event id `event`, a
/// banner shape, at `position`.
fn object_npc_zone(event: u32, position: [f32; 3]) -> Vec<u8> {
    use cs_formats::zone::{CellType, Grid, GridLists, Header, Object, ObjectFlags, Zone};
    let cell_types = vec![CellType::Normal];
    let lists = GridLists::from_lists(&cell_types, 1, [Vec::<u32>::new()]).unwrap();
    Zone {
        header: Header {
            grid_origin: [0.0, 0.0],
            sub_cell_size: 4.0,
            sub_cells_per_cell: 1,
            cells_x: 1,
            cells_z: 1,
            map_min: [0.0, 0.0],
            map_max: [128.0, 128.0],
            ray_top: 256.0,
            terrain: "terrain/synthetic.csterrain".into(),
        },
        shapes: vec!["meshes/shape_banner.glb".into()],
        objects: vec![Object {
            shape: 0,
            home_cell: [0, 0],
            position,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            flags: ObjectFlags {
                server_owned: true,
                ..Default::default()
            },
            event_id: event,
            event_kind: 0,
            nation: 0,
            link_id: 0,
            link_state: 0,
        }],
        object_effects: Vec::new(),
        grid: Grid { cell_types, lists },
        faces: Vec::new(),
        arrival: None,
        areas: Vec::new(),
        sound_sets: Vec::new(),
        sound_areas: Vec::new(),
        lights: Vec::new(),
        flags: Vec::new(),
        birds: Vec::new(),
    }
    .to_bytes()
    .unwrap()
}

/// Replays a session whose steps click the `smith` placement, then right-press it: an npc placement without a
/// position, so the zone's own spawn of template 7 (Q-1731), standing at `npc`. That template has no look, and its
/// spawn links the zone's object 51 (ENT-120), which stands 6 m ahead of the character and 2 m to its side. The
/// template opens menu 1, shown in an `npc_menu` window, when it is talked to (INP-065); `interact.object_factor`
/// puts the object within the right press's range. Returns the run's output and summary.
async fn object_npc_replay(npc: [f32; 3]) -> (Output, serde_json::Value) {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    let [x, y, z] = npc;
    let spawns = format!(
        "format = 1\nstart = {{ position = [12.0, 0.0, 12.0], heading = 0.0 }}\n\
         [[spawn]]\ntemplate = 7\nposition = [{x:?}, {y:?}, {z:?}]\nmove = 'stand'\nrespawn_mode = 'never'\n\
         zone_object = 51\n"
    );
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            for (path, text) in [
                (
                    "tables/npc_templates.toml",
                    "[[row]]\nid = 7\nkind = 'npc'\nname = 'npc.sage'\n",
                ),
                (
                    "tables/npc_combat.toml",
                    "[[row]]\nid = 7\nhp_max = 50\naggression = 'peaceful'\nmenu = 1\n",
                ),
                (
                    "tables/npc_menus.toml",
                    "[[row]]\nid = 1\nchoices = [{ control = 'btn_close', action = 'close' }]\n",
                ),
                ("zones/synthetic.cszsrv", spawns.as_str()),
            ] {
                files.insert(path.into(), text.as_bytes().to_vec());
            }
            // The object stands about 6.3 m from the character, beyond the default object range.
            files
                .entry(cs_profile::engine::controls::CONTROLS_FILE.into())
                .or_default()
                .extend(b"\n[interact]\nobject_factor = 8\n");
            files.insert(
                "zones/synthetic.cszone".into(),
                object_npc_zone(51, [10.0, 0.0, 18.0]),
            );
            npc_menu_window(files);
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/object-npc");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The click is checked through the replay selecting the placement'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        r#"
[session.start]
[session.start.character]
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
[[session.start.placements]]
id = "smith"
kind = "npc"
template = 7
"#,
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.4\naction = 'click'\nx = 0\ny = 0\nentity = 'smith'\n\
         [[step]]\nt = 1.0\naction = 'rclick'\nx = 0\ny = 0\nentity = 'smith'\n\
         [[step]]\nt = 1.8\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    let summary = fs::read(report.join("object-npc/summary.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    (output, summary)
}

/// The `npc_menu` window of [`object_npc_replay`]: a centred window with a close button, given an opaque backdrop.
fn npc_menu_window(files: &mut BTreeMap<String, Vec<u8>>) {
    centred_window(files, "npc_menu");
}

/// A centred window `name` with a close button, given an opaque backdrop.
fn centred_window(files: &mut BTreeMap<String, Vec<u8>>, name: &str) {
    let asset = format!("ui/hud/{name}.cslayout");
    let raw = files.get_mut(layout::registry::ASSET_ID).unwrap();
    let mut registry = toml::from_slice::<toml::Table>(raw).unwrap();
    registry.insert(
        name.into(),
        toml::Value::Table(toml::Table::from_iter([
            ("layout".into(), asset.clone().into()),
            ("place".into(), "centre".into()),
        ])),
    );
    *raw = toml::to_string(&registry).unwrap().into_bytes();
    let text = "format = 1\ndesign_size = [1024, 768]\n[root]\nkind = 'window'\nrect = [0, 0, 240, 140]\n\
                [[root.children]]\nid = 'btn_close'\nrect = [207, 5, 230, 25]\nkind = 'button'\n";
    files.insert(
        asset,
        layout::write(&layout::read(text.as_bytes()).unwrap())
            .unwrap()
            .into_bytes(),
    );
    opaque_window_backdrops(files);
}

/// Asserts the replay of [`object_npc_replay`] ran, and its click selected the placement: the right press on the
/// same point then talks to the NPC (INP-065), whose menu is shown. A selection linked to a zone object shows no
/// target bar (HUD-052, Q-1784).
fn assert_object_npc_selected(output: &Output, summary: &serde_json::Value) {
    assert!(output.status.success(), "{}\n{summary}", describe(output));
    assert_eq!(
        summary.pointer("/checkpoints/0/status"),
        Some(&serde_json::json!("passed")),
        "{summary}"
    );
    let windows = summary
        .pointer("/checkpoints/0/frames/0/windows")
        .and_then(serde_json::Value::as_array)
        .unwrap();
    let shown = |name: &str| windows.iter().any(|window| window["name"] == name);
    assert!(shown("npc_menu"), "{summary}");
    assert!(!shown("target_bar"), "{summary}");
}

/// REF-030, REF-033, ENT-120, INP-051, INP-065: a click step names an npc placement that is the zone's own spawn of
/// a template with no look, drawn only through the zone object its spawn links, and standing where that object does.
/// The replay presses the object, which the world's press picks the NPC through, so the click selects it, and the
/// right press after it talks to it.
#[tokio::test]
async fn ref_033_entity_click_selects_an_npc_drawn_through_its_zone_object() {
    let (output, summary) = object_npc_replay([10.0, 0.0, 18.0]).await;
    assert_object_npc_selected(&output, &summary);
}

/// REF-033, ENT-120, INP-051, INP-065: the linked NPC's own place is behind the character and to its side, out of
/// view, while its zone object is in view (a linked NPC's place need not be its object's). The replay still presses
/// the object, and selects the NPC; the place is within `npc.window_range` of the character, so the right press talks
/// to it.
#[tokio::test]
async fn ref_033_entity_click_presses_the_zone_object_of_an_npc_out_of_view() {
    let (output, summary) = object_npc_replay([20.0, 0.0, 8.0]).await;
    assert_object_npc_selected(&output, &summary);
}

/// The bag cell [`sealed_item_files`] adds for bag slot 11, in the inventory window's own coordinates.
const SEALED_CELL: [i32; 4] = [70, 10, 90, 30];

/// The seeded inventory of [`seeded_inventory_files`] with a 16-place bag and a cell for bag slot 11, the character
/// seal off (`char_seal.enabled = false`, as a release may leave it) with the equippable item 3001 its sealed item, the inventory toggled by `I` and right clicks running
/// the seal row before a hotkey, unequip and equip row (IWN-024), and a `char_seal_info` window at the top left with
/// its close button, one information string and one place cell (IXC-050, `ixc.seal.info_interval` 3).
fn sealed_item_files(files: &mut BTreeMap<String, Vec<u8>>) {
    fixture_files(files, false);
    seeded_inventory_files(files);
    let manifest = files.get_mut("profile/profile.toml").unwrap();
    *manifest = std::str::from_utf8(manifest)
        .unwrap()
        .replace(
            "\"logout\"",
            "\"logout\", \"item_extras\", \"item_extras_ui\", \"item_extras_world\", \"characters\"",
        )
        .into_bytes();
    for (path, text) in [
        (
            "profile/item_extras.toml",
            "[char_seal]\nenabled = false\nseal_items = [3000]\nsealed_items = [3001]\nresult = 3001\n",
        ),
        ("profile/world/item_extras.toml", "[char_seal]\nmin_level = 1\n"),
        ("profile/characters.toml", "slots = 3\n"),
        (
            "profile/ui/item_extras.toml",
            "[ixc.seal]\ninfo_interval = 3\n[ixc.seal.info]\nstrings = [{ control = 'str_1', text = 'ixc.fixture.level' }]\n\
             [ixc.cells.char_seal_info]\nplaces = [{ control = '0', pos = { area = 4, index = 0 } }]\n",
        ),
    ] {
        files.insert(path.into(), text.as_bytes().to_vec());
    }
    let areas = files.get_mut("tables/inventory_areas.toml").unwrap();
    *areas = std::str::from_utf8(areas)
        .unwrap()
        .replace("size = 8", "size = 16")
        .into_bytes();
    files
        .get_mut("tables/items.toml")
        .unwrap()
        .extend(b"\n[[row]]\nid = 3000\nname = 'item.blank_seal'\n[[row]]\nid = 3001\nname = 'item.bound_seal'\nslots = [1]\n");
    let items = files.get_mut("profile/ui/items.toml").unwrap();
    items.extend(
        b"[iwn.inventory]\nright_click = [{ when = 'holds_character', action = 'seal_info' }, \
          { when = 'area = 7 & use_skill >= 300', action = 'hotkey' }, { when = 'worn', action = 'unequip' }, \
          { when = 'slots != []', action = 'equip' }]\n",
    );
    let bindings = files.get_mut("profile/controls/bindings.toml").unwrap();
    *bindings = std::str::from_utf8(bindings)
        .unwrap()
        .replace("hud.info_view", "window:inventory")
        .into_bytes();
    let file = files.get_mut("ui/hud/inventory.cslayout").unwrap();
    let mut inventory = layout::read(file).unwrap();
    let mut cell = inventory
        .root
        .children
        .iter()
        .find(|node| node.id == "bag5")
        .unwrap()
        .clone();
    cell.id = "bag11".into();
    cell.rect = SEALED_CELL;
    inventory.root.children.push(cell);
    *file = layout::write(&inventory).unwrap().into_bytes();

    const INFO: &str = "ui/hud/char_seal_info.cslayout";
    let raw = files.get_mut(layout::registry::ASSET_ID).unwrap();
    let mut registry = toml::from_slice::<toml::Table>(raw).unwrap();
    registry.insert(
        "char_seal_info".into(),
        toml::from_str::<toml::Value>(&format!(
            "layout = {INFO:?}\nplace = {{ anchor = {{ edge = 'top-left', offset = [0, 0] }} }}"
        ))
        .unwrap(),
    );
    *raw = toml::to_string(&registry).unwrap().into_bytes();
    let text = "format = 1\ndesign_size = [1024, 768]\n[root]\nkind = 'window'\nrect = [0, 0, 200, 120]\n\
                [[root.children]]\nid = 'btn_close'\nrect = [170, 5, 190, 25]\nkind = 'button'\n\
                [[root.children]]\nid = 'str_1'\nrect = [10, 40, 100, 60]\nkind = 'text'\n\
                font = { role = 'ui', size = 12 }\n\
                [[root.children]]\nid = '0'\nrect = [10, 70, 30, 90]\nkind = 'area'\narea_kind = 1\n";
    files.insert(
        INFO.into(),
        layout::write(&layout::read(text.as_bytes()).unwrap())
            .unwrap()
            .into_bytes(),
    );
}

/// IXC-050, IWN-024, Q-1899 (REF-020A `[[sealed]]`): a replay start holds the sealed item 3001 in bag slot 11, and
/// its `[[sealed]]` entry seals a copy of the start character into it before entry. The release leaves the seal off;
/// the start's `[server]` `"char_seal.enabled" = true` turns it on for the replay's server (Q-1905), which the
/// client still accepts as its release's. The steps open the inventory with `I`, move the pointer onto the item's
/// cell and right click it there (no control named); at the mark, two seconds later, `char_seal_info` shows the
/// copy's information (the server answered the client's `SealInfoRequest` with `SealInfo`).
#[tokio::test]
async fn ixc_050_replay_right_click_on_the_start_sealed_item_shows_its_information() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(&content, sealed_item_files, &BTreeMap::new());
    let root = fixture.path().join("reference");
    let folder = root.join("hud/sealed-info");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\nwithin = 1\n\
         mean = 255\nreason = 'The right click is checked through the windows the frame shows'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        "[session.start]\ninventory = [{ slot = 11, item = 3001, count = 1 }]\n\
         [session.start.character]\nrace = 1\nclass = 1\nlevel = 1\nzone = 1\nposition = [12, 0, 12]\n\
         heading = 0\nequipment = [{ slot = 0, item = 1001 }]\n[[session.start.sealed]]\nslot = 11\n\
         [session.start.server]\n\"char_seal.enabled\" = true\nserver_notes = 'the fixture lookup was answered'\n",
    )
    .unwrap();
    // The inventory (160 x 140) is centred 200 px right of the 1024 x 768 viewport's centre.
    let origin = [(1024 - 160) / 2 + 200, (768 - 140) / 2];
    let [x, y] = [
        origin[0] + (SEALED_CELL[0] + SEALED_CELL[2]) / 2,
        origin[1] + (SEALED_CELL[1] + SEALED_CELL[3]) / 2,
    ];
    fs::write(
        folder.join("steps.toml"),
        format!(
            "[[step]]\nt = 0.2\naction = 'key'\nname = 'i'\n\
             [[step]]\nt = 0.6\naction = 'move'\nx = {x}\ny = {y}\n\
             [[step]]\nt = 1.0\naction = 'rclick'\nx = {x}\ny = {y}\n\
             [[step]]\nt = 3.0\naction = 'mark'\nname = 'image'\n"
        ),
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    assert!(output.status.success(), "{}", describe(&output));
    let summary = fs::read(report.join("sealed-info/summary.json")).unwrap_or_else(|_| {
        panic!(
            "{}\n{}",
            String::from_utf8_lossy(&fs::read(report.join("report.json")).unwrap_or_default()),
            describe(&output)
        )
    });
    let summary: serde_json::Value = serde_json::from_slice(&summary).unwrap();
    assert_eq!(summary["checkpoints"][0]["status"], "passed", "{summary}");
    assert!(
        summary["setup_notes"].as_array().unwrap().iter().any(|note| note
            .as_str()
            .unwrap()
            .starts_with("session.start.sealed slot 11: item 3001 holds a copy")),
        "{summary}"
    );
    assert!(
        summary["setup_notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note == "session.start.server \"char_seal.enabled\" = true (was false) (Q-1905)"),
        "{summary}"
    );
    let windows = summary["checkpoints"][0]["frames"][0]["windows"]
        .as_array()
        .unwrap();
    let rect = |name: &str| {
        windows
            .iter()
            .find(|window| window["name"] == name)
            .map(|window| window["rect"].clone())
    };
    let inventory: [i32; 4] = serde_json::from_value(rect("inventory").expect("inventory shown")).unwrap();
    assert_eq!(inventory[..2], origin, "{summary}");
    let info: [i32; 4] = serde_json::from_value(
        rect("char_seal_info").unwrap_or_else(|| panic!("char_seal_info not shown\n{}", describe(&output))),
    )
    .unwrap();
    assert_eq!(info[..2], [0, 0], "{summary}");
}

/// Replays two sessions in one run, each pressing the `sage` placement with an `action` step (`rclick` or `click`): an
/// npc placement of template 7, which has a look, cannot be attacked and opens menu 1, shown in an `npc_menu` window,
/// when it is talked to (INP-065). It stands about 2.7 m ahead of the character and to its side, within talking range
/// and clear of the windows. `server-menu`'s step gives `menu = "server"` (Q-1903, Q-1931); `selected-menu`'s gives
/// none, so an `rclick` gets its selecting click first (Q-1766). With `quests`, the NPC opens no menu: talking to it
/// answers with its quest list of two quests (NQS-005), shown in an `npc_dialogue_menu` window. Returns the run's
/// output and the two summaries, in that order. With `service`, the NPC's own `talk = none` opens nothing; the
/// placement gives it `type = 162`, which no template has, and `service = "test_exchange"` (Q-1940), so talking to
/// it opens that service, shown in an `item_service` window.
/// What talking to the sage of [`server_menu_replay`] answers: its menu, its quest list, its shop or its placement's
/// service.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SageTalk {
    Menu,
    Quests,
    Shop,
    Service,
}

async fn server_menu_replay(action: &str, talk: SageTalk) -> (Output, [serde_json::Value; 2]) {
    let quests = talk == SageTalk::Quests;
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            for (path, text) in [
                (
                    "tables/npc_templates.toml",
                    "[[row]]\nid = 7\nkind = 'npc'\nname = 'npc.sage'\nlook = 1\nattackable = false\n",
                ),
                (
                    "tables/npc_combat.toml",
                    match talk {
                        SageTalk::Menu => "[[row]]\nid = 7\nhp_max = 50\naggression = 'peaceful'\nmenu = 1\n",
                        SageTalk::Quests => {
                            "[[row]]\nid = 7\nhp_max = 50\naggression = 'peaceful'\ntalk = 'quests'\n"
                        }
                        SageTalk::Shop => "[[row]]\nid = 7\nhp_max = 50\naggression = 'peaceful'\nshop = 1\n",
                        SageTalk::Service => {
                            "[[row]]\nid = 7\nhp_max = 50\naggression = 'peaceful'\ntalk = 'none'\n"
                        }
                    },
                ),
                (
                    "tables/npc_menus.toml",
                    "[[row]]\nid = 1\nchoices = [{ control = 'btn_close', action = 'close' }]\n",
                ),
                (
                    "zones/synthetic.cszsrv",
                    "format = 1\nstart = { position = [12.0, 0.0, 12.0], heading = 0.0 }\n",
                ),
            ] {
                files.insert(path.into(), text.as_bytes().to_vec());
            }
            npc_menu_window(files);
            if talk == SageTalk::Shop {
                files.insert("tables/shops.toml".into(), b"[[row]]\nid = 1\n".to_vec());
            }
            if talk == SageTalk::Service {
                files.insert(
                    "tables/item_services.toml".into(),
                    b"[[row]]\nid = 5\nkey = 'test_exchange'\n".to_vec(),
                );
                centred_window(files, "item_service");
            }
            if quests {
                for (path, text) in [
                    (
                        "tables/quests.toml",
                        "[[row]]\nid = 42\ntitle = 'test.quest'\ngiver = [{ template = 7 }]\n\
                         [[row]]\nid = 43\ntitle = 'test.quest'\ngiver = [{ template = 7 }]\n",
                    ),
                    (
                        "tables/quest_steps.toml",
                        "[[row]]\nquest = 42\nstep = 1\nvariant = 0\ntext_offer = 'test.quest'\n\
                         [[row]]\nquest = 43\nstep = 1\nvariant = 0\ntext_offer = 'test.quest'\n",
                    ),
                ] {
                    files.insert(path.into(), text.as_bytes().to_vec());
                }
                centred_window(files, "npc_dialogue_menu");
            }
        },
        &if talk == SageTalk::Shop {
            BTreeMap::from([("tables/shops.cstbl", cs_pack_core::Role::Server)])
        } else {
            BTreeMap::new()
        },
    );
    let root = fixture.path().join("reference");
    let placement = if talk == SageTalk::Service {
        "type = 162\nservice = \"test_exchange\"\nservice_notes = \"the service that type gives\"\n"
    } else {
        ""
    };
    for (id, menu) in [("server-menu", "\nmenu = 'server'"), ("selected-menu", "")] {
        let folder = root.join("hud").join(id);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("capture.toml"),
            "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\n\
             within = 1\nmean = 255\nreason = 'The menu is checked through the windows the replay shows'\n",
        )
        .unwrap();
        fs::write(
            folder.join("start.toml"),
            format!(
                r#"
[session.start]
[session.start.character]
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
[[session.start.placements]]
id = "sage"
kind = "npc"
template = 7
ground = [11, 14.5]
heading = 90
{placement}"#
            ),
        )
        .unwrap();
        fs::write(
            folder.join("steps.toml"),
            format!(
                "[[step]]\nt = 1.0\naction = '{action}'\nx = 0\ny = 0\nentity = 'sage'{menu}\n\
                 [[step]]\nt = 1.8\naction = 'mark'\nname = 'image'\n"
            ),
        )
        .unwrap();
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join("image.png"))
            .unwrap();
    }
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    let summary = |id: &str| {
        fs::read(report.join(id).join("summary.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    };
    (output, [summary("server-menu"), summary("selected-menu")])
}

/// The names of the windows the run showed at a replay's still.
fn still_windows(summary: &serde_json::Value) -> Vec<String> {
    assert_eq!(
        summary.pointer("/checkpoints/0/status"),
        Some(&serde_json::json!("passed")),
        "{summary}"
    );
    summary
        .pointer("/checkpoints/0/frames/0/windows")
        .and_then(serde_json::Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|window| window["name"].as_str().map(str::to_owned))
        .collect()
}

/// REF-030, REF-033 (Q-1903, Q-1766): an `rclick` step with `menu = "server"` on an npc placement stands for a menu
/// opened by command. The replay adds no selecting click; the right press on the NPC, which is not the
/// character's target, interacts with nothing (51i §3.5); the replay's server sends the NPC's menu as talking to it
/// does. At the still the menu is shown, the character has no target and the target bar is hidden. The same step
/// without `menu` gets Q-1766's selecting click: the NPC is the character's target, its target bar is shown, and the
/// right press talks to it, so its menu is shown too.
#[tokio::test]
async fn q1903_server_menu_step_opens_the_npc_menu_without_a_selection() {
    let (output, [server, selected]) = server_menu_replay("rclick", SageTalk::Menu).await;
    assert!(
        output.status.success(),
        "{}\n{server}\n{selected}",
        describe(&output)
    );
    let windows = still_windows(&server);
    assert!(windows.iter().any(|name| name == "npc_menu"), "{server}");
    assert!(!windows.iter().any(|name| name == "target_bar"), "{server}");
    let notes: Vec<_> = server["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .filter(|note| note.contains("Q-1903"))
        .collect();
    assert_eq!(notes.len(), 1, "{server}");
    assert!(
        notes[0].contains("placement \"sage\"")
            && notes[0].ends_with("the character's target after the click: none"),
        "{server}"
    );
    let windows = still_windows(&selected);
    assert!(windows.iter().any(|name| name == "npc_menu"), "{selected}");
    assert!(windows.iter().any(|name| name == "target_bar"), "{selected}");
    assert!(
        !selected["setup_notes"].to_string().contains("Q-1903"),
        "{selected}"
    );
}

/// REF-020A, INP-097 (Q-2239): a start at `y = 0` over terrain 12.5 m up. The server enters the character at 0, as
/// given; the client places itself on the terrain, and the setup puts the server's character at that height with the
/// client's own stop report before the placements. The NPC placed on the terrain beside the start (about 12.8 m from
/// the given height, beyond `npc.window_range`, and 2.7 m from the client's) is then within the server's reach, so the
/// right press talks to it and its menu is shown. The client's height is not noted as a difference from the start's.
#[tokio::test]
async fn q2239_a_start_at_y_0_on_raised_ground_talks_to_a_placed_npc() {
    const GROUND: f32 = 12.5;
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            for (path, text) in [
                (
                    "tables/npc_templates.toml",
                    "[[row]]\nid = 7\nkind = 'npc'\nname = 'npc.sage'\nlook = 1\nattackable = false\n",
                ),
                (
                    "tables/npc_combat.toml",
                    "[[row]]\nid = 7\nhp_max = 50\naggression = 'peaceful'\nmenu = 1\n",
                ),
                (
                    "tables/npc_menus.toml",
                    "[[row]]\nid = 1\nchoices = [{ control = 'btn_close', action = 'close' }]\n",
                ),
                (
                    "zones/synthetic.cszsrv",
                    "format = 1\nstart = { position = [12.0, 12.5, 12.0], heading = 0.0 }\n",
                ),
            ] {
                files.insert(path.into(), text.as_bytes().to_vec());
            }
            npc_menu_window(files);
            let raised = cs_formats::terrain::Terrain {
                header: cs_formats::terrain::Header {
                    samples_per_side: 33,
                    cell_size: 4.0,
                    origin: [-32.0, 0.0],
                    layer_blend: cs_formats::terrain::LayerBlend::Add,
                    colour_map_double_inset: false,
                },
                heights: vec![GROUND; 33 * 33],
                normals: None,
                cells: vec![
                    cs_formats::terrain::Cell {
                        tiles: [cs_formats::terrain::NO_TILE; 2],
                        orientations: [0; 2],
                        colour_map_cell: false,
                    };
                    32 * 32
                ],
                tiles: None,
                colour_map: None,
                light_map: None,
                water: None,
            };
            files.insert(
                "terrain/synthetic.csterrain".into(),
                cs_formats::terrain::write(&raised).unwrap(),
            );
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/raised-start");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("capture.toml"),
        "kind = 'screenshot'\nviewport = { width = 1024, height = 768 }\n[tolerance]\nchannel = 255\n\
         within = 1\nmean = 255\nreason = 'The menu is checked through the windows the replay shows'\n",
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        r#"
[session.start]
[session.start.character]
race = 1
class = 1
level = 1
zone = 1
position = [12, 0, 12]
heading = 0
[[session.start.placements]]
id = "sage"
kind = "npc"
template = 7
ground = [11, 14.5]
heading = 90
"#,
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 1.0\naction = 'rclick'\nx = 0\ny = 0\nentity = 'sage'\n\
         [[step]]\nt = 1.8\naction = 'mark'\nname = 'image'\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
        .save(folder.join("image.png"))
        .unwrap();
    let report = fixture.path().join("report");
    let output = capture_cli(
        "--run-captures",
        &root,
        &content.join("channels/live.release"),
        &report,
        &[],
    )
    .await;
    let summary: serde_json::Value = fs::read(report.join("raised-start/summary.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    assert!(output.status.success(), "{}\n{summary}", describe(&output));
    let windows = still_windows(&summary);
    assert!(windows.iter().any(|name| name == "npc_menu"), "{summary}");
    let notes = summary["setup_notes"].as_array().unwrap();
    assert!(
        !notes
            .iter()
            .any(|note| note.as_str().unwrap().starts_with("wanted zone")),
        "{summary}"
    );
}

/// REF-030, REF-033 (Q-1931): a `click` step with `menu = "server"` on an npc placement stands for a menu opened by
/// command, as an `rclick` with it does (Q-1903). The replay adds no selecting click and the click presses nothing, so
/// it selects nothing; the replay's server sends the NPC's menu as talking to it does. At the still the menu is shown,
/// the character has no target and the target bar is hidden. The same `click` without `menu` selects the NPC: its
/// target bar is shown, and no menu is asked for.
#[tokio::test]
async fn q1931_server_menu_click_step_opens_the_npc_menu_without_a_selection() {
    let (output, [server, selected]) = server_menu_replay("click", SageTalk::Menu).await;
    assert!(
        output.status.success(),
        "{}\n{server}\n{selected}",
        describe(&output)
    );
    let windows = still_windows(&server);
    assert!(windows.iter().any(|name| name == "npc_menu"), "{server}");
    assert!(!windows.iter().any(|name| name == "target_bar"), "{server}");
    let notes: Vec<_> = server["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .filter(|note| note.contains("Q-1931"))
        .collect();
    assert_eq!(notes.len(), 1, "{server}");
    assert!(
        notes[0].starts_with("steps.toml step 1 (click, menu = \"server\"")
            && notes[0].contains("placement \"sage\"")
            && notes[0].ends_with("the character's target after the click: none"),
        "{server}"
    );
    let windows = still_windows(&selected);
    assert!(windows.iter().any(|name| name == "target_bar"), "{selected}");
    assert!(
        !selected["setup_notes"].to_string().contains("Q-1931"),
        "{selected}"
    );
}

/// REF-030, REF-033 (Q-1903, Q-1931): talking to an NPC may answer with something other than its menu. For a `click` or
/// `rclick` step with `menu = "server"` on a quest giver that has no menu, the replay's server sends what talking to it
/// sends, its quest list, and the step completes on it: at the still the list's window is shown and the target bar is
/// hidden, and the step's note names the quest list as what the server sent.
#[tokio::test]
async fn q1931_server_menu_step_completes_on_the_quest_list_talking_sends() {
    for (action, question) in [("rclick", "Q-1903"), ("click", "Q-1931")] {
        let (output, [server, selected]) = server_menu_replay(action, SageTalk::Quests).await;
        assert!(
            output.status.success(),
            "{action}: {}\n{server}\n{selected}",
            describe(&output)
        );
        let windows = still_windows(&server);
        assert!(
            windows.iter().any(|name| name == "npc_dialogue_menu"),
            "{action}: {server}"
        );
        assert!(
            !windows.iter().any(|name| name == "target_bar"),
            "{action}: {server}"
        );
        let notes: Vec<_> = server["setup_notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter(|note| note.contains(question))
            .collect();
        assert_eq!(notes.len(), 1, "{action}: {server}");
        assert!(
            notes[0].contains("the server sent placement \"sage\"'s quest list;")
                && notes[0].ends_with("the character's target after the click: none"),
            "{action}: {server}"
        );
        assert!(
            still_windows(&selected).iter().any(|name| name == "target_bar"),
            "{action}: {selected}"
        );
    }
}

/// REF-030 (Q-1903, Q-1931): talking to an NPC answers with whatever its talk opens, here a shop. For a `click` or
/// `rclick` step with `menu = "server"` on an NPC whose talk opens its shop, the step completes on the `ShopOpen` the
/// server sends: the run plays to its still with the target bar hidden, and the step's note names the shop as what
/// the server sent.
#[tokio::test]
async fn q1931_server_menu_step_completes_on_the_window_talking_opens() {
    for (action, question) in [("rclick", "Q-1903"), ("click", "Q-1931")] {
        let (output, [server, selected]) = server_menu_replay(action, SageTalk::Shop).await;
        assert!(
            output.status.success(),
            "{action}: {}\n{server}\n{selected}",
            describe(&output)
        );
        assert!(
            !still_windows(&server).iter().any(|name| name == "target_bar"),
            "{action}: {server}"
        );
        let notes: Vec<_> = server["setup_notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter(|note| note.contains(question))
            .collect();
        assert_eq!(notes.len(), 1, "{action}: {server}");
        assert!(
            notes[0].contains("the server sent placement \"sage\"'s shop;")
                && notes[0].ends_with("the character's target after the click: none"),
            "{action}: {server}"
        );
    }
}

/// REF-020A, REF-030 (Q-1940): an npc placement with `type = 162`, which no template of the release has, and `service`
/// naming a service of the release: talking to it opens that service as a template's own `service` would. For an
/// `rclick` step with `menu = "server"` the step completes on the `ServiceOpen` the server sends and the step's note
/// names the service window; the same step without `menu` talks to it after its selecting click, and at the still the
/// service's window is shown.
#[tokio::test]
async fn q1940_placement_service_opens_the_service_window_on_talk() {
    let (output, [server, selected]) = server_menu_replay("rclick", SageTalk::Service).await;
    assert!(
        output.status.success(),
        "{}\n{server}\n{selected}",
        describe(&output)
    );
    let notes: Vec<_> = server["setup_notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .filter(|note| note.contains("Q-1903"))
        .collect();
    assert_eq!(notes.len(), 1, "{server}");
    assert!(
        notes[0].contains("the server sent placement \"sage\"'s service window;"),
        "{server}"
    );
    assert!(
        still_windows(&server).iter().any(|name| name == "item_service"),
        "{server}"
    );
    assert!(
        still_windows(&selected).iter().any(|name| name == "item_service"),
        "{selected}"
    );
}

/// Q-2023 (REF-030): the embedded server keeps the replay's virtual clock, so two replays of the same capture draw the
/// same frames. A zone spawn walks a loop in front of the character and another wanders at random; each still shows
/// them where the server's clock has put them by its frame, run after run.
#[tokio::test]
async fn ref_q2023_two_replays_of_a_capture_draw_the_same_frames() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            for (path, text) in [
                (
                    "tables/npc_templates.toml",
                    "[[row]]\nid = 1\nkind = 'npc'\nname = 'npc.field_guard'\nlook = 1\nattackable = false\n\
                     [[row]]\nid = 2\nkind = 'npc'\nname = 'npc.field_caster'\nlook = 1\nattackable = false\n",
                ),
                (
                    "tables/npc_combat.toml",
                    "[[row]]\nid = 1\nhp_max = 50\naggression = 'peaceful'\nidle_time = 0.3\n\
                     [[row]]\nid = 2\nhp_max = 50\naggression = 'peaceful'\nidle_time = 0.3\n",
                ),
                (
                    "zones/synthetic.cszsrv",
                    "format = 1\nstart = { position = [12.0, 0.0, 12.0], heading = 0.0 }\n\
                     [[spawn]]\ntemplate = 1\nposition = [10.0, 0.0, 16.0]\nmove = 'path_loop'\n\
                     path = [[10.0, 16.0], [14.0, 16.0], [14.0, 19.0], [10.0, 19.0]]\nrespawn_mode = 'never'\n\
                     [[spawn]]\ntemplate = 2\narea = { circle = [12.0, 17.0, 3.0] }\nmove = 'wander'\n\
                     respawn_mode = 'never'\n",
                ),
            ] {
                files.insert(path.into(), text.as_bytes().to_vec());
            }
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/walkers");
    fs::create_dir_all(&folder).unwrap();
    let stills = ["walk-1", "walk-2", "walk-3"];
    fs::write(
        folder.join("capture.toml"),
        r#"
id = "walkers"
kind = "sequence"
viewport = { width = 1024, height = 768 }
[tolerance]
channel = 255
within = 1
mean = 255
reason = "The frames of two replays are compared with each other"
[[frames]]
file = "walk-1.png"
t = 0.0
[[frames]]
file = "walk-2.png"
t = 0.5
[[frames]]
file = "walk-3.png"
t = 1.0
"#,
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        "character = { name = \"ReplayWalker\", race = 1, class = 1, level = 1, zone = 1, position = [12, 0, 12], \
         heading = 0 }\n",
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 1.5\naction = 'mark'\nname = 'walk-1'\n\
         [[step]]\nt = 2.75\naction = 'mark'\nname = 'walk-2'\n\
         [[step]]\nt = 4.0\naction = 'mark'\nname = 'walk-3'\n",
    )
    .unwrap();
    for still in stills {
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join(format!("{still}.png")))
            .unwrap();
    }
    let release = content.join("channels/live.release");
    let mut runs = Vec::new();
    for run in ["first", "second"] {
        let report = fixture.path().join(run);
        let output = capture_cli("--run-captures", &root, &release, &report, &[]).await;
        assert!(output.status.success(), "{}", describe(&output));
        runs.push(report.join("walkers"));
    }
    let mut files = Vec::new();
    for entry in walk(&runs[0]) {
        if entry.extension().is_some_and(|extension| extension == "png")
            && entry.file_name().is_some_and(|name| name == "actual.png")
        {
            files.push(entry.strip_prefix(&runs[0]).unwrap().to_path_buf());
        }
    }
    files.sort();
    assert_eq!(files.len(), stills.len(), "{files:?}");
    let mut moved = false;
    let mut previous: Option<image::RgbaImage> = None;
    for file in &files {
        let first = image::open(runs[0].join(file)).unwrap().to_rgba8();
        let second = image::open(runs[1].join(file)).unwrap().to_rgba8();
        assert!(
            first == second,
            "{} differs between the two replays",
            file.display()
        );
        moved |= previous.is_some_and(|previous| previous != first);
        previous = Some(first);
    }
    // The stills are not all alike: the walkers moved between them.
    assert!(moved, "the stills {files:?} show no movement");
}

/// Every file under `dir`.
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// Q-2023 (REF-030): before the character is in the world, a client step takes what the server sent at a fixed
/// boundary too (both the server and the client's network thread have run out of work), not after a quiet period in
/// real time. Replays of a capture whose NPCs are in the zone at entry, one standing in front of the character and
/// one that wanders and idles between its moves, then enter the world at the same step and server time however
/// promptly the client's network thread runs: the second replay's thread stops for a while before each message it
/// hands on (`CS_NET_TEST_HOLD_MS`). From zone entry on, each step receives the same traffic (the server's time
/// included), and the stills draw the NPCs, their idle phase included, the same.
#[tokio::test]
async fn ref_q2023_replays_from_zone_entry_receive_the_same_traffic_and_idle_phase_by_each_step() {
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            for (path, text) in [
                (
                    "tables/npc_templates.toml",
                    "[[row]]\nid = 1\nkind = 'npc'\nname = 'npc.gate_idler'\nlook = 1\nattackable = false\n\
                     [[row]]\nid = 2\nkind = 'npc'\nname = 'npc.field_caster'\nlook = 1\nattackable = false\n",
                ),
                (
                    "tables/npc_combat.toml",
                    "[[row]]\nid = 1\nhp_max = 50\naggression = 'peaceful'\nidle_time = 0.3\n\
                     [[row]]\nid = 2\nhp_max = 50\naggression = 'peaceful'\nidle_time = 0.3\n",
                ),
                (
                    "zones/synthetic.cszsrv",
                    "format = 1\nstart = { position = [12.0, 0.0, 12.0], heading = 0.0 }\n\
                     [[spawn]]\ntemplate = 1\nposition = [12.0, 0.0, 15.0]\nrespawn_mode = 'never'\n\
                     [[spawn]]\ntemplate = 2\narea = { circle = [12.0, 18.0, 3.0] }\nmove = 'wander'\n\
                     respawn_mode = 'never'\n",
                ),
            ] {
                files.insert(path.into(), text.as_bytes().to_vec());
            }
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/idlers");
    fs::create_dir_all(&folder).unwrap();
    let stills = ["idle-1", "idle-2", "idle-3"];
    fs::write(
        folder.join("capture.toml"),
        r#"
id = "idlers"
kind = "sequence"
viewport = { width = 1024, height = 768 }
[tolerance]
channel = 255
within = 1
mean = 255
reason = "The frames of the replays are compared with each other"
[[frames]]
file = "idle-1.png"
t = 0.0
[[frames]]
file = "idle-2.png"
t = 0.5
[[frames]]
file = "idle-3.png"
t = 1.0
"#,
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        "character = { name = \"ReplayIdler\", race = 1, class = 1, level = 1, zone = 1, position = [12, 0, 12], \
         heading = 0 }\n",
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.35\naction = 'mark'\nname = 'idle-1'\n\
         [[step]]\nt = 0.7\naction = 'mark'\nname = 'idle-2'\n\
         [[step]]\nt = 1.05\naction = 'mark'\nname = 'idle-3'\n",
    )
    .unwrap();
    for still in stills {
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join(format!("{still}.png")))
            .unwrap();
    }
    let release = content.join("channels/live.release");
    // A prompt network thread, one held up 6 ms before each message (three times the client's step boundary used to
    // wait in real time), and a prompt one again.
    let holds = ["0", "6", "0"];
    let mut logs = Vec::new();
    let mut reports = Vec::new();
    for (run, hold) in holds.iter().enumerate() {
        let report = fixture.path().join(format!("run-{run}"));
        let output = capture_cli_env(
            "--run-captures",
            &root,
            &release,
            &report,
            &[
                ("CS_CAPTURE_LOG", "replay_sync=debug"),
                ("CS_NET_TEST_HOLD_MS", hold),
            ],
        )
        .await;
        assert!(output.status.success(), "{}", describe(&output));
        logs.push(from_zone_entry(&String::from_utf8_lossy(&output.stderr)));
        reports.push(report.join("idlers"));
    }
    assert!(
        logs[0].len() > 20 && logs[0].iter().any(|line| line.contains("EntitySpawn")),
        "the replay synced {} steps from entry: {:#?}",
        logs[0].len(),
        logs[0]
    );
    let head =
        |line: Option<&String>| line.map(|line| line.split(": [").next().unwrap_or_default().to_owned());
    for (run, log) in logs.iter().enumerate().skip(1) {
        let step = (0..logs[0].len().max(log.len())).find(|&step| logs[0].get(step) != log.get(step));
        assert!(
            step.is_none(),
            "run {run} (network thread held {} ms) differs from run 0 at step +{} from zone entry: {:?} / {:?}\n\
             entries: {:?} / {:?}\n{:?}\n{:?}",
            holds[run],
            step.unwrap_or_default(),
            head(step.and_then(|step| logs[0].get(step))),
            head(step.and_then(|step| log.get(step))),
            head(logs[0].first()),
            head(log.first()),
            step.and_then(|step| logs[0].get(step)),
            step.and_then(|step| log.get(step)),
        );
    }
    let mut drawn: Vec<_> = walk(&reports[0])
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "actual.png"))
        .map(|path| path.strip_prefix(&reports[0]).unwrap().to_path_buf())
        .collect();
    drawn.sort();
    assert_eq!(drawn.len(), stills.len(), "{drawn:?}");
    let mut previous: Option<image::RgbaImage> = None;
    let mut changed = false;
    for still in &drawn {
        let first = image::open(reports[0].join(still)).unwrap().to_rgba8();
        for (run, report) in reports.iter().enumerate().skip(1) {
            let other = image::open(report.join(still)).unwrap().to_rgba8();
            let pixels = first.pixels().zip(other.pixels()).filter(|(a, b)| a != b).count();
            assert!(
                pixels == 0,
                "{} differs between run 0 and run {run} (network thread held {} ms) in {pixels} pixels",
                still.display(),
                holds[run]
            );
        }
        changed |= previous.is_some_and(|previous| previous != first);
        previous = Some(first);
    }
    // The stills are not all alike: the NPCs' idle and the wanderer moved between them.
    assert!(changed, "the stills {drawn:?} show no change");
}

/// Q-2023 (REF-030): what a replay on its virtual clock draws depends on its steps and the server's traffic only, not
/// on how long the client takes to load what it draws. An NPC stands in view, idling, in a look whose effect plug
/// turns a textured ring on the ground under it, a looping effect that starts with the look. The look loads on a
/// worker thread; the second replay's load workers stop for a while before the loads of a step
/// (`CS_LOAD_TEST_HOLD_MS`), as a busy machine holds them. Each replay still shows the look, starts its idle and its
/// ring at the same step: the stills are the same pixel for pixel, while the idle and the ring move between them.
#[tokio::test]
async fn ref_q2023_replays_draw_idles_and_a_looping_effect_the_same_however_long_loads_take() {
    use cs_formats::{
        effect::{self, Effect, EffectPart, GroundPart, PartCommon, PartKind},
        mesh::BlendFactor,
    };

    let ring = EffectPart {
        common: PartCommon {
            state: 0b0001_0010,
            src_factor: BlendFactor::SrcAlpha,
            dst_factor: BlendFactor::InvSrcAlpha,
            start_time: 0.0,
            life: 0.0,
            fade_in: 0.0,
            fade_out: 0.0,
            hide_time: 0.0,
            show_time: 0.0,
            offset: [0.0; 3],
            velocity: [0.0; 3],
            acceleration: [0.0; 3],
            // A quarter turn every half second or so.
            spin: [0.0, 3.0, 0.0],
            frame_rate: 3.0,
            frame_flags: 1,
            frames: vec![
                Some("textures/seq_frame_0.ktx2".into()),
                Some("textures/seq_frame_1.ktx2".into()),
            ],
        },
        kind: PartKind::Ground(GroundPart {
            size: [1.6, 1.6],
            grow: [0.0; 2],
            lift: 0.05,
            flags: 0,
        }),
    };
    let ring = effect::write(&Effect {
        life: 0.0,
        speed: 0.0,
        shake_delay: 0.0,
        forward: -1,
        flags: 0,
        parts: vec![ring],
    })
    .unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let content = fixture.path().join("content");
    fixture::release_with_roles(
        &content,
        |files| {
            fixture_files(files, false);
            files.insert("fx/ring.cseffect".into(), ring.clone());
            for (path, text) in [
                (
                    "fx/ring.csfxplug",
                    "[[entry]]\neffect = 'fx/ring.cseffect'\njoint = 0\n",
                ),
                (
                    "tables/looks.toml",
                    "[[row]]\nid = 1\nlabel = \"ReplayRing\"\ncharacter = \"characters/hero/hero.cschr\"\nbody = 1\n\
                     effect_plug = \"fx/ring.csfxplug\"\n",
                ),
                (
                    "tables/npc_templates.toml",
                    "[[row]]\nid = 1\nkind = 'npc'\nname = 'npc.gate_idler'\nlook = 1\nattackable = false\n",
                ),
                (
                    "tables/npc_combat.toml",
                    "[[row]]\nid = 1\nhp_max = 50\naggression = 'peaceful'\nidle_time = 0.3\n",
                ),
                (
                    "zones/synthetic.cszsrv",
                    "format = 1\nstart = { position = [12.0, 0.0, 12.0], heading = 0.0 }\n\
                     [[spawn]]\ntemplate = 1\nposition = [10.0, 0.0, 15.0]\nrespawn_mode = 'never'\n",
                ),
            ] {
                files.insert(path.into(), text.as_bytes().to_vec());
            }
        },
        &BTreeMap::new(),
    );
    let root = fixture.path().join("reference");
    let folder = root.join("hud/rings");
    fs::create_dir_all(&folder).unwrap();
    let stills = ["ring-1", "ring-2", "ring-3"];
    fs::write(
        folder.join("capture.toml"),
        r#"
id = "rings"
kind = "sequence"
viewport = { width = 1024, height = 768 }
[tolerance]
channel = 255
within = 1
mean = 255
reason = "The frames of the replays are compared with each other"
[[frames]]
file = "ring-1.png"
t = 0.0
[[frames]]
file = "ring-2.png"
t = 0.5
[[frames]]
file = "ring-3.png"
t = 1.0
"#,
    )
    .unwrap();
    fs::write(
        folder.join("start.toml"),
        "character = { name = \"ReplayRinger\", race = 1, class = 1, level = 1, zone = 1, position = [12, 0, 12], \
         heading = 0 }\n",
    )
    .unwrap();
    fs::write(
        folder.join("steps.toml"),
        "[[step]]\nt = 0.35\naction = 'mark'\nname = 'ring-1'\n\
         [[step]]\nt = 0.7\naction = 'mark'\nname = 'ring-2'\n\
         [[step]]\nt = 1.05\naction = 'mark'\nname = 'ring-3'\n",
    )
    .unwrap();
    for still in stills {
        image::RgbaImage::from_pixel(1024, 768, image::Rgba([0, 0, 0, 255]))
            .save(folder.join(format!("{still}.png")))
            .unwrap();
    }
    let release = content.join("channels/live.release");
    // Prompt loads, loads held up 300 ms (many steps of the replay's own pace), and prompt loads again.
    let holds = ["0", "300", "0"];
    let mut reports = Vec::new();
    let mut logs = Vec::new();
    for (run, hold) in holds.iter().enumerate() {
        let report = fixture.path().join(format!("run-{run}"));
        let output = capture_cli_env(
            "--run-captures",
            &root,
            &release,
            &report,
            &[
                ("CS_LOAD_TEST_HOLD_MS", hold),
                ("CS_CAPTURE_LOG", "replay_sync=debug"),
            ],
        )
        .await;
        assert!(output.status.success(), "{}", describe(&output));
        reports.push(report.join("rings"));
        let log =
            String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        logs.push(
            from_zone_entry(&log)
                .into_iter()
                .filter(|line| line.contains(" load: "))
                .collect::<Vec<_>>(),
        );
    }
    // The step diagnostic tells the NPC's look drawn, with its ring effect, at the same step and frame each run.
    assert!(
        logs[0]
            .iter()
            .any(|line| line.contains("drawn look") && !line.contains("effects 0")),
        "{:#?}",
        logs[0]
    );
    for (run, log) in logs.iter().enumerate().skip(1) {
        let first = logs[0].iter().zip(log).position(|(a, b)| a != b);
        assert!(
            first.is_none() && logs[0].len() == log.len(),
            "the load diagnostic of run {run} (loads held {} ms) differs from run 0's at line {first:?}:\n{:#?}\n{:#?}",
            holds[run],
            logs[0],
            log
        );
    }
    let mut drawn: Vec<_> = walk(&reports[0])
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "actual.png"))
        .map(|path| path.strip_prefix(&reports[0]).unwrap().to_path_buf())
        .collect();
    drawn.sort();
    assert_eq!(drawn.len(), stills.len(), "{drawn:?}");
    let mut previous: Option<image::RgbaImage> = None;
    let mut changed = false;
    for still in &drawn {
        let first = image::open(reports[0].join(still)).unwrap().to_rgba8();
        for (run, report) in reports.iter().enumerate().skip(1) {
            let other = image::open(report.join(still)).unwrap().to_rgba8();
            let pixels = first.pixels().zip(other.pixels()).filter(|(a, b)| a != b).count();
            assert!(
                pixels == 0,
                "{} differs between run 0 and run {run} (loads held {} ms) in {pixels} pixels",
                still.display(),
                holds[run]
            );
        }
        changed |= previous.is_some_and(|previous| previous != first);
        previous = Some(first);
    }
    // The stills are not all alike: the idle and the ring moved between them.
    assert!(changed, "the stills {drawn:?} show no change");
}

/// [`capture_cli`] with `env` set for the client.
async fn capture_cli_env(
    mode: &str,
    input: &Path,
    release: &Path,
    report: &Path,
    env: &[(&str, &str)],
) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_cs-client"));
    command
        .arg("--dev")
        .arg(mode)
        .arg(input)
        .arg("--content")
        .arg(release)
        .arg("--report")
        .arg(report)
        .envs(env.iter().copied());
    tokio::task::spawn_blocking(move || command.output())
        .await
        .unwrap()
        .unwrap()
}

/// The replay's per-step sync lines (`replay_sync`) from the step that received `ZoneEntered` on, each with its step
/// counted from that step.
fn from_zone_entry(log: &str) -> Vec<String> {
    let lines: Vec<(u64, String)> = log
        .lines()
        .filter_map(|line| {
            let rest = &line[line.find("replay_sync")?..];
            let rest = &rest[rest.find("step ")? + "step ".len()..];
            let (step, rest) = rest.split_once(' ')?;
            Some((step.parse().ok()?, rest.to_owned()))
        })
        .collect();
    let Some(entry) = lines.iter().position(|(_, line)| line.contains("ZoneEntered")) else {
        return Vec::new();
    };
    let mut entered = lines.into_iter().skip(entry).peekable();
    let Some(&(first, _)) = entered.peek() else {
        return Vec::new();
    };
    entered
        .map(|(step, line)| format!("+{} {line}", step - first))
        .collect()
}
