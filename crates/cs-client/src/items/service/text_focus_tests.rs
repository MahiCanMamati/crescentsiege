#![allow(clippy::unwrap_used)]

//! IWN-086 (Q-1893): staging that shows `edit_name` gives it the text focus without a click, and a click elsewhere
//! in the window keeps it there.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use cs_formats::{
    font::roles,
    layout::{self, registry},
    strings::{self, Catalog},
    table::{NoResolver, SourceOptions, Table, compile_with_schema},
};
use cs_profile::{
    MANIFEST_ID, MemorySource, Profile,
    engine::{
        engine_tables,
        items_ui::{Options, Rows, layouts::Layouts},
        profile_schema,
    },
};
use cs_ui::{
    CursorShape, ImePurpose, UiPlatform, UiRuntime,
    controls::Controls,
    input::{CursorPosition, InputSampler, KeyboardEvent, MouseButtonState, TextEvent, UiInput},
    placement::UiScale,
    text::TextEngine,
};

use super::*;
use crate::items::core::Player;

const WINDOW: &str = "item_service";
const ASSET: &str = "ui/item-service-fixture.cslayout";
const NPC: EntityId = 41;
/// A service that asks for secret text once an item is staged.
const SECRET: u16 = 1;
/// A service that asks for no text.
const PLAIN: u16 = 2;
const CONFIRM_TEXT: &str = "Seal this item?";
const TEXT_NEEDED: &str = "Type the password first.";

const SERVICES: &str = r#"
[[row]]
id = 1
key = "fixture_seal"
text = "secret"
confirm = "fixture.service.confirm"
inputs = [{ role = 0, key = "target", slots = 1, required = 1, accept = "true" }]
outcomes = [{ id = 1, key = "done", animation = "none" }]
[[row]]
id = 2
key = "fixture_plain"
confirm = "fixture.service.confirm"
inputs = [{ role = 0, key = "target", slots = 1, required = 1, accept = "true" }]
outcomes = [{ id = 1, key = "done", animation = "none" }]
"#;

const LAYOUT: &str = r"format=1
design_size=[800,600]
[root]
kind='window'
rect=[100,100,300,250]
[[root.children]]
id='edit_name'
kind='entry'
rect=[10,10,190,25]
font={role='ui',size=10}
[[root.children]]
id='str_label'
kind='text'
rect=[10,30,190,45]
font={role='ui',size=10}
[[root.children]]
id='btn_ok'
kind='button'
rect=[10,110,60,130]
[[root.children]]
id='btn_cancel'
kind='button'
rect=[70,110,120,130]
";

struct Platform;

impl UiPlatform for Platform {
    fn set_ime_allowed(&mut self, _allowed: bool) {}
    fn set_ime_purpose(&mut self, _purpose: ImePurpose) {}
    fn set_ime_cursor_area(&mut self, _rect: Rect) {}
    fn clipboard_text(&mut self) -> Option<String> {
        None
    }
    fn set_clipboard_text(&mut self, _text: &str) {}
    fn set_cursor_shape(&mut self, _shape: CursorShape) {}
}

type Rect = [i32; 4];

struct Fixture {
    profile: Profile,
    rows: Rows,
    catalog: Catalog,
    tables: BTreeMap<String, Table>,
    player: Player,
    ui: UiRuntime,
    controls: Controls,
    random: Pcg32,
    windows: Windows,
    service: Service,
    core: Core,
}

macro_rules! data {
    ($fixture:expr, $options:expr) => {
        Data {
            profile: &$fixture.profile,
            item_profile: None,
            tables: &$fixture.tables,
            catalog: &$fixture.catalog,
            language: "en",
            player: &$fixture.player,
            rows: &$fixture.rows,
            options: &$options,
        }
    };
}

impl Fixture {
    /// The `item_service` window open on service `id`, with one item in the first bag place.
    fn open(id: u16) -> Self {
        let compiled = compile_with_schema(
            engine_tables().unwrap().get("item_services").unwrap(),
            "tables/item_services.toml",
            SERVICES.as_bytes(),
            &NoResolver,
            &SourceOptions::default(),
        )
        .unwrap();
        let source = MemorySource::new()
            .with(MANIFEST_ID, "name='service-fixture'\nversion='1.0.0'\nprofile_api='3.0'")
            .with("profile/ui/items.toml", "[iwn]\n")
            .with(
                "strings/en/items.toml",
                "items.cannot_equip = 'Cannot equip'\nitems.destroy_confirm = 'Destroy?'\n[items.count]\nquantity = 'Quantity'",
            )
            .with(cs_profile::compiled_table_id("item_services"), compiled.bytes.clone());
        let profile = Profile::load(&source, &profile_schema().unwrap(), &engine_tables().unwrap()).unwrap();
        let mut tables = BTreeMap::new();
        tables.insert(
            "item_services".to_owned(),
            Table::from_bytes(&compiled.bytes).unwrap(),
        );
        let mut catalog = Catalog::new("en").unwrap();
        for (name, text) in [
            ("fixture", format!("fixture.service.confirm = '{CONFIRM_TEXT}'")),
            ("items", format!("items.service.text_needed = '{TEXT_NEEDED}'")),
        ] {
            let table = strings::parse_source("en", name, text.as_bytes()).unwrap();
            catalog
                .insert(
                    &format!("strings/en/{name}.csstr"),
                    strings::write(&table).unwrap(),
                )
                .unwrap();
        }
        let registry =
            registry::read(format!("[{WINDOW}]\nplace='file'\nlayout={ASSET:?}").as_bytes()).unwrap();
        let mut manager = WindowManager::new(registry.clone(), [800, 600], UiScale::default()).unwrap();
        let layout = layout::read(LAYOUT.as_bytes()).unwrap();
        manager.insert_layout(
            ASSET.into(),
            layout::read(layout::write(&layout).unwrap().as_bytes()).unwrap(),
        );
        let mut windows = Windows::default();
        windows.register(
            &mut manager,
            Layouts::new(&profile, |name| tables.get(name)),
            1,
            &registry,
        );
        let font =
            Arc::<[u8]>::from(&include_bytes!("../../../../cs-testdata/fixtures/captures/regular.ttf")[..]);
        let font_roles = roles::read(b"[roles.ui]\nregular='fonts/fixture.ttf'").unwrap();
        let mut core = Core::default();
        core.copy.areas.insert(1, 4);
        core.copy.slots.insert(
            (1, 0),
            ItemInst {
                serial: 9,
                item: 100,
                count: 1,
                durability: 0,
                state: 0,
                expires: None,
                props: Vec::new(),
            },
        );
        let mut fixture = Self {
            rows: Rows::from_profile(&profile),
            profile,
            catalog,
            tables,
            player: Player {
                hp: 1,
                ..Default::default()
            },
            ui: UiRuntime::new(manager, InputSampler::new(Duration::from_millis(500), 5)),
            controls: Controls::new(
                TextEngine::new(font_roles, |_| Some(font.clone())).unwrap(),
                Default::default(),
            ),
            random: Pcg32::new(7, 1),
            windows,
            service: Service::default(),
            core,
        };
        let options = Options::from_profile(&fixture.profile);
        let data = data!(fixture, options);
        fixture.service.open(
            &mut fixture.core,
            &mut fixture.ui.windows,
            &fixture.windows,
            &data,
            NPC,
            id,
        );
        assert!(fixture.service.session.is_some(), "service {id} opens");
        fixture.frame(UiInput::default());
        fixture
    }

    /// One client frame: the service's refresh, the UI's input, then the service's input; its effects.
    fn frame(&mut self, input: UiInput) -> Vec<Effect> {
        let options = Options::from_profile(&self.profile);
        let data = data!(self, options);
        let ui = &mut self.ui.windows;
        let mut effects =
            self.service
                .reconcile(&mut self.core, ui, &self.windows, &data, (0.0, &mut self.random));
        self.service.refresh(&self.core, ui, &self.windows, &data);
        let frame = self.ui.frame_sampled(
            input,
            Duration::from_millis(16),
            &mut Platform,
            &mut self.controls,
        );
        effects.extend(
            self.service
                .input(
                    &mut self.core,
                    &mut self.ui.windows,
                    &self.windows,
                    &data,
                    &frame,
                    (0.0, self.controls.text_metrics(), &mut self.random),
                )
                .unwrap_or_default(),
        );
        effects
    }

    /// Stages the bag's item as the service's target (IWN-087), as a press on a copy cell would.
    fn stage(&mut self) {
        let options = Options::from_profile(&self.profile);
        let data = data!(self, options);
        let session = self.service.session.as_mut().unwrap();
        session.stage(
            &mut self.core,
            &self.ui.windows,
            &data,
            (1, 0),
            9,
            std::iter::once(RoleCell { role: 0, index: 0 }),
        );
        assert_eq!(session.staged.len(), 1, "the item is staged");
    }

    fn window(&self) -> WindowId {
        self.service.window().unwrap()
    }

    fn node(&self, role: &str) -> NodeId {
        self.windows.control(&self.ui.windows, WINDOW, role).unwrap()
    }

    fn focused(&self) -> Option<NodeId> {
        self.ui
            .windows
            .window(self.window())
            .unwrap()
            .tree
            .focused_entry()
    }

    fn visible(&self, role: &str) -> bool {
        self.ui
            .windows
            .window(self.window())
            .unwrap()
            .tree
            .is_visible(self.node(role))
    }

    fn text(&self, role: &str) -> String {
        let tree = &self.ui.windows.window(self.window()).unwrap().tree;
        tree.node(self.node(role))
            .unwrap()
            .text
            .clone()
            .unwrap_or_default()
    }

    /// A left press and release at the centre of `role`; the effects of both frames.
    fn click(&mut self, role: &str) -> Vec<Effect> {
        let [l, t, r, b] = self
            .ui
            .windows
            .window(self.window())
            .unwrap()
            .tree
            .node(self.node(role))
            .unwrap()
            .rect;
        let cursor = Some(CursorPosition {
            x: f64::from(l + r) / 2.0,
            y: f64::from(t + b) / 2.0,
        });
        let mut effects = self.frame(UiInput {
            cursor,
            left: MouseButtonState {
                press: true,
                held: true,
                ..MouseButtonState::default()
            },
            ..UiInput::default()
        });
        effects.extend(self.frame(UiInput {
            cursor,
            left: MouseButtonState {
                release: true,
                ..MouseButtonState::default()
            },
            ..UiInput::default()
        }));
        effects
    }

    fn type_text(&mut self, text: &str) {
        self.frame(UiInput {
            keyboard: vec![KeyboardEvent::Text(TextEvent::Chars(text.into()))],
            ..UiInput::default()
        });
    }

    fn text_needed(&self) -> bool {
        self.core.notices.iter().any(|notice| notice.text == TEXT_NEEDED)
    }
}

fn confirms(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::YesNo { id: CONFIRM, text } if text == CONFIRM_TEXT))
}

// IWN-086 (Q-1893): staging shows `edit_name` with the text focus, so typed text lands in it with no click and
// `btn_ok` reaches the confirmation, not "text needed"; a click on `str_label` leaves the focus where it is.
#[test]
fn iwn_086_staging_focuses_the_secret_entry_and_a_label_click_keeps_it() {
    let mut f = Fixture::open(SECRET);
    // The press that stages the item lands in the window.
    f.click("str_label");
    assert!(!f.visible("edit_name"), "no entry before an item is staged");
    assert_eq!(f.focused(), None);
    f.stage();
    f.frame(UiInput::default());
    assert!(f.visible("edit_name") && f.visible("str_label"));
    let entry = f.node("edit_name");
    assert_eq!(f.focused(), Some(entry), "staging focuses edit_name");

    f.type_text("abc");
    assert_eq!(f.text("edit_name"), "abc", "typed characters land in edit_name");

    let effects = f.click("str_label");
    assert!(effects.is_empty(), "{effects:?}");
    assert_eq!(f.focused(), Some(entry), "a click on str_label keeps the focus");
    f.type_text("d");
    assert_eq!(f.text("edit_name"), "abcd");

    let effects = f.click("btn_ok");
    assert!(confirms(&effects), "btn_ok asks to confirm: {effects:?}");
    assert!(!f.text_needed(), "the text is there");
}

// IWN-086: the focus is given on the change from hidden to shown only; an entry the player leaves keeps no
// focus forced back on later frames, and a service with no text focuses nothing.
#[test]
fn iwn_086_focus_is_given_once_and_never_for_a_service_without_text() {
    let mut f = Fixture::open(SECRET);
    f.stage();
    f.frame(UiInput::default());
    let entry = f.node("edit_name");
    assert_eq!(f.focused(), Some(entry));
    let tree = &mut f.ui.windows.window_mut(f.window()).unwrap().tree;
    tree.focus_entry(None);
    for _ in 0..3 {
        f.frame(UiInput::default());
    }
    assert_eq!(f.focused(), None, "focus is not forced back every frame");

    let mut f = Fixture::open(PLAIN);
    f.click("str_label");
    f.stage();
    for _ in 0..3 {
        f.frame(UiInput::default());
    }
    assert!(!f.visible("edit_name"));
    assert_eq!(f.focused(), None, "a service with no text focuses nothing");
    let effects = f.click("btn_ok");
    assert!(confirms(&effects), "{effects:?}");
}
