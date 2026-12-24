#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    fs,
    path::Path,
    rc::Rc,
    time::Duration,
};

use cs_client::{
    front::{
        FrontCommand, FrontOptions, FrontRuntime, Screen, ScreenAction, SessionPort,
        messages::{ClientMessage, Credential, ServerMessage, SessionRole, WorldRuler},
        roles::FrontContent,
        screens::splash::SplashDisplay,
        session::{SessionError, SessionEvent},
        stub::{StubConfig, StubPort},
    },
    settings::store::SettingsStore,
};
use cs_engine::{
    clock::FrameClock,
    frame::{FrameHost, FrameLoop, FrameStep},
};
use cs_platform::{
    input::{
        ButtonState, CursorPosition, InputEvent, KeyCode, KeyEvent, KeyLocation, LogicalKey, MouseButton,
        NamedKey, PhysicalKey, TextEvent, WheelSource, WheelSteps,
    },
    log::{LogSettings, build_subscriber},
};
use cs_profile::{
    MemorySource, Profile,
    engine::{engine_tables, profile_schema},
};
use cs_testdata::front::login as data;
use cs_ui::{
    BoxAnswer, NodeId,
    draw::{UiDrawList, UiTexture},
    tree::UiNode,
    windows::WindowId,
};

struct Driver {
    front: FrontRuntime,
    clock: FrameLoop,
}

impl Driver {
    fn new(source: &MemorySource, stub: &str, size: [u32; 2]) -> Self {
        Self::with_port(source, Box::new(stub_port(stub)), size)
    }

    fn with_port(source: &MemorySource, port: Box<dyn SessionPort>, viewport: [u32; 2]) -> Self {
        Self::with_options(
            source,
            port,
            FrontOptions {
                viewport,
                ..FrontOptions::default()
            },
        )
    }

    fn with_options(source: &MemorySource, port: Box<dyn SessionPort>, options: FrontOptions) -> Self {
        let schema = profile_schema().unwrap();
        let tables = engine_tables().unwrap();
        let profile = Profile::load(source, &schema, &tables).unwrap();
        let options = FrontOptions {
            startup: cs_client::front::StartupChecks {
                developer: true,
                manifests_match: true,
                launch_token_valid: false,
            },
            login_host: "fixture-service".into(),
            ..options
        };
        Self {
            front: FrontRuntime::new(
                options,
                Profile::defaults(&schema, &tables),
                FrontContent::load(profile, source),
                port,
            )
            .unwrap(),
            clock: FrameLoop::new(
                FrameClock::new(Duration::from_millis(100), Some("0.033333333".parse().unwrap())),
                true,
            ),
        }
    }

    fn frame(&mut self) {
        self.clock.run(&mut self.front);
    }

    fn until(&mut self, condition: impl Fn(&FrontRuntime) -> bool) {
        for _ in 0..40 {
            if condition(&self.front) {
                return;
            }
            self.frame();
        }
        assert!(condition(&self.front), "{:?}", self.front.state());
    }

    fn action(&mut self, action: ScreenAction) {
        self.front.queue_action(action);
        self.frame();
    }

    fn key(&mut self, logical: NamedKey, physical: KeyCode) {
        for state in [ButtonState::Pressed, ButtonState::Released] {
            self.front.queue_input(InputEvent::Key(KeyEvent {
                physical: PhysicalKey::Code(physical),
                logical: LogicalKey::Named(logical),
                location: KeyLocation::Standard,
                state,
                repeat: false,
                synthetic: false,
            }));
        }
        self.frame();
    }

    fn click_at(&mut self, x: i32, y: i32) {
        for state in [ButtonState::Pressed, ButtonState::Released] {
            self.front.queue_input(InputEvent::MouseButton {
                button: MouseButton::Left,
                state,
                position: CursorPosition {
                    x: f64::from(x),
                    y: f64::from(y),
                },
                synthetic: false,
            });
            self.frame();
        }
    }

    fn click(&mut self, window: &str, path: &str) {
        let [l, t, r, b] = self.node(window, path).rect;
        self.click_at((l + r) / 2, (t + b) / 2);
    }

    fn id(&self, name: &str) -> WindowId {
        self.front.ui.windows.named_window(name).unwrap()
    }

    fn node_id(&self, window: &str, path: &str) -> NodeId {
        self.front
            .ui
            .windows
            .window(self.id(window))
            .unwrap()
            .tree
            .find(path.split('/'))
            .unwrap()
    }

    fn node(&self, window: &str, path: &str) -> &UiNode {
        self.front
            .ui
            .windows
            .window(self.id(window))
            .unwrap()
            .tree
            .node(self.node_id(window, path))
            .unwrap()
    }

    fn panel(&self, path: &str) -> &UiNode {
        self.node("login", path)
    }

    fn submit(&mut self) {
        self.action(ScreenAction::LoginSubmit {
            account: Credential(data::ACCOUNT.into()),
            password: Credential(data::PASSWORD.into()),
        });
    }

    fn worlds(&mut self) {
        self.until(|front| front.screen() == Screen::Login);
        self.submit();
        self.until(|front| !front.worlds().is_empty());
    }

    fn connect(&mut self, world: u16) {
        self.action(ScreenAction::WorldListConnect { world });
    }

    fn role(&mut self, role: &str) -> cs_client::front::roles::PostedBox {
        self.until(|front| {
            front
                .state()
                .boxes
                .last()
                .is_some_and(|posted| posted.role == role)
        });
        self.front.state().boxes.pop().unwrap()
    }

    fn answer(&mut self, role: &str, answer: BoxAnswer) {
        self.action(ScreenAction::BoxAnswer {
            role: role.into(),
            answer,
            text: None,
        });
    }

    fn entries(&self) -> Vec<([i32; 4], String, Vec<String>)> {
        let mut entries: Vec<_> = self
            .front
            .ui
            .windows
            .visible()
            .filter(|(_, window)| window.name() == "world_entry")
            .map(|(_, window)| {
                let tree = &window.tree;
                let name = tree.find(["entry", "name"]).and_then(|id| tree.node(id)).unwrap();
                (
                    window.rect(),
                    name.text.clone().unwrap(),
                    tree.visible_nodes()
                        .filter(|(_, node)| node.control_id.starts_with("gauge_"))
                        .map(|(_, node)| node.control_id.clone())
                        .collect(),
                )
            })
            .collect();
        entries.sort_by_key(|([_, top, _, _], _, _)| *top);
        entries
    }

    fn selected_world(&self) -> Option<String> {
        self.front
            .ui
            .windows
            .visible()
            .filter(|(_, window)| window.name() == "world_entry")
            .filter_map(|(_, window)| window.tree.node(window.tree.find(["entry", "name"])?))
            .find(|node| colour(node) == 0xff00_ff00)
            .and_then(|node| node.text.clone())
    }
}

fn colour(node: &UiNode) -> u32 {
    let cs_formats::layout::NodeKind::Text(text) = &node.kind else {
        panic!("expected text control")
    };
    text.colour
}

fn stub_port(stub: &str) -> StubPort {
    StubConfig::parse(stub.as_bytes())
        .unwrap()
        .into_port(3, "|")
        .unwrap()
}

fn fixture(two_nations: bool, confirmation: bool) -> MemorySource {
    data::source(two_nations, confirmation).unwrap()
}

/// Names the test a child process runs.
const CHILD: &str = "CS_CLIENT_TEST_PROCESS";

/// True in the child process that runs `test`; elsewhere runs that test alone in a child process, asserts that it ran
/// and passed, and returns false. `tracing` caches whether a call site's events are wanted the first time any thread
/// reaches it; a test thread without a subscriber that reaches a shared call site first, while another test's scoped
/// subscriber is the only one registered, hides that call site's lines from that test. A test that reads lines from
/// call sites other tests also reach therefore runs alone.
fn alone(test: &str) -> bool {
    if std::env::var(CHILD).is_ok_and(|child| child == test) {
        return true;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, test)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{test} in its own process: {output:?}"
    );
    false
}

fn default_driver(source: &MemorySource, fields: &str, answers: &str) -> Driver {
    Driver::new(source, &data::stub(fields, answers), [1024, 768])
}

type HelloChange = fn(&mut u64, &mut [u8; 32]);

struct ReleasePort {
    stub: StubPort,
    change_hello: Option<(SessionRole, HelloChange)>,
    closed: Rc<Cell<Option<SessionRole>>>,
}

impl SessionPort for ReleasePort {
    fn advance(&mut self, now: f64) {
        self.stub.advance(now);
    }

    fn connect(&mut self, role: SessionRole, host: &str, port: u16) -> Result<(), SessionError> {
        self.stub.connect(role, host, port)
    }

    fn send(&mut self, role: SessionRole, message: ClientMessage) -> Result<(), SessionError> {
        if let Some((rejected, _)) = self.change_hello
            && role == rejected
        {
            assert!(matches!(message, ClientMessage::Hello { .. }));
        }
        self.stub.send(role, message)
    }

    fn close(&mut self, role: SessionRole) {
        self.closed.set(Some(role));
        self.stub.close(role);
    }

    fn poll(&mut self) -> Option<SessionEvent> {
        let mut event = self.stub.poll()?;
        if let Some((changed, change)) = self.change_hello
            && let SessionEvent::Message {
                role,
                message:
                    ServerMessage::HelloOk {
                        content_release,
                        release_hash,
                        ..
                    },
            } = &mut event
            && *role == changed
        {
            change(content_release, release_hash);
        }
        Some(event)
    }
}

fn release_driver(
    change_hello: Option<(SessionRole, HelloChange)>,
) -> (Driver, Rc<Cell<Option<SessionRole>>>) {
    let options = FrontOptions {
        content_release: 7,
        release_hash: [0x6b; 32],
        ..FrontOptions::default()
    };
    let mut config = StubConfig::parse(data::stub("", "").as_bytes()).unwrap();
    config.default_content_release(options.content_release, options.release_hash);
    let closed = Rc::new(Cell::new(None));
    let port = ReleasePort {
        stub: config.into_port(3, "|").unwrap(),
        change_hello,
        closed: Rc::clone(&closed),
    };
    let source = fixture(true, false).with(
        "strings/en/front.toml",
        format!(
            "{}\n\"front.startup.outdated\" = \"Update through the launcher.\"",
            data::STRINGS
        ),
    );
    (Driver::with_options(&source, Box::new(port), options), closed)
}

#[test]
fn t_ses_002_matching_release_allows_login_and_world_entry() {
    let (mut driver, _) = release_driver(None);
    driver.worlds();
    driver.connect(1);
    driver.until(|front| front.screen() == Screen::NationSelect);
}

#[test]
fn t_ses_002_same_number_different_hash_disconnects_both_roles() {
    assert_release_refused(|_, hash| hash[31] ^= 1);
}

#[test]
fn t_ses_002_different_number_disconnects_both_roles() {
    assert_release_refused(|number, _| *number += 1);
}

fn assert_release_refused(change: HelloChange) {
    for role in [SessionRole::Login, SessionRole::World] {
        let (mut driver, closed) = release_driver(Some((role, change)));
        if role == SessionRole::Login {
            driver.until(|front| front.screen() == Screen::Login);
            driver.submit();
        } else {
            driver.worlds();
            driver.connect(1);
        }
        let posted = driver.role("startup.outdated");
        assert_eq!(posted.text, "Update through the launcher.");
        assert_eq!(
            posted.behaviour,
            cs_profile::engine::front::MessageBehaviour::Quit
        );
        assert_eq!(closed.get(), Some(role));
    }
}

#[test]
fn t_gst_04_splash_samples_at_30_hz_skip_and_capture_override() {
    let source = fixture(false, false).with("profile/front/splash.toml", data::SPLASH);
    let mut driver = default_driver(&source, "", "");
    driver.until(|front| front.screen() == Screen::Splash);
    let started = driver.front.front_time().now;
    assert_eq!(driver.front.backdrop(), 0xff10_2030);
    let splash = driver.id("splash");
    assert_eq!(driver.front.ui.windows.focused(), Some(splash));
    assert_eq!(
        driver.front.ui.windows.window(splash).unwrap().rect(),
        [448, 336, 576, 432]
    );
    driver.click_at(10, 10);
    assert_eq!(driver.front.screen(), Screen::Splash);
    while driver.front.screen() == Screen::Splash {
        let t = driver.front.front_time().now - started;
        let mut begin = 0.0;
        let expected = [1.5, 1.0, 1.5, 1.5, 1.5]
            .into_iter()
            .enumerate()
            .find_map(|(i, fade)| {
                let end = begin + fade * 2.0 + 1.4;
                let phase = t - begin;
                begin = end;
                (t < end).then(|| (i + 1, (phase / fade).min((end - t) / fade).clamp(0.0, 1.0)))
            });
        let mut draw = UiDrawList::default();
        driver.front.draw_ui(&mut draw);
        assert!(driver.node("splash", "unlisted").hidden);
        let logos = draw
            .quads
            .iter()
            .filter_map(|quad| match &quad.texture {
                UiTexture::Asset(id) => Some((id.as_str(), quad.colour >> 24)),
                _ => None,
            })
            .collect::<Vec<_>>();
        if let Some((group, opacity)) = expected {
            let display = driver.front.splash_display().unwrap();
            assert_eq!(display.group, group);
            assert!((display.opacity - opacity).abs() < 1.0 / 255.0);
            assert_eq!(
                logos,
                [(
                    format!("ui/logo-{group}.ktx2").as_str(),
                    (opacity * 255.0).round() as u32
                )]
            );
        } else {
            assert!(logos.is_empty());
        }
        driver.frame();
    }
    assert!((driver.front.front_time().now - started - 21.0).abs() <= 0.034);
    for (skip, click_skips) in [("key", false), ("key_or_click", true), ("none", false)] {
        let mut driver = default_driver(
            &source.clone().with(
                "profile/front/splash.toml",
                format!("skip = '{skip}'\n{}", data::SPLASH),
            ),
            "",
            "",
        );
        driver.until(|front| front.screen() == Screen::Splash);
        let held = SplashDisplay {
            group: 4,
            opacity: 0.5,
        };
        driver.front.set_splash_override(Some(held));
        driver.click_at(10, 10);
        assert_eq!(driver.front.screen() == Screen::Login, click_skips);
        if !click_skips {
            assert_eq!(driver.front.splash_display(), Some(held));
            driver.key(NamedKey::Escape, KeyCode::Escape);
            driver.frame();
            assert_eq!(driver.front.screen() == Screen::Splash, skip == "none");
        }
    }
}

#[test]
fn gst_003_disabled_ui_ignores_pointer_and_box_keys_but_allows_splash_skip() {
    let source = fixture(false, false).with("profile/front/splash.toml", data::SPLASH);
    let mut driver = default_driver(&source, "", "");
    driver.until(|front| front.screen() == Screen::Splash);
    assert!(driver.front.post_box("connection.lost", &[]));
    let tree = &driver.front.ui.messages.focused().unwrap().tree;
    let [l, t, r, b] = tree.node(tree.find(["ok"]).unwrap()).unwrap().rect;
    driver.front.set_ui_input_enabled(false);
    driver.click_at((l + r) / 2, (t + b) / 2);
    assert_eq!(driver.front.state().boxes[0].role, "connection.lost");
    assert_eq!(driver.front.state().exit_code, None);
    driver.key(NamedKey::Enter, KeyCode::Enter);
    driver.until(|front| front.screen() == Screen::Login);
    assert!(driver.front.state().boxes.is_empty());
    assert_eq!(driver.front.state().exit_code, None);

    driver.front.set_ui_input_enabled(false);
    driver.click("login", "panel_account/quit");
    assert_eq!(driver.front.state().exit_code, None);
    driver.front.set_ui_input_enabled(true);
    driver.click("login", "panel_account/quit");
    assert_eq!(driver.front.state().exit_code, Some(0));
}

#[test]
fn gst_011_login_capture_widens_hit_area_without_moving_controls() {
    let source = fixture(false, false);
    let mut driver = default_driver(&source, "", "");
    driver.until(|front| front.screen() == Screen::Login);
    let login = driver.id("login");
    assert_eq!(driver.front.ui.windows.focused(), Some(login));
    let tree = &driver.front.ui.windows.window(login).unwrap().tree;
    let origin = CursorPosition { x: 0.0, y: 0.0 };
    assert!(tree.hit_root(origin));
    assert!(tree.hit_root(CursorPosition { x: 1023.0, y: 767.0 }));

    let actual = driver.panel("panel_account/account").rect;
    driver.front.close_window("login");
    let ordinary = driver.front.open_window("login", false, false).unwrap();
    assert_eq!(driver.panel("panel_account/account").rect, actual);
    assert!(
        !driver
            .front
            .ui
            .windows
            .window(ordinary)
            .unwrap()
            .tree
            .hit_root(origin)
    );
}

#[test] // UIS-052, GST-011 (Q-2047): on the login screen a click on a box's `ok` does not reach the login button beneath
// it.
fn uis_052_a_click_on_a_login_box_ok_does_not_reach_the_login_button_beneath() {
    let source = fixture(false, false);
    let mut driver = default_driver(&source, "", "");
    driver.until(|front| front.screen() == Screen::Login);
    use cs_formats::strings::format::Value;
    assert!(driver.front.post_box(
        "world.login_failed",
        &[("code", Value::UInt(23)), ("server", Value::Text("Sample"))],
    ));
    driver.frame();
    let tree = &driver.front.ui.messages.focused().unwrap().tree;
    let ok = tree.node(tree.find(["ok"]).unwrap()).unwrap().rect;
    let submit = driver.node_id("login", "panel_account/submit");
    let login = driver.id("login");
    driver
        .front
        .ui
        .windows
        .window_mut(login)
        .unwrap()
        .tree
        .node_mut(submit)
        .unwrap()
        .hit = Some(ok);
    let [l, t, r, b] = ok;
    let position = CursorPosition {
        x: f64::from(l + r) / 2.0,
        y: f64::from(t + b) / 2.0,
    };
    for state in [ButtonState::Pressed, ButtonState::Released] {
        driver.front.queue_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            state,
            position,
            synthetic: false,
        });
        driver.frame();
        assert_eq!(
            driver.panel("panel_account/submit").button_visual,
            cs_ui::tree::ButtonVisual::Normal,
            "{state:?}"
        );
    }
    assert!(driver.front.state().boxes.is_empty());
}

#[test]
fn gst_013_014_messages_use_named_arguments_and_optional_titles() {
    let strings = cs_formats::strings::parse_source(
        "en", "front", format!(
            "{}\n'front.fixture.refusal' = 'Refused by {{server}}'\n'front.fixture.title' = 'Refusal {{code}} at {{server}}'",
            data::STRINGS
        ).as_bytes(),
    ).unwrap();
    let source = fixture(false, false)
        .with(
            "profile/front/messages.toml",
            "'world.login_failed' = { text = 'front.fixture.refusal', title = 'front.fixture.title' }",
        )
        .with(
            "strings/en/front.csstr",
            cs_formats::strings::write(&strings).unwrap(),
        );
    let mut driver = default_driver(&source, "", "");
    driver.until(|front| front.screen() == Screen::Login);
    use cs_formats::strings::format::Value;
    assert!(driver.front.post_box(
        "world.login_failed",
        &[("code", Value::UInt(23)), ("server", Value::Text("Sample"))],
    ));
    let posted = driver.role("world.login_failed");
    assert_eq!(posted.text_id, "front.fixture.refusal");
    assert_eq!(posted.text, "Refused by Sample");
    assert_eq!(posted.title.as_deref(), Some("Refusal 23 at Sample"));
    assert_eq!(posted.style, cs_profile::engine::front::MessageStyle::Ok);
    assert!(driver.front.post_box("login.full", &[]));
    let fallback = driver.role("login.full");
    assert_eq!(fallback.text_id, "front.login.full");
    assert_eq!(fallback.title, None);
}

#[test]
fn gst_041_account_panel_guards_submit_and_handles_options_and_homepage() {
    use cs_profile::engine::front::{MessageBehaviour, MessageStyle};

    let source = fixture(false, false).with(
        "profile/front/front.toml",
        "[login]\noptions_confirm = true\nhomepage_exits = false",
    );
    let mut driver = Driver::with_options(
        &source,
        Box::new(stub_port(&data::stub("", ""))),
        FrontOptions {
            allow_registration: false,
            ..FrontOptions::default()
        },
    );
    driver.until(|front| front.screen() == Screen::Login);
    driver.click("login", "panel_account/submit");
    driver.click("login", "panel_account/homepage");
    assert!(driver.front.state().boxes.is_empty());
    assert!(driver.front.take_commands().is_empty());
    assert!(!driver.front.dispatch(ScreenAction::LoginRegister {
        account: Credential(data::ACCOUNT.into()),
        password: Credential(data::PASSWORD.into()),
    }));
    driver.click("login", "panel_account/options");
    let options = driver.role("login.options");
    assert_eq!(
        (options.style, options.behaviour),
        (MessageStyle::YesNo, MessageBehaviour::Options)
    );
    driver.submit();
    assert_eq!(driver.front.state().boxes.len(), 1);
    driver.answer("login.options", BoxAnswer::No);
    assert!(driver.front.take_commands().is_empty());
    driver.action(ScreenAction::LoginOptions);
    driver.answer("login.options", BoxAnswer::Yes);
    assert_eq!(driver.front.take_commands(), [FrontCommand::OpenOptions]);

    for exits in [false, true] {
        let source = fixture(false, false).with(
            "profile/front/front.toml",
            format!("[login]\nhomepage_exits = {exits}"),
        );
        let mut driver = Driver::with_options(
            &source,
            Box::new(stub_port(&data::stub("", ""))),
            FrontOptions {
                website: Some("https://fixture.invalid/".into()),
                ..FrontOptions::default()
            },
        );
        driver.until(|front| front.screen() == Screen::Login);
        driver.action(ScreenAction::LoginHomepage);
        let commands = driver.front.take_commands();
        assert_eq!(commands.first(), Some(&FrontCommand::OpenHomepage));
        assert_eq!(commands.contains(&FrontCommand::Exit(0)), exits);
    }
}

#[test]
fn gst_042_login_timeout_posts_at_its_deadline_and_zero_disables_it() {
    use cs_profile::engine::front::{MessageBehaviour, MessageStyle};

    for timeout in [0, 600] {
        let source = fixture(false, false).with(
            "profile/front/front.toml",
            format!("[login]\ntimeout = {timeout}"),
        );
        let mut driver = default_driver(&source, "", "");
        driver.until(|front| front.screen() == Screen::Login);
        let started = driver.front.front_time();
        for (offset, timely) in [(599.99, false), (600.0, timeout != 0)] {
            let time = cs_engine::clock::FrameTime {
                now: started.now + offset,
                ..started
            };
            driver.front.step(FrameStep::Begin, time);
            driver.front.step(FrameStep::Screen, time);
            assert_eq!(driver.front.screen(), Screen::Login);
            let boxes = driver.front.state().boxes;
            if timely {
                assert_eq!(boxes[0].role, "login.timeout");
                assert_eq!(
                    (boxes[0].style, boxes[0].behaviour),
                    (MessageStyle::Ok, MessageBehaviour::Quit)
                );
            } else {
                assert!(boxes.is_empty());
            }
        }
    }
}

#[test]
fn gst_047_retry_waits_for_its_deadline_and_repeats_the_prompt() {
    let source = fixture(false, false);
    let mut retry = default_driver(&source, "", "[answers.login]\nresult='already_online'");
    retry.until(|front| front.screen() == Screen::Login);
    retry.submit();
    retry.role("login.already_online");
    retry.answer("login.already_online", BoxAnswer::Yes);
    let deadline = retry.front.front_time().now + 2.0;
    for _ in 0..=60 {
        assert!(retry.front.state().boxes.is_empty());
        retry.frame();
        if retry.front.front_time().now >= deadline {
            break;
        }
    }
    assert!(retry.front.front_time().now >= deadline);
    assert_eq!(retry.front.state().boxes[0].role, "login.connecting");
    retry.role("login.already_online");
    retry.answer("login.already_online", BoxAnswer::No);
    assert!(!retry.panel("panel_account").hidden);
    assert!(retry.front.state().boxes.is_empty());
}

#[test]
fn gst_051_world_list_clamps_the_saved_group_and_keeps_it_closed() {
    let source = fixture(true, false);
    let mut driver = default_driver(&source, "", "");
    let mut settings = SettingsStore::in_memory(&driver.front.content.profile, true);
    settings
        .commit("state.last_world_group", toml::Value::Integer(60))
        .unwrap();
    settings.poll();
    driver.front.apply_front_settings(&settings);
    driver.worlds();
    assert!(!driver.panel("world_list").hidden);
    assert!(!driver.panel("introduction").hidden);
    assert!(driver.entries().is_empty());
    assert_eq!(colour(driver.panel("world_list/group_3")), 0xff00_ff00);
    assert!(!driver.panel("world_list/group_3_right").hidden);
}

#[test]
fn gst_045_disabled_credential_retention_prefills_the_account_only() {
    let source = fixture(true, false).with("profile/front/front.toml", "[login]\nkeep_credentials = false");
    let mut driver = default_driver(&source, "", "");
    driver.worlds();
    driver.connect(1);
    driver.until(|front| front.screen() == Screen::NationSelect);
    driver.action(ScreenAction::NationBack);
    driver.until(|front| front.screen() == Screen::Login);
    assert!(!driver.panel("panel_account").hidden);
    assert_eq!(
        driver.panel("panel_account/account").text.as_deref(),
        Some(data::ACCOUNT)
    );
    assert_eq!(driver.panel("panel_account/password").text.as_deref(), Some(""));
    for _ in 0..4 {
        driver.frame();
    }
    assert!(driver.front.worlds().is_empty());
    assert!(driver.front.state().boxes.is_empty());
}

#[test]
fn gst_070_nation_modes_and_existing_characters_determine_the_next_screen() {
    for (mode, two_nations, expected) in [
        ("auto", false, Screen::CharacterSelect),
        ("auto", true, Screen::NationSelect),
        ("always", false, Screen::NationSelect),
        ("never", true, Screen::CharacterSelect),
    ] {
        let source =
            fixture(two_nations, false).with("profile/front/front.toml", format!("nation_select = '{mode}'"));
        let mut driver = default_driver(&source, "", "");
        driver.worlds();
        driver.connect(1);
        driver.until(|front| front.screen() == expected);
        assert_eq!(
            driver.front.state().nation,
            (expected == Screen::CharacterSelect).then_some(1)
        );
    }
    let source = fixture(true, false).with("profile/front/front.toml", "nation_select = 'always'");
    let mut driver = default_driver(
        &source,
        r#"
        [[characters]]
        slot = 2
        name = 'Sample'
        nation = 2
        race = 1
        class = 1
        level = 1
        zone = 1
    "#,
        "",
    );
    driver.worlds();
    driver.connect(1);
    driver.until(|front| front.screen() == Screen::CharacterSelect);
    assert_eq!(driver.front.state().nation, Some(2));
}

struct AdjustedPort {
    inner: StubPort,
    login_error: Option<SessionError>,
    rulers: Vec<WorldRuler>,
}

impl SessionPort for AdjustedPort {
    fn advance(&mut self, now: f64) {
        self.inner.advance(now);
    }
    fn connect(&mut self, role: SessionRole, host: &str, port: u16) -> Result<(), SessionError> {
        if role == SessionRole::Login
            && let Some(error) = self.login_error.take()
        {
            return Err(error);
        }
        self.inner.connect(role, host, port)
    }
    fn send(&mut self, role: SessionRole, message: ClientMessage) -> Result<(), SessionError> {
        self.inner.send(role, message)
    }
    fn close(&mut self, role: SessionRole) {
        self.inner.close(role);
    }
    fn poll(&mut self) -> Option<SessionEvent> {
        let mut event = self.inner.poll()?;
        if let SessionEvent::Message {
            message: ServerMessage::ServerList { rulers, .. },
            ..
        } = &mut event
        {
            *rulers = Some(self.rulers.clone());
        }
        Some(event)
    }
}

#[test]
fn t_gst_05_login_refusals_and_registration() {
    use cs_profile::engine::front::MessageBehaviour;
    let source = fixture(false, false);
    for (stage, result, role, behaviour, text) in [
        (
            "hello_login",
            "version",
            "startup.outdated",
            MessageBehaviour::Quit,
            None,
        ),
        (
            "hello_login",
            "realm",
            "login.refused",
            MessageBehaviour::None,
            None,
        ),
        (
            "hello_login",
            "maintenance",
            "login.maintenance",
            MessageBehaviour::None,
            None,
        ),
        ("hello_login", "full", "login.full", MessageBehaviour::None, None),
        (
            "login",
            "bad_credentials",
            "login.bad_credentials",
            MessageBehaviour::None,
            None,
        ),
        (
            "login",
            "banned",
            "login.banned",
            MessageBehaviour::Quit,
            Some("Banned until 1970-01-01T00:00:01Z"),
        ),
        (
            "login",
            "already_online",
            "login.already_online",
            MessageBehaviour::RetryLogin,
            None,
        ),
        (
            "login",
            "rate_limited",
            "login.rate_limited",
            MessageBehaviour::None,
            Some("Retry in 12"),
        ),
        (
            "login",
            "maintenance",
            "login.maintenance",
            MessageBehaviour::None,
            None,
        ),
    ] {
        let extra = match result {
            "banned" => "\nuntil=1",
            "rate_limited" => "\nseconds=12",
            _ => "",
        };
        let mut driver = default_driver(
            &source,
            "",
            &format!("[answers.{stage}]\nresult='{result}'{extra}"),
        );
        driver.until(|front| front.screen() == Screen::Login);
        driver.submit();
        let posted = driver.role(role);
        assert_eq!(posted.behaviour, behaviour);
        if let Some(text) = text {
            assert_eq!(posted.text, text);
        }
        assert!(!driver.panel("panel_account").hidden);
        assert_eq!(driver.panel("panel_account/password").text.as_deref(), Some(""));
    }
    for result in [
        "ok",
        "name_taken",
        "name_invalid",
        "password_weak",
        "disabled",
        "rate_limited",
    ] {
        let mut driver = default_driver(&source, "", &format!("[answers.register]\nresult='{result}'"));
        driver.until(|front| front.screen() == Screen::Login);
        driver.action(ScreenAction::LoginRegister {
            account: Credential(data::ACCOUNT.into()),
            password: Credential(data::PASSWORD.into()),
        });
        assert_eq!(
            driver.role(&format!("register.{result}")).behaviour,
            MessageBehaviour::None
        );
    }
    for (error, code) in [(SessionError::socket(111), 111), (SessionError::tls(), 1)] {
        let port = AdjustedPort {
            inner: stub_port(&data::stub("", "")),
            login_error: Some(error),
            rulers: vec![],
        };
        let mut driver = Driver::with_port(&source, Box::new(port), [1024, 768]);
        driver.until(|front| front.screen() == Screen::Login);
        driver.submit();
        assert_eq!(
            driver.role("login.connect_failed").text,
            format!("Login fixture-service ({code})")
        );
    }
    for (answer, code, frames) in [
        ("[answers.connect_login]\ndelay=16", 2, 455),
        ("[answers.login]\ndrop=true", 3, 12),
    ] {
        let mut driver = default_driver(&source, "", answer);
        driver.until(|front| front.screen() == Screen::Login);
        driver.submit();
        for _ in 0..frames {
            driver.frame();
        }
        let posted = driver.role("login.connect_failed");
        assert_eq!(posted.text, format!("Login fixture-service ({code})"));
        assert_eq!(posted.behaviour, MessageBehaviour::Quit);
    }
}

#[test]
fn t_gst_05_login_entries_retry_timeout_and_credentials_stay_in_memory() {
    if !alone("t_gst_05_login_entries_retry_timeout_and_credentials_stay_in_memory") {
        return;
    }
    let source = fixture(true, false);
    let temp = tempfile::tempdir().unwrap();
    let (subscriber, log) = build_subscriber(&LogSettings {
        level: "trace".into(),
        file_dir: Some(temp.path().into()),
        console: false,
        ..LogSettings::default()
    })
    .unwrap();
    tracing::subscriber::with_default(subscriber, || {
        let mut driver = default_driver(&source, "", "");
        let mut settings =
            SettingsStore::open(temp.path().join("settings"), &driver.front.content.profile, true).unwrap();
        driver.front.apply_front_settings(&settings);
        driver.until(|front| front.screen() == Screen::Login);
        let cs_formats::layout::NodeKind::Entry(password) = &driver.panel("panel_account/password").kind
        else {
            panic!("expected a password entry");
        };
        assert!(password.password);
        assert_eq!(password.max_bytes, 128);
        driver
            .front
            .queue_input(InputEvent::Text(TextEvent::Chars(data::ACCOUNT.into())));
        for state in [ButtonState::Pressed, ButtonState::Released] {
            driver.front.queue_input(InputEvent::Key(KeyEvent {
                physical: PhysicalKey::Code(KeyCode::Tab),
                logical: LogicalKey::Named(NamedKey::Tab),
                location: KeyLocation::Standard,
                state,
                repeat: false,
                synthetic: false,
            }));
        }
        driver
            .front
            .queue_input(InputEvent::Text(TextEvent::Chars(data::PASSWORD.into())));
        driver.frame();
        assert!(driver.panel("panel_account/account").text.as_deref() == Some(data::ACCOUNT));
        assert!(driver.panel("panel_account/password").text.as_deref() == Some(data::PASSWORD));
        driver.key(NamedKey::Enter, KeyCode::Enter);
        driver.until(|front| !front.worlds().is_empty());
        driver.connect(1);
        driver.until(|front| front.screen() == Screen::NationSelect);
        driver.click("nation_select", "back");
        driver.frame();
        assert_eq!(driver.front.screen(), Screen::Login);
        while driver.front.worlds().is_empty() {
            assert!(driver.panel("panel_account").hidden);
            driver.frame();
            assert!(driver.front.front_time().number < 80);
        }
        for command in driver.front.take_commands() {
            if let FrontCommand::SaveWorldGroup(group) = command {
                settings
                    .commit("state.last_world_group", toml::Value::Integer(i64::from(group)))
                    .unwrap();
            }
        }
        assert!(settings.quit_and_wait());
        tracing::info!(state = ?driver.front, "front-end test snapshot");
    });
    log.flush().unwrap();
    for line in log.recent_lines() {
        assert!(!line.contains(data::ACCOUNT) && !line.contains(data::PASSWORD));
    }
    assert_files_clean(temp.path());

    let mut retry = default_driver(&source, "", "[answers.login]\nresult='already_online'");
    retry.until(|front| front.screen() == Screen::Login);
    retry.submit();
    retry.role("login.already_online");
    retry.answer("login.already_online", BoxAnswer::Yes);
    let retry_at = retry.front.front_time().now + 2.0;
    // Check the first eligible frame. The f32 frame step may place frame 60
    // just below the deadline.
    for _ in 0..=60 {
        assert!(retry.front.state().boxes.is_empty());
        retry.frame();
        if retry.front.front_time().now >= retry_at {
            break;
        }
    }
    assert!(retry.front.front_time().now >= retry_at);
    assert_eq!(
        retry
            .front
            .state()
            .boxes
            .last()
            .map(|posted| posted.role.as_str()),
        Some("login.connecting")
    );
    retry.role("login.already_online");

    let mut timeout = default_driver(&source, "", "");
    timeout.until(|front| front.screen() == Screen::Login);
    let start = timeout.front.front_time();
    for offset in [599.99, 600.0] {
        let time = cs_engine::clock::FrameTime {
            now: start.now + offset,
            ..start
        };
        timeout.front.step(FrameStep::Begin, time);
        timeout.front.step(FrameStep::Screen, time);
        assert_eq!(timeout.front.state().boxes.is_empty(), offset < 600.0);
    }
    assert_eq!(
        timeout.role("login.timeout").behaviour,
        cs_profile::engine::front::MessageBehaviour::Quit
    );
}

fn assert_files_clean(path: &Path) {
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            assert_files_clean(&path);
        } else if path.extension().is_some_and(|extension| extension == "lock") {
            // The log's empty lock files stay locked while the log is open, which Windows enforces on reads.
            assert_eq!(fs::metadata(&path).unwrap().len(), 0, "{path:?}");
        } else {
            let bytes = fs::read(&path).unwrap();
            for token in [data::ACCOUNT, data::PASSWORD] {
                assert!(
                    !bytes.windows(token.len()).any(|part| part == token.as_bytes()),
                    "{path:?}"
                );
            }
        }
    }
}

#[test]
fn t_gst_06_list_placement_gauges_controls_and_notices() {
    let source = fixture(true, false);
    for (size, x, y) in [([1024, 768], 414, 128), ([1920, 1080], 862, 284)] {
        let port = AdjustedPort {
            inner: stub_port(&data::stub("", "")),
            login_error: None,
            rulers: vec![WorldRuler {
                world: 2,
                nation: 1,
                name: "Example".into(),
                introduction: "Welcome.".into(),
            }],
        };
        let mut driver = Driver::with_port(&source, Box::new(port), size);
        driver.worlds();
        for (n, name) in [(1, "A"), (2, "B"), (3, "four"), (4, "")] {
            assert_eq!(
                driver.panel(&format!("world_list/group_{n}")).text.as_deref(),
                Some(name)
            );
        }
        assert_eq!(
            driver.panel("world_list").rect,
            [
                (size[0] as i32) / 2 - 210,
                (size[1] as i32 - 250) / 2,
                (size[0] as i32) / 2 - 50,
                (size[1] as i32 + 250) / 2
            ]
        );
        let [left, top, _, _] = driver.panel("world_list").rect;
        assert_eq!(
            driver.panel("introduction").rect,
            [left + 125, top + 30, left + 425, top + 190]
        );
        assert_eq!(
            driver.panel("introduction/text_1").text.as_deref(),
            Some("No introduction yet.")
        );
        assert!(!driver.panel("world_list/group_1_left").hidden);
        assert_eq!(colour(driver.panel("world_list/group_1")), 0xff00_ff00);
        assert_eq!(colour(driver.panel("world_list/group_2")), 0xffff_ffff);
        assert!(driver.panel("world_list/group_2_left").hidden);
        assert!(driver.panel("world_list/group_2_right").hidden);
        driver.key(NamedKey::ArrowRight, KeyCode::ArrowRight);
        assert_eq!(driver.selected_world().as_deref(), Some("one"));
        assert_eq!(
            driver.entries(),
            vec![
                ([x, y, x + 115, y + 22], "one".into(), vec!["gauge_1".into()]),
                ([x, y + 24, x + 115, y + 46], "two".into(), vec!["gauge_4".into()]),
                (
                    [x, y + 48, x + 115, y + 70],
                    "locked".into(),
                    vec!["gauge_1".into()]
                ),
            ]
        );
        driver.key(NamedKey::ArrowUp, KeyCode::ArrowUp);
        assert_eq!(driver.selected_world().as_deref(), Some("locked"));
        driver.key(NamedKey::ArrowDown, KeyCode::ArrowDown);
        assert_eq!(driver.selected_world().as_deref(), Some("one"));
        driver.front.queue_input(InputEvent::Wheel(WheelSteps {
            x: 0.0,
            y: -1.0,
            source: WheelSource::Lines,
        }));
        driver.frame();
        assert_eq!(driver.selected_world().as_deref(), Some("two"));
        assert_eq!(
            driver.panel("introduction/king_1").text.as_deref(),
            Some("Ruler: Example")
        );
        assert_eq!(
            driver.panel("introduction/text_1").text.as_deref(),
            Some("Welcome.")
        );
        driver.key(NamedKey::PageDown, KeyCode::PageDown);
        assert_eq!(driver.selected_world().as_deref(), Some("locked"));
        driver.key(NamedKey::PageUp, KeyCode::PageUp);
        assert_eq!(driver.selected_world().as_deref(), Some("one"));
        driver.key(NamedKey::ArrowLeft, KeyCode::ArrowLeft);
        assert!(driver.entries().is_empty());
        driver.key(NamedKey::ArrowUp, KeyCode::ArrowUp);
        assert!(!driver.panel("world_list/group_3_right").hidden);
        driver.key(NamedKey::Enter, KeyCode::Enter);
        assert_eq!(driver.entries()[0].2, ["gauge_12"]);
        assert_eq!(driver.selected_world().as_deref(), Some("four"));
        driver.key(NamedKey::Escape, KeyCode::Escape);
        driver.click("login", "world_list/group_2");
        assert_eq!(driver.selected_world(), None);
        assert_eq!(
            driver.entries(),
            [([x, y + 25, x + 115, y + 47], "three".into(), vec![])]
        );
        driver.click("login", "world_list/group_1");
        assert_eq!(driver.selected_world(), None);
        driver.click_at(x + 95, y + 25);
        assert_eq!(driver.selected_world().as_deref(), Some("two"));
        driver.click_at(x + 95, y + 25);
        driver.until(|front| front.screen() == Screen::NationSelect);
    }
    for pairs in 0..=3 {
        let notices = (0..pairs)
            .map(|n| format!("{{title='Note {n}',text='Body {n}'}}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut driver = default_driver(&source, &format!("notices=[{notices}]"), "");
        driver.worlds();
        assert_eq!(driver.panel("world_list").hidden, pairs > 0);
        if pairs > 0 {
            let k = pairs.min(3);
            assert!(!driver.panel(&format!("notice_{k}")).hidden);
            assert!(driver.panel("introduction").hidden);
            let [left, top, right, bottom] = driver.panel(&format!("notice_{k}")).rect;
            assert_eq!((left + right, top + bottom), (1024, 768));
            assert_eq!(
                driver.panel(&format!("notice_{k}/body_{k}")).text.as_deref(),
                Some(format!("Body {}", k - 1).as_str())
            );
            if pairs == 1 {
                driver.click("login", "notice_1/close");
            } else {
                driver.key(NamedKey::Enter, KeyCode::Enter);
            }
            assert!(!driver.panel("world_list").hidden);
            assert!(!driver.panel("introduction").hidden);
        }
    }
    let mut driver = default_driver(&source, "motd='front.fixture.motd'", "");
    driver.worlds();
    assert_eq!(
        driver.panel("notice_3/title_1").text.as_deref(),
        Some("Linejoined")
    );
}

#[test]
fn t_gst_06_world_entries_from_an_ordinary_registry_entry() {
    // LAY-040's `template` defaults to false; GST-055 builds one window per world.
    let mut source = fixture(true, false);
    let registry = String::from_utf8(
        cs_profile::ProfileSource::read(&source, cs_formats::layout::registry::ASSET_ID, 1 << 20).unwrap(),
    )
    .unwrap();
    assert!(registry.contains("template = true"));
    source.insert(
        cs_formats::layout::registry::ASSET_ID,
        registry.replace("template = true", "template = false"),
    );
    let mut driver = default_driver(&source, "", "");
    driver.worlds();
    driver.key(NamedKey::ArrowRight, KeyCode::ArrowRight);
    let entries = driver.entries();
    assert_eq!(
        entries
            .iter()
            .map(|(rect, name, _)| (rect[1], name.as_str()))
            .collect::<Vec<_>>(),
        [(128, "one"), (152, "two"), (176, "locked")]
    );
    driver.front.resize_ui([114, 21], Default::default());
    assert_eq!(driver.entries()[0].0, [-41, -246, 74, -224]);
    assert_eq!(driver.selected_world().as_deref(), Some("one"));
}

// GST-012, GST-041, Q-1662: `homepage` is required only with a realm website and `register` only while the server
// allows registration; each missing required role is logged once.
#[test]
fn q1662_gst_041_conditional_login_roles_follow_their_conditions() {
    if !alone("q1662_gst_041_conditional_login_roles_follow_their_conditions") {
        return;
    }
    use cs_formats::layout;
    use cs_profile::ProfileSource;

    let mut source = fixture(false, false);
    let mut login = layout::read(&source.read("ui/login.cslayout", 1 << 20).unwrap()).unwrap();
    let panel = login
        .root
        .children
        .iter_mut()
        .find(|node| node.id == "panel_account")
        .unwrap();
    panel
        .children
        .retain(|node| !["options", "homepage", "register"].contains(&node.id.as_str()));
    source.insert("ui/login.cslayout", layout::write(&login).unwrap());

    for (website, allow_registration) in [(None, true), (Some("https://fixture.invalid/".to_owned()), false)]
    {
        let temp = tempfile::tempdir().unwrap();
        let (subscriber, log) = build_subscriber(&LogSettings {
            level: "warn".into(),
            file_dir: Some(temp.path().into()),
            console: false,
            ..LogSettings::default()
        })
        .unwrap();
        let expected = [
            ("panel_account/options", 1),
            ("panel_account/homepage", usize::from(website.is_some())),
            ("panel_account/register", usize::from(allow_registration)),
        ];
        tracing::subscriber::with_default(subscriber, || {
            let mut driver = Driver::with_options(
                &source,
                Box::new(stub_port(&data::stub("", ""))),
                FrontOptions {
                    website,
                    allow_registration,
                    ..FrontOptions::default()
                },
            );
            driver.until(|front| front.screen() == Screen::Login);
            for _ in 0..5 {
                driver.frame();
            }
        });
        log.flush().unwrap();
        let lines = log.recent_lines();
        for (path, count) in expected {
            assert_eq!(
                lines
                    .iter()
                    .filter(
                        |line| line.contains("front-end control path did not resolve") && line.contains(path)
                    )
                    .count(),
                count,
                "{path}: {lines:#?}"
            );
        }
    }
}

/// The stub with the login role's `HelloOk` reporting `registration` (Q-1666).
struct RegistrationPort {
    stub: StubPort,
    registration: bool,
}

impl SessionPort for RegistrationPort {
    fn advance(&mut self, now: f64) {
        self.stub.advance(now);
    }

    fn connect(&mut self, role: SessionRole, host: &str, port: u16) -> Result<(), SessionError> {
        self.stub.connect(role, host, port)
    }

    fn send(&mut self, role: SessionRole, message: ClientMessage) -> Result<(), SessionError> {
        self.stub.send(role, message)
    }

    fn close(&mut self, role: SessionRole) {
        self.stub.close(role);
    }

    fn poll(&mut self) -> Option<SessionEvent> {
        let mut event = self.stub.poll()?;
        if let SessionEvent::Message {
            role: SessionRole::Login,
            message: ServerMessage::HelloOk { registration, .. },
        } = &mut event
        {
            *registration = self.registration;
        }
        Some(event)
    }
}

// GST-041, Q-1666: after the login role's `HelloOk`, `register` is required when it reports registration and
// silent when it does not; before it, `FrontOptions::allow_registration` decides.
#[test]
fn q1666_gst_041_register_follows_the_login_hello() {
    if !alone("q1666_gst_041_register_follows_the_login_hello") {
        return;
    }
    use cs_formats::layout;
    use cs_profile::ProfileSource;

    let mut source = fixture(false, false);
    let mut login = layout::read(&source.read("ui/login.cslayout", 1 << 20).unwrap()).unwrap();
    login
        .root
        .children
        .iter_mut()
        .find(|node| node.id == "panel_account")
        .unwrap()
        .children
        .retain(|node| node.id != "register");
    source.insert("ui/login.cslayout", layout::write(&login).unwrap());

    for registration in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let (subscriber, log) = build_subscriber(&LogSettings {
            level: "warn".into(),
            file_dir: Some(temp.path().into()),
            console: false,
            ..LogSettings::default()
        })
        .unwrap();
        let allowed = tracing::subscriber::with_default(subscriber, || {
            let port = RegistrationPort {
                stub: stub_port(&data::stub("", "[answers.login]\nresult='bad_credentials'")),
                registration,
            };
            let mut driver = Driver::with_options(
                &source,
                Box::new(port),
                FrontOptions {
                    allow_registration: false,
                    ..FrontOptions::default()
                },
            );
            driver.until(|front| front.screen() == Screen::Login);
            for _ in 0..3 {
                driver.frame();
            }
            assert!(!driver.front.registration_allowed());
            driver.submit();
            driver.role("login.bad_credentials");
            driver.answer("login.bad_credentials", BoxAnswer::Ok);
            for _ in 0..3 {
                driver.frame();
            }
            driver.front.registration_allowed()
        });
        assert_eq!(allowed, registration);
        log.flush().unwrap();
        let lines = log.recent_lines();
        let warned = lines
            .iter()
            .filter(|line| {
                line.contains("front-end control path did not resolve")
                    && line.contains("panel_account/register")
            })
            .count();
        assert_eq!(warned, usize::from(registration), "{lines:#?}");
    }
}

#[test]
fn q1535_world_entries_keep_authored_order_and_optional_roles_are_silent() {
    if !alone("q1535_world_entries_keep_authored_order_and_optional_roles_are_silent") {
        return;
    }
    use cs_formats::layout;
    use cs_profile::ProfileSource;

    let mut source = fixture(true, false);
    source.insert(
        cs_profile::MANIFEST_ID,
        "name = 'test-front'\nversion = '1.0.0'\nprofile_api = '3.0'\n[parts]\nvalues = ['ui']",
    );
    source.insert("profile/ui.toml", "copy_reverses_children = true");
    source.insert(
        cs_profile::engine::front::FRONT_FILE,
        data::FRONT.replace("max_groups = 5", "max_groups = 4"),
    );
    let mut login = layout::read(&source.read("ui/login.cslayout", 1 << 20).unwrap()).unwrap();
    let groups = login
        .root
        .children
        .iter_mut()
        .find(|node| node.id == "world_list")
        .unwrap();
    groups.children.retain(|node| node.id != "group_1_left");
    source.insert("ui/login.cslayout", layout::write(&login).unwrap());

    let mut entry = layout::read(&source.read("ui/world-entry.cslayout", 1 << 20).unwrap()).unwrap();
    let children = &mut entry.root.children[0].children;
    let mut background = children[1].clone();
    background.id = "background".into();
    background.rect = [0, 0, 115, 22];
    children.insert(0, background);
    children.retain(|node| ["background", "name", "gauge_1", "gauge_4"].contains(&node.id.as_str()));
    children
        .iter_mut()
        .find(|node| node.id == "gauge_4")
        .unwrap()
        .hidden = true;
    source.insert("ui/world-entry.cslayout", layout::write(&entry).unwrap());

    let temp = tempfile::tempdir().unwrap();
    let (subscriber, log) = build_subscriber(&LogSettings {
        level: "warn".into(),
        file_dir: Some(temp.path().into()),
        console: false,
        ..LogSettings::default()
    })
    .unwrap();
    let mut driver = tracing::subscriber::with_default(subscriber, || {
        let mut driver = default_driver(&source, "", "");
        assert_eq!(
            driver.front.content.profile.bool("ui.copy_reverses_children"),
            Some(true)
        );
        driver.worlds();
        driver.key(NamedKey::ArrowRight, KeyCode::ArrowRight);
        driver
    });
    log.flush().unwrap();
    let warnings = log.recent_lines().join("\n");
    assert!(
        !warnings.contains("front-end control path did not resolve"),
        "{warnings}"
    );
    assert_eq!(driver.entries()[0].2.first().map(String::as_str), Some("gauge_1"));
    for (_, window) in driver
        .front
        .ui
        .windows
        .visible()
        .filter(|(_, window)| window.name() == "world_entry")
    {
        let tree = &window.tree;
        let entry = tree.node(tree.find(["entry"]).unwrap()).unwrap();
        let first = &entry.children()[..2];
        assert_eq!(tree.node(first[0]).unwrap().control_id, "background");
        assert_eq!(tree.node(first[1]).unwrap().control_id, "name");
        assert!(
            tree.node(tree.find(["entry", "gauge_4"]).unwrap())
                .unwrap()
                .hidden
        );
    }
    driver.key(NamedKey::Escape, KeyCode::Escape);
    assert!(driver.entries().is_empty());
}

#[test]
fn t_gst_06_connect_button_and_keyboard_use_the_open_group() {
    let source = fixture(true, false);
    let mut driver = default_driver(&source, "", "");
    driver.worlds();
    driver.click("login", "world_list/connect");
    assert!(driver.entries().is_empty());
    assert!(driver.front.state().boxes.is_empty());

    driver.click("login", "world_list/group_3");
    driver.click("login", "world_list/connect");
    driver.role("world.full");
    assert_eq!(driver.selected_world(), None);
    driver.answer("world.full", BoxAnswer::Ok);

    driver.click("login", "world_list/group_1");
    driver.key(NamedKey::Enter, KeyCode::Enter);
    assert_eq!(driver.selected_world().as_deref(), Some("one"));
    let [x, y, _, _] = driver.entries()[2].0;
    driver.click_at(x + 95, y + 2);
    driver.click_at(x + 95, y + 2);
    driver.role("world.closed");
    assert_eq!(driver.selected_world().as_deref(), Some("locked"));
    driver.answer("world.closed", BoxAnswer::Ok);
    // UIS-020: the world entry still takes the mouse on the frame the cursor leaves it.
    let [l, t, r, b] = driver.panel("world_list/connect").rect;
    driver.front.queue_input(InputEvent::CursorMoved(CursorPosition {
        x: f64::from((l + r) / 2),
        y: f64::from((t + b) / 2),
    }));
    driver.frame();
    driver.click("login", "world_list/connect");
    driver.role("world.closed");
    driver.answer("world.closed", BoxAnswer::Ok);
    driver.key(NamedKey::Enter, KeyCode::Enter);
    driver.role("world.closed");
    driver.answer("world.closed", BoxAnswer::Ok);

    driver.click("login", "world_list/group_1");
    driver.click("login", "world_list/connect");
    driver.role("world.connecting");
    assert_eq!(driver.selected_world(), None);
    driver.until(|front| front.screen() == Screen::NationSelect);
}

// GST-055, UIS-022 (Q-2050): the world entries belong to `login`: they draw after it in the order they were opened,
// a click on one of its controls (Connect included) raises it with the entries still in front, and the entries still
// take a click before it.
#[test]
fn q2050_gst_055_raising_login_keeps_the_world_entries_in_front_of_it() {
    fn stack(driver: &Driver) -> Vec<String> {
        driver
            .front
            .ui
            .windows
            .visible()
            .take(4)
            .map(|(_, window)| {
                let tree = &window.tree;
                match tree.find(["entry", "name"]).and_then(|id| tree.node(id)) {
                    Some(name) if window.name() == "world_entry" => name.text.clone().unwrap(),
                    _ => window.name().to_owned(),
                }
            })
            .collect()
    }
    let source = fixture(true, false);
    let mut driver = default_driver(&source, "", "");
    driver.worlds();
    driver.click("login", "world_list/group_1");
    // Front to back: the last opened entry first, then `login`.
    assert_eq!(stack(&driver), ["locked", "two", "one", "login"]);
    let entries = driver.entries();
    let [x, y, _, _] = entries[2].0;
    driver.click_at(x + 95, y + 2);
    assert_eq!(driver.selected_world().as_deref(), Some("locked"));
    // UIS-020: the entry keeps the mouse on the frame the cursor leaves it, so the cursor moves first.
    let [l, t, r, b] = driver.panel("world_list/connect").rect;
    driver.front.queue_input(InputEvent::CursorMoved(CursorPosition {
        x: f64::from((l + r) / 2),
        y: f64::from((t + b) / 2),
    }));
    driver.frame();
    driver.click("login", "world_list/connect");
    driver.role("world.closed");
    driver.answer("world.closed", BoxAnswer::Ok);
    assert_eq!(stack(&driver), ["locked", "two", "one", "login"]);
    assert_eq!(driver.front.ui.windows.focused(), Some(driver.id("login")));
    // A press on `login` away from its controls raises it too.
    let [left, top, _, _] = driver.panel("introduction").rect;
    driver.click_at(left + 2, top + 2);
    assert_eq!(stack(&driver), ["locked", "two", "one", "login"]);
    // The entries still take a click before `login`, and keep their placement, gauges and selection colours.
    let [x, y, _, _] = entries[1].0;
    driver.click_at(x + 95, y + 2);
    assert_eq!(driver.selected_world().as_deref(), Some("two"));
    assert_eq!(driver.entries(), entries);
    assert_eq!(stack(&driver), ["locked", "two", "one", "login"]);
    driver.key(NamedKey::Escape, KeyCode::Escape);
    assert!(driver.entries().is_empty());
}

#[test]
fn t_gst_07_world_checks_refusals_and_reentry() {
    let source = fixture(true, false);
    let mut checks = default_driver(&source, "", "");
    checks.worlds();
    for (world, role) in [(4, "world.full"), (3, "world.closed"), (5, "world.closed")] {
        checks.connect(world);
        checks.role(role);
        checks.answer(role, BoxAnswer::Ok);
    }

    for (answer, role, failed, text) in [
        (
            "[answers.select_server]\ndisconnect='shutdown'",
            "world.login_failed",
            false,
            Some("World one (0)"),
        ),
        (
            "[answers.select_server]\ndisconnect='maintenance'",
            "world.closed",
            false,
            None,
        ),
        (
            "[answers.hello_world]\nresult='version'",
            "startup.outdated",
            false,
            None,
        ),
        ("[answers.hello_world]\nresult='full'", "world.full", true, None),
        (
            "[answers.hello_world]\nresult='maintenance'",
            "world.maintenance",
            false,
            None,
        ),
        (
            "[answers.hello_world]\nresult='realm'",
            "world.login_failed",
            false,
            Some("World one (1)"),
        ),
        (
            "[answers.ticket]\ndisconnect='kicked'",
            "world.login_failed",
            false,
            Some("World one (1)"),
        ),
        (
            "[answers.ticket]\ndisconnect='maintenance'",
            "world.maintenance",
            false,
            None,
        ),
        (
            "[answers.ticket]\ndisconnect='banned'",
            "world.banned",
            true,
            None,
        ),
        (
            "[answers.ticket]\ndisconnect='other'",
            "disconnect.other",
            false,
            None,
        ),
        (
            "[answers.connect_world]\nresult='failed'",
            "world.connect_failed",
            false,
            Some("World one (0)"),
        ),
    ] {
        let mut driver = default_driver(&source, "", answer);
        driver.worlds();
        driver.connect(1);
        let posted = driver.role(role);
        if let Some(text) = text {
            assert_eq!(posted.text, text);
        }
        if posted.behaviour == cs_profile::engine::front::MessageBehaviour::Quit {
            continue;
        }
        driver.answer(role, BoxAnswer::Ok);
        driver.connect(1);
        assert_eq!(driver.front.state().boxes.is_empty(), failed);
        if !failed {
            assert!(driver.panel("panel_account").hidden);
            driver.role(role);
        }
    }

    let stub = data::stub("", "").replace("status = \"maintenance\"", "status = \"open\"");
    let mut driver = Driver::new(&source, &stub, [1024, 768]);
    driver.worlds();
    driver.connect(3);
    driver.until(|front| front.screen() == Screen::NationSelect);
    let temp = tempfile::tempdir().unwrap();
    let profile = &driver.front.content.profile;
    let mut settings = SettingsStore::open(temp.path(), profile, true).unwrap();
    assert!(
        driver
            .front
            .take_commands()
            .contains(&FrontCommand::SaveWorldGroup(1))
    );
    settings
        .commit("state.last_world_group", toml::Value::Integer(1))
        .unwrap();
    assert!(settings.quit_and_wait());
    drop(settings);

    let stored = SettingsStore::open(temp.path(), &driver.front.content.profile, true).unwrap();
    let mut reopened = Driver::new(&source, &stub, [1024, 768]);
    reopened.front.apply_front_settings(&stored);
    reopened.worlds();
    assert!(!reopened.panel("world_list/group_2_right").hidden);
    assert!(reopened.entries().is_empty());
}

/// Shortens every `WorldTicket` to a one-second expiry and records when it arrived and when the
/// client sent it back, on the client's own frame clock.
struct ExpiringTicketPort {
    inner: StubPort,
    now: f64,
    times: Rc<Cell<(Option<f64>, Option<f64>)>>,
}

impl SessionPort for ExpiringTicketPort {
    fn advance(&mut self, now: f64) {
        self.now = now;
        self.inner.advance(now);
    }
    fn connect(&mut self, role: SessionRole, host: &str, port: u16) -> Result<(), SessionError> {
        self.inner.connect(role, host, port)
    }
    fn send(&mut self, role: SessionRole, message: ClientMessage) -> Result<(), SessionError> {
        if matches!(message, ClientMessage::Ticket { .. }) {
            self.times.set((self.times.get().0, Some(self.now)));
        }
        self.inner.send(role, message)
    }
    fn close(&mut self, role: SessionRole) {
        self.inner.close(role);
    }
    fn poll(&mut self) -> Option<SessionEvent> {
        let mut event = self.inner.poll()?;
        if let SessionEvent::Message {
            message: ServerMessage::WorldTicket { expires_in, .. },
            ..
        } = &mut event
        {
            *expires_in = 1;
            self.times.set((Some(self.now), None));
        }
        Some(event)
    }
}

#[test]
fn gst_063_ticket_expiry_is_the_servers_and_its_kick_is_a_world_login_failure() {
    use cs_profile::engine::front::{MessageBehaviour, MessageStyle};

    let source = fixture(false, false);
    let times = Rc::new(Cell::new((None, None)));
    // The world's Hello answer takes 1.5 s, past the 1 s expiry; the server then kicks the ticket.
    let port = ExpiringTicketPort {
        inner: stub_port(&data::stub(
            "",
            "[answers.hello_world]\ndelay = 1.5\n[answers.ticket]\ndisconnect = 'kicked'",
        )),
        now: 0.0,
        times: Rc::clone(&times),
    };
    let mut driver = Driver::with_port(&source, Box::new(port), [1024, 768]);
    // 100 ms frames (the longest fixed step) keep the wait short; the stub runs on the same clock.
    driver.clock = FrameLoop::new(
        FrameClock::new(Duration::from_secs(1), Some("0.1".parse().unwrap())),
        true,
    );
    driver.worlds();
    driver.connect(1);
    for _ in 0..40 {
        let boxes = driver.front.state().boxes;
        if boxes
            .last()
            .is_some_and(|posted| posted.role == "world.login_failed")
        {
            break;
        }
        // No client deadline: only the wait box shows while the slow world answers.
        assert!(
            boxes.iter().all(|posted| posted.role == "world.connecting"),
            "{boxes:?}"
        );
        driver.frame();
    }
    let (received, sent) = times.get();
    let (received, sent) = (received.unwrap(), sent.unwrap());
    assert!(sent - received >= 1.5, "{received} {sent}");
    let posted = driver.role("world.login_failed");
    assert_eq!(posted.text, "World one (1)");
    assert_eq!(
        (posted.style, posted.behaviour),
        (MessageStyle::Ok, MessageBehaviour::None)
    );
    assert_eq!(driver.front.state().boxes.len(), 1);
    assert_eq!(driver.front.screen(), Screen::Login);
}

/// Wraps the stub for GST-061 (1): events put in `inject` arrive first, on the next poll; `list` keeps the first world
/// list read; `sent` records every message the client sends.
struct ReentryPort {
    inner: StubPort,
    inject: Rc<RefCell<VecDeque<SessionEvent>>>,
    list: Rc<RefCell<Option<ServerMessage>>>,
    sent: Rc<RefCell<Vec<ClientMessage>>>,
}

impl SessionPort for ReentryPort {
    fn advance(&mut self, now: f64) {
        self.inner.advance(now);
    }
    fn connect(&mut self, role: SessionRole, host: &str, port: u16) -> Result<(), SessionError> {
        self.inner.connect(role, host, port)
    }
    fn send(&mut self, role: SessionRole, message: ClientMessage) -> Result<(), SessionError> {
        self.sent.borrow_mut().push(message.clone());
        self.inner.send(role, message)
    }
    fn close(&mut self, role: SessionRole) {
        self.inner.close(role);
    }
    fn poll(&mut self) -> Option<SessionEvent> {
        if let Some(event) = self.inject.borrow_mut().pop_front() {
            if let SessionEvent::Closed(role) = event {
                self.inner.close(role);
            }
            return Some(event);
        }
        let event = self.inner.poll()?;
        if let SessionEvent::Message {
            message: message @ ServerMessage::ServerList { .. },
            ..
        } = &event
            && self.list.borrow().is_none()
        {
            *self.list.borrow_mut() = Some(message.clone());
        }
        Some(event)
    }
}

/// GST-061 (1), GST-170, GST-046: with the login connection lost while a group's entries are open, `connect`
/// re-enters silently without asking for the world list again, so the open entries and their selection stay shown
/// behind the wait box until the world login completes. A list that arrives with no world connection under way
/// closes the open entries (GST-051).
#[test]
fn gst_061_silent_reentry_keeps_the_open_entries_and_selection() {
    let source = fixture(true, false);
    let inject = Rc::new(RefCell::new(VecDeque::new()));
    let list = Rc::new(RefCell::new(None));
    let sent = Rc::new(RefCell::new(Vec::new()));
    // The ticket waits a second, so the re-entry's answers are all read while the wait box shows.
    let port = ReentryPort {
        inner: stub_port(&data::stub("", "[answers.select_server]\ndelay = 1")),
        inject: Rc::clone(&inject),
        list: Rc::clone(&list),
        sent: Rc::clone(&sent),
    };
    let mut driver = Driver::with_port(&source, Box::new(port), [1024, 768]);
    driver.worlds();
    let open_two = |driver: &mut Driver| {
        driver.click("login", "world_list/group_1");
        let [x, y, _, _] = driver.entries()[1].0;
        driver.click_at(x + 95, y + 2);
        assert_eq!(driver.selected_world().as_deref(), Some("two"));
    };
    open_two(&mut driver);

    // GST-051: a list that arrives with no world connection under way closes the open entries.
    inject.borrow_mut().push_back(SessionEvent::Message {
        role: SessionRole::Login,
        message: list.borrow().clone().unwrap(),
    });
    driver.frame();
    assert!(driver.entries().is_empty());
    assert_eq!(driver.selected_world(), None);
    open_two(&mut driver);
    let entries = driver.entries();
    assert_eq!(entries.len(), 3);

    // GST-170: the loss is silent and the entries stay.
    inject
        .borrow_mut()
        .push_back(SessionEvent::Closed(SessionRole::Login));
    driver.frame();
    assert!(driver.front.state().boxes.is_empty());
    assert_eq!(driver.entries(), entries);

    // UIS-020: the world entry still takes the mouse on the frame the cursor leaves it.
    let [l, t, r, b] = driver.panel("world_list/connect").rect;
    driver.front.queue_input(InputEvent::CursorMoved(CursorPosition {
        x: f64::from((l + r) / 2),
        y: f64::from((t + b) / 2),
    }));
    driver.frame();
    driver.click("login", "world_list/connect");
    driver.role("world.connecting");
    let count = |sent: &RefCell<Vec<ClientMessage>>, matches: fn(&ClientMessage) -> bool| {
        sent.borrow().iter().filter(|message| matches(message)).count()
    };
    let select = |message: &ClientMessage| matches!(message, ClientMessage::SelectServer { .. });
    let logins = |message: &ClientMessage| matches!(message, ClientMessage::Login { .. });
    let lists = |message: &ClientMessage| matches!(message, ClientMessage::ServerListRequest);
    for _ in 0..40 {
        if count(&sent, select) == 1 {
            break;
        }
        driver.frame();
    }
    driver.frame();
    assert_eq!(driver.front.screen(), Screen::Login);
    assert!(driver.panel("panel_account").hidden);
    assert_eq!(driver.entries(), entries);
    assert_eq!(driver.selected_world().as_deref(), Some("two"));
    // The re-entry logged in again and asked for the ticket, not for the list.
    assert_eq!((count(&sent, logins), count(&sent, select)), (2, 1));
    assert_eq!(count(&sent, lists), 1);
    let boxes = driver.front.state().boxes;
    assert_eq!(
        boxes
            .iter()
            .map(|posted| posted.role.as_str())
            .collect::<Vec<_>>(),
        ["world.connecting"]
    );
    driver.until(|front| front.screen() == Screen::NationSelect);
}

#[test]
fn t_gst_08_nation_confirmation_back_and_cursor() {
    let mut single = default_driver(&fixture(false, false), "", "");
    single.worlds();
    single.connect(1);
    single.until(|front| front.screen() == Screen::CharacterSelect);
    assert_eq!(single.front.state().nation, Some(1));

    for dedicated in [false, true] {
        let mut source = fixture(true, dedicated);
        if !dedicated {
            let layout = cs_profile::ProfileSource::read(&source, "ui/message.cslayout", 4096).unwrap();
            let mut layout = cs_formats::layout::read(&layout).unwrap();
            for node in &mut layout.root.children {
                node.id = format!("role_{}", node.id);
            }
            source.insert("ui/message.cslayout", cs_formats::layout::write(&layout).unwrap());
            source.insert(
                "profile/ui/screens.toml",
                "[message_box]\nmessage = 'role_message'\nok = 'role_ok'\nyes = 'role_yes'\nno = 'role_no'",
            );
        }
        let mut driver = default_driver(&source, "", "");
        driver.worlds();
        driver.connect(1);
        driver.until(|front| front.screen() == Screen::NationSelect);
        assert_eq!(driver.front.backdrop(), 0xff00_0000);
        let nation = driver.id("nation_select");
        assert_eq!(
            driver.front.ui.windows.window(nation).unwrap().rect(),
            [372, 314, 652, 454]
        );
        assert_eq!(
            driver.node("nation_select", "text_2").text.as_deref(),
            Some("Second nation history.")
        );
        driver.front.set_front_cursor_mode(true);
        driver
            .front
            .queue_input(InputEvent::CursorMoved(CursorPosition { x: 4.0, y: 6.0 }));
        driver.frame();
        let mut draw = UiDrawList::default();
        driver.front.draw_ui(&mut draw);
        assert_eq!(
            draw.quads.last().unwrap().texture,
            UiTexture::Asset("ui/cursor-a.ktx2".into())
        );

        driver.click("nation_select", "nation_2");
        use cs_ui::tree::ButtonVisual;
        assert_eq!(
            driver.node("nation_select", "nation_2").button_visual,
            ButtonVisual::Hover
        );
        driver.click("nation_select", "nation_1");
        assert_eq!(
            driver.node("nation_select", "nation_2").button_visual,
            ButtonVisual::Hover
        );
        assert_eq!(
            driver.node("nation_select", "nation_1").button_visual,
            ButtonVisual::Normal
        );
        let [left, top, right, bottom] = driver.node("nation_select", "nation_2").rect;
        driver.front.queue_input(InputEvent::CursorMoved(CursorPosition {
            x: f64::from(left + right) / 2.0,
            y: f64::from(top + bottom) / 2.0,
        }));
        driver.frame();
        if dedicated {
            assert_eq!(
                driver.node("nation_confirm", "text").text.as_deref(),
                Some("Join this nation?")
            );
            driver.key(NamedKey::Escape, KeyCode::Escape);
            assert!(driver.front.ui.windows.named_window("nation_confirm").is_none());
        } else {
            driver.role("nation.confirm");
            driver.answer("nation.confirm", BoxAnswer::No);
        }

        assert_eq!(
            driver.node("nation_select", "nation_2").button_visual,
            ButtonVisual::Hover
        );
        driver
            .front
            .queue_input(InputEvent::CursorMoved(CursorPosition { x: 4.0, y: 6.0 }));
        driver.frame();
        assert_eq!(
            driver.node("nation_select", "nation_2").button_visual,
            ButtonVisual::Normal
        );

        driver.click("nation_select", "back");
        driver.until(|front| front.screen() == Screen::Login);
        assert!(driver.panel("panel_account").hidden);
        driver.until(|front| !front.worlds().is_empty());
        driver.connect(1);
        driver.until(|front| front.screen() == Screen::NationSelect);
        driver.click("nation_select", "nation_2");
        if dedicated {
            driver.key(NamedKey::Enter, KeyCode::Enter);
        } else {
            let box_tree = &driver.front.ui.messages.focused().unwrap().tree;
            let yes = box_tree.find(["role_yes"]).unwrap();
            let [l, t, r, b] = box_tree.node(yes).unwrap().rect;
            driver.click_at((l + r) / 2, (t + b) / 2);
        }
        driver.until(|front| front.screen() == Screen::CharacterSelect);
        assert_eq!(driver.front.state().nation, Some(2));
        assert!(driver.front.state().slots.iter().all(Option::is_none));
        driver.front.queue_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            state: ButtonState::Pressed,
            position: CursorPosition { x: 4.0, y: 6.0 },
            synthetic: false,
        });
        driver.frame();
        let mut draw = UiDrawList::default();
        driver.front.draw_ui(&mut draw);
        assert_eq!(
            draw.quads.last().unwrap().texture,
            UiTexture::Asset("ui/click-b.ktx2".into())
        );
        driver.front.queue_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            state: ButtonState::Released,
            position: CursorPosition { x: 4.0, y: 6.0 },
            synthetic: false,
        });
        driver.frame();
        let mut draw = UiDrawList::default();
        driver.front.draw_ui(&mut draw);
        assert_eq!(
            draw.quads.last().unwrap().texture,
            UiTexture::Asset("ui/cursor-b.ktx2".into())
        );
        driver.action(ScreenAction::SelectBack);
        driver.until(|front| front.screen() == Screen::Login);
        assert_eq!(driver.front.state().nation, None);
    }
}

impl Driver {
    fn type_text(&mut self, text: &str) {
        self.front
            .queue_input(InputEvent::Text(TextEvent::Chars(text.into())));
        self.frame();
    }
}

// GST-040, GST-041, UIS-034: a left click on the login screen's empty background, inside the window's own area or
// in the capture margin around it, leaves the account entry's focus and the Tab cycle as they were, so Tab, the
// password and Return still log in.
#[test]
fn gst_041_a_background_click_keeps_the_entry_focus_and_the_tab_cycle() {
    let source = fixture(false, false);
    for (x, y) in [(1000, 700), (702, 524)] {
        let mut driver = default_driver(&source, "", "");
        driver.until(|front| front.screen() == Screen::Login);
        let login = driver.id("login");
        let [l, t, r, b] = driver.front.ui.windows.window(login).unwrap().rect();
        assert!(
            driver
                .front
                .ui
                .windows
                .window(login)
                .unwrap()
                .tree
                .visible_nodes()
                .filter(|(_, node)| node.control_id != "root")
                .all(|(_, node)| {
                    let [nl, nt, nr, nb] = node.rect;
                    !(nl..nr).contains(&x) || !(nt..nb).contains(&y)
                }),
            "({x}, {y}) is on a control of [{l}, {t}, {r}, {b}]"
        );
        driver.click_at(x, y);
        driver.type_text(data::ACCOUNT);
        driver.key(NamedKey::Tab, KeyCode::Tab);
        driver.type_text(data::PASSWORD);
        assert_eq!(
            driver.panel("panel_account/account").text.as_deref(),
            Some(data::ACCOUNT),
            "({x}, {y})"
        );
        assert_eq!(
            driver.panel("panel_account/password").text.as_deref(),
            Some(data::PASSWORD),
            "({x}, {y})"
        );
        driver.key(NamedKey::Enter, KeyCode::Enter);
        driver.until(|front| !front.worlds().is_empty());
    }
}

/// The stub, recording the worlds the client asks a ticket for (GST-060).
struct SelectPort {
    stub: StubPort,
    selected: Rc<std::cell::RefCell<Vec<u16>>>,
}

impl SessionPort for SelectPort {
    fn advance(&mut self, now: f64) {
        self.stub.advance(now);
    }

    fn connect(&mut self, role: SessionRole, host: &str, port: u16) -> Result<(), SessionError> {
        self.stub.connect(role, host, port)
    }

    fn send(&mut self, role: SessionRole, message: ClientMessage) -> Result<(), SessionError> {
        if let ClientMessage::SelectServer { world } = &message {
            self.selected.borrow_mut().push(*world);
        }
        self.stub.send(role, message)
    }

    fn close(&mut self, role: SessionRole) {
        self.stub.close(role);
    }

    fn poll(&mut self) -> Option<SessionEvent> {
        self.stub.poll()
    }
}

/// A login layout whose world list is three flat rows, `rows/row_{n}`, each a name text and four gauge images
/// `g1` … `g4`, mapped by `profile/ui/screens.toml` (GST-059).
fn flat_list_source() -> MemorySource {
    use cs_formats::layout;
    use cs_profile::ProfileSource;

    let mut source = fixture(false, false);
    let mut login = layout::read(&source.read("ui/login.cslayout", 1 << 20).unwrap()).unwrap();
    let list = login
        .root
        .children
        .iter()
        .position(|node| node.id == "world_list")
        .unwrap();
    let old = login.root.children.remove(list);
    let find = |id: &str| old.children.iter().find(|node| node.id == id).unwrap().clone();
    let (name, gauge, connect) = (find("group_1"), find("group_1_left"), find("connect"));
    let mut rows = old.clone();
    rows.id = "rows".into();
    rows.children = vec![connect];
    for n in 1..=3 {
        let top = n * 30;
        let mut row = old.clone();
        row.id = format!("row_{n}");
        row.rect = [0, top, 160, top + 24];
        let mut text = name.clone();
        text.id = "name".into();
        text.rect = [0, 0, 100, 24];
        row.children = vec![text];
        for m in 1..=4 {
            let mut image = gauge.clone();
            image.id = format!("g{m}");
            image.rect = [100 + m * 10, 8, 108 + m * 10, 16];
            row.children.push(image);
        }
        rows.children.push(row);
    }
    login.root.children.insert(list, rows);
    source.insert("ui/login.cslayout", layout::write(&login).unwrap());
    source.insert(
        cs_profile::engine::front::SCREENS_FILE,
        "[login]\nworld_list = 'rows'\nconnect = 'rows/connect'\n'group_name.{n}' = 'rows/row_{n}/name'\n\
         'group_gauge.{n}.{m}' = 'rows/row_{n}/g{m}'\n",
    );
    source
}

/// Two groups: `A`, whose first world is `low` (one gauge step), and `B`, whose first world is `medium` (four).
fn flat_list_driver(source: &MemorySource) -> (Driver, Rc<std::cell::RefCell<Vec<u16>>>) {
    let stub = format!(
        "account = {{ name = '{}', password = '{}' }}\nworlds = [\n\
         {{ id = 1, name = 'A|one', band = 'low' }},\n\
         {{ id = 2, name = 'A|two', band = 'full' }},\n\
         {{ id = 3, name = 'B|three', band = 'medium' }},\n\
         {{ id = 4, name = 'B|four', band = 'low' }},\n]\n",
        data::ACCOUNT,
        data::PASSWORD
    );
    let selected = Rc::default();
    let port = SelectPort {
        stub: stub_port(&stub),
        selected: Rc::clone(&selected),
    };
    let mut driver = Driver::with_port(source, Box::new(port), [1024, 768]);
    driver.worlds();
    (driver, selected)
}

impl Driver {
    fn row_colours(&self) -> Vec<u32> {
        (1..=3)
            .map(|n| colour(self.panel(&format!("rows/row_{n}/name"))))
            .collect()
    }

    fn world_entry_windows(&self) -> usize {
        self.front
            .ui
            .windows
            .visible()
            .filter(|(_, window)| window.name() == "world_entry")
            .count()
    }
}

const ON: u32 = 0xff00_ff00;
const OFF: u32 = 0xffff_ffff;

// GST-059, Q-1948: a profile mapping `group_gauge.{n}.{m}` makes the world list flat. Each slot shows its group's
// name and its first world's band as a cumulative gauge (GST-055's default table: low 1, medium 4); the unused third
// slot shows no name and no gauge; no world entry opens; a click selects, a click on the unused slot clears, `connect`
// connects to the selected group's first world and does nothing without a selection; Up / Down move through the
// groups and Right, Left and Page Down do nothing.
#[test]
fn q1948_gst_059_the_flat_list_shows_one_row_per_group_with_a_cumulative_gauge() {
    let source = flat_list_source();
    let (mut driver, selected) = flat_list_driver(&source);
    for (n, name, lit) in [(1, "A", 1), (2, "B", 4), (3, "", 0)] {
        assert_eq!(
            driver.panel(&format!("rows/row_{n}/name")).text.as_deref(),
            Some(name),
            "row {n}"
        );
        for m in 1..=4 {
            assert_eq!(
                driver.panel(&format!("rows/row_{n}/g{m}")).hidden,
                m > lit,
                "row {n} gauge {m}"
            );
        }
        assert!(!driver.panel(&format!("rows/row_{n}")).hidden, "row {n} frame");
    }
    // GST-051: the saved group (the first) is selected on arrival.
    assert_eq!(driver.row_colours(), [ON, OFF, OFF]);

    driver.click("login", "rows/row_2/name");
    assert_eq!(driver.row_colours(), [OFF, ON, OFF]);
    assert_eq!(driver.world_entry_windows(), 0);
    driver.click("login", "rows/row_3/name");
    assert_eq!(driver.row_colours(), [OFF, OFF, OFF]);
    assert_eq!(driver.world_entry_windows(), 0);
    driver.click("login", "rows/connect");
    for _ in 0..3 {
        driver.frame();
    }
    assert!(selected.borrow().is_empty());
    assert!(driver.front.state().boxes.is_empty());

    driver.key(NamedKey::ArrowDown, KeyCode::ArrowDown);
    assert_eq!(driver.row_colours(), [ON, OFF, OFF]);
    driver.key(NamedKey::ArrowDown, KeyCode::ArrowDown);
    assert_eq!(driver.row_colours(), [OFF, ON, OFF]);
    driver.key(NamedKey::ArrowDown, KeyCode::ArrowDown);
    assert_eq!(driver.row_colours(), [ON, OFF, OFF]);
    driver.key(NamedKey::ArrowUp, KeyCode::ArrowUp);
    assert_eq!(driver.row_colours(), [OFF, ON, OFF]);
    for (logical, physical) in [
        (NamedKey::ArrowRight, KeyCode::ArrowRight),
        (NamedKey::ArrowLeft, KeyCode::ArrowLeft),
        (NamedKey::PageDown, KeyCode::PageDown),
    ] {
        driver.key(logical, physical);
        assert_eq!(driver.row_colours(), [OFF, ON, OFF], "{logical:?}");
        assert_eq!(driver.world_entry_windows(), 0, "{logical:?}");
    }
    assert!(selected.borrow().is_empty());

    driver.click("login", "rows/row_1/name");
    assert_eq!(driver.row_colours(), [ON, OFF, OFF]);
    assert!(selected.borrow().is_empty());
    driver.click("login", "rows/connect");
    driver.until(|front| front.screen() == Screen::CharacterSelect);
    assert_eq!(*selected.borrow(), [1]);
}

// GST-059, Q-1948: a double click on a flat row connects to its group's first world.
#[test]
fn q1948_gst_059_a_double_click_on_a_flat_row_connects_to_its_first_world() {
    let source = flat_list_source();
    let (mut driver, selected) = flat_list_driver(&source);
    driver.click("login", "rows/row_2/name");
    assert!(selected.borrow().is_empty());
    driver.click("login", "rows/row_2/name");
    driver.until(|front| front.screen() == Screen::CharacterSelect);
    assert_eq!(*selected.borrow(), [3]);
    assert_eq!(driver.world_entry_windows(), 0);
}

/// The login fixture with the account panel and the world list authored at the origin.
fn origin_panels_source(centre: Option<bool>) -> MemorySource {
    use cs_formats::layout;
    use cs_profile::ProfileSource;

    let mut source = fixture(true, false);
    let mut login = layout::read(&source.read("ui/login.cslayout", 1 << 20).unwrap()).unwrap();
    for node in &mut login.root.children {
        match node.id.as_str() {
            "panel_account" => node.rect = [0, 0, 320, 230],
            "world_list" => node.rect = [0, 0, 160, 250],
            _ => {}
        }
    }
    source.insert("ui/login.cslayout", layout::write(&login).unwrap());
    if let Some(centre) = centre {
        source.insert(
            cs_profile::engine::front::FRONT_FILE,
            format!("{}\n[login]\ncentre_panels = {centre}\n", data::FRONT),
        );
    }
    source
}

// GST-052, Q-1949: with `front.login.centre_panels` the account panel and the world list are each centred in the
// viewport and the introduction keeps its authored place; without it (false, the default) the world list and the
// introduction are placed as GST-052's first rule says and the account panel stays where the window put it.
#[test]
fn q1949_gst_052_centre_panels_centres_the_account_panel_and_the_world_list() {
    for size in [[1024, 768], [1600, 900]] {
        let [w, h] = size.map(|n| n as i32);
        for centre in [Some(true), Some(false), None] {
            let source = origin_panels_source(centre);
            let mut driver = Driver::new(&source, &data::stub("", ""), size);
            driver.until(|front| front.screen() == Screen::Login);
            let [left, top, _, _] = driver.front.ui.windows.window(driver.id("login")).unwrap().rect();
            let at = |[x, y]: [i32; 2], [width, height]: [i32; 2]| [x, y, x + width, y + height];
            let (panel, list, intro) = if centre == Some(true) {
                (
                    at([(w - 320) / 2, (h - 230) / 2], [320, 230]),
                    at([(w - 160) / 2, (h - 250) / 2], [160, 250]),
                    at([left + 50, top + 10], [300, 160]),
                )
            } else {
                let x = w / 2 - 210;
                let y = (h - 250) / 2;
                (
                    at([left, top], [320, 230]),
                    at([x, y], [160, 250]),
                    at([x + 125, y + 30], [300, 160]),
                )
            };
            assert_eq!(driver.panel("panel_account").rect, panel, "{size:?} {centre:?}");
            assert_eq!(driver.panel("world_list").rect, list, "{size:?} {centre:?}");
            assert_eq!(driver.panel("introduction").rect, intro, "{size:?} {centre:?}");
            driver.worlds();
            assert_eq!(driver.panel("world_list").rect, list, "{size:?} {centre:?}");
        }
    }
}

/// A login layout whose world list is one list control, `server_list`, with a `pick` button beside it, both bound by
/// `profile/ui/screens.toml` (GST-052A). The group roles keep their default paths, which resolve to nothing.
fn list_form_source() -> MemorySource {
    use cs_formats::layout::{self, NodeKind};
    use cs_profile::ProfileSource;

    let mut source = fixture(false, false);
    let mut login = layout::read(&source.read("ui/login.cslayout", 1 << 20).unwrap()).unwrap();
    let at = login
        .root
        .children
        .iter()
        .position(|node| node.id == "world_list")
        .unwrap();
    let old = login.root.children.remove(at);
    let find = |id: &str| old.children.iter().find(|node| node.id == id).unwrap().clone();
    let (name, mut pick) = (find("group_1"), find("connect"));
    let NodeKind::Text(text) = &name.kind else {
        panic!("expected a text control");
    };
    let mut list = name.clone();
    list.id = "server_list".into();
    list.rect = [40, 20, 200, 200];
    list.kind = NodeKind::List {
        font: text.font.clone(),
        row_colour: 0xffff_ffff,
    };
    pick.id = "pick".into();
    pick.rect = [40, 210, 120, 234];
    login.root.children.insert(at, list);
    login.root.children.push(pick);
    source.insert("ui/login.cslayout", layout::write(&login).unwrap());
    source.insert(
        cs_profile::engine::front::SCREENS_FILE,
        "[login]\nworld_list = 'server_list'\nconnect = 'pick'\n",
    );
    source
}

/// Rows of [`list_form_source`]'s list are this many pixels apart.
const ROW: i32 = 20;

impl Driver {
    fn server_list(&self) -> &cs_ui::controls::list::List {
        let cs_ui::controls::ControlState::List(list) = &self.panel("server_list").control else {
            panic!("expected a list control");
        };
        list
    }

    fn server_rows(&self) -> Vec<String> {
        self.server_list()
            .rows()
            .iter()
            .map(|row| row.text.clone())
            .collect()
    }

    /// Fixes the list's row height, so a row's place does not hang on the font's line height.
    fn fix_row_height(&mut self) {
        let window = self.id("login");
        let node = self.node_id("login", "server_list");
        let tree = &mut self.front.ui.windows.window_mut(window).unwrap().tree;
        let cs_ui::controls::ControlState::List(list) = &mut tree.node_mut(node).unwrap().control else {
            panic!("expected a list control");
        };
        list.set_row_height(ROW as f32);
    }

    fn click_row(&mut self, row: i32) {
        let [l, t, r, _] = self.panel("server_list").rect;
        self.click_at((l + r) / 2, t + row * ROW + ROW / 2);
    }

    /// Frames past the double-click time, so the next click on the same place is a single click.
    fn pause(&mut self) {
        for _ in 0..20 {
            self.frame();
        }
    }
}

// GST-052A, Q-2132: a `world_list` binding naming a list control fills it with the worlds' names (GST-050's split
// world names) in the world list's order: no group names, marks or world entries. The saved group's row is selected on
// arrival (GST-051); a click selects a row; Up / Down move through the rows and wrap, Page Up / Page Down select the
// first / last row, Right and Left do nothing (GST-057); `connect` connects to the selected row's world.
#[test]
fn gst_052a_q2132_list_rows_are_the_world_names_a_click_selects_and_connect_connects() {
    let source = list_form_source();
    let (mut driver, selected) = flat_list_driver(&source);
    driver.fix_row_height();
    assert_eq!(driver.server_rows(), ["one", "two", "three", "four"]);
    assert!(!driver.panel("server_list").hidden);
    assert_eq!(driver.world_entry_windows(), 0);
    assert_eq!(driver.server_list().selected(), Some(0));

    driver.click_row(2);
    assert_eq!(driver.server_list().selected(), Some(2));
    driver.click_row(1);
    assert_eq!(driver.server_list().selected(), Some(1));
    for (logical, physical, row) in [
        (NamedKey::ArrowDown, KeyCode::ArrowDown, 2),
        (NamedKey::ArrowDown, KeyCode::ArrowDown, 3),
        (NamedKey::ArrowDown, KeyCode::ArrowDown, 0),
        (NamedKey::ArrowUp, KeyCode::ArrowUp, 3),
        (NamedKey::PageUp, KeyCode::PageUp, 0),
        (NamedKey::PageDown, KeyCode::PageDown, 3),
        (NamedKey::ArrowLeft, KeyCode::ArrowLeft, 3),
        (NamedKey::ArrowRight, KeyCode::ArrowRight, 3),
    ] {
        driver.key(logical, physical);
        assert_eq!(driver.server_list().selected(), Some(row), "{logical:?}");
        assert_eq!(driver.world_entry_windows(), 0, "{logical:?}");
    }
    assert!(selected.borrow().is_empty());

    driver.click_row(2);
    assert_eq!(driver.server_list().selected(), Some(2));
    assert!(selected.borrow().is_empty());
    driver.click("login", "pick");
    driver.until(|front| front.screen() == Screen::CharacterSelect);
    assert_eq!(*selected.borrow(), [3]);
}

// GST-052A, Q-2132: a double click on a row connects to that row's world through GST-060's checks: a full world posts
// `world.full` and sends nothing; an open one connects.
#[test]
fn gst_052a_q2132_a_double_click_on_a_row_connects_to_its_world() {
    let source = list_form_source();
    let (mut driver, selected) = flat_list_driver(&source);
    driver.fix_row_height();
    driver.click_row(1);
    assert_eq!(driver.server_list().selected(), Some(1));
    driver.click_row(1);
    assert_eq!(driver.role("world.full").role, "world.full");
    driver.answer("world.full", BoxAnswer::Ok);
    assert!(selected.borrow().is_empty());

    driver.pause();
    driver.click_row(3);
    assert_eq!(driver.server_list().selected(), Some(3));
    assert!(selected.borrow().is_empty());
    driver.click_row(3);
    driver.until(|front| front.screen() == Screen::CharacterSelect);
    assert_eq!(*selected.borrow(), [4]);
}

// GST-052A, Q-2132: the profile check accepts a `world_list` binding naming a list control, and refuses it beside a
// group role that resolves in the same layout, or when the binding names a list control in one nation's login layout
// and another control in the other's.
#[test]
fn gst_052a_q2132_the_profile_check_accepts_the_list_form_and_refuses_an_ambiguous_one() {
    use cs_profile::{ProfileSource, engine::front::SCREENS_FILE};

    let schema = profile_schema().unwrap();
    let tables = engine_tables().unwrap();
    let refused = |source: &MemorySource, key: &str| {
        let error = Profile::load(source, &schema, &tables).unwrap_err();
        assert!(
            error
                .problems
                .iter()
                .any(|problem| problem.file == SCREENS_FILE && problem.key.as_deref() == Some(key)),
            "{key}: {error}"
        );
    };
    let source = list_form_source();
    Profile::load(&source, &schema, &tables).unwrap();
    let mut mapped = source.clone();
    mapped.insert(
        SCREENS_FILE,
        "[login]\nworld_list = 'server_list'\nconnect = 'pick'\n'group_name.{n}' = ''\n\
         'group_mark_left.{n}' = ''\n'group_mark_right.{n}' = ''\n",
    );
    Profile::load(&mapped, &schema, &tables).unwrap();

    let mut names = source.clone();
    names.insert(
        SCREENS_FILE,
        "[login]\nworld_list = 'server_list'\nconnect = 'pick'\n'group_name.{n}' = 'account_status'\n",
    );
    refused(&names, "login.group_name.1");

    // Nation 1's login layout has the list control; nation 2's has a text control at the same path.
    let mut nations = source.clone();
    let registry = String::from_utf8(
        nations
            .read(cs_formats::layout::registry::ASSET_ID, 1 << 20)
            .unwrap(),
    )
    .unwrap()
    .replace(
        "layout = \"ui/login.cslayout\"",
        "layout = { \"1\" = \"ui/login.cslayout\", \"2\" = \"ui/login-other.cslayout\" }",
    );
    let list_layout = source.read("ui/login.cslayout", 1 << 20).unwrap();
    let mut other =
        cs_formats::layout::read(&fixture(false, false).read("ui/login.cslayout", 1 << 20).unwrap()).unwrap();
    let mut text = other
        .root
        .children
        .iter()
        .find(|node| node.id == "account_status")
        .unwrap()
        .clone();
    text.id = "server_list".into();
    other.root.children.push(text);
    nations
        .insert(cs_formats::layout::registry::ASSET_ID, registry)
        .insert(
            "ui/login-other.cslayout",
            cs_formats::layout::write(&other).unwrap(),
        );
    refused(&nations, "login.world_list");
    nations.insert("ui/login-other.cslayout", list_layout);
    Profile::load(&nations, &schema, &tables).unwrap();
}

/// A login layout whose world list is a list control inside an offset group window, `servers`, beside the group's own
/// `pick` button, both bound by `profile/ui/screens.toml` (GST-052A), as an older login authors it.
fn grouped_list_form_source() -> MemorySource {
    use cs_formats::layout::{self, LayoutNode, NodeKind};
    use cs_profile::ProfileSource;

    let mut source = fixture(false, false);
    let mut login = layout::read(&source.read("ui/login.cslayout", 1 << 20).unwrap()).unwrap();
    let at = login
        .root
        .children
        .iter()
        .position(|node| node.id == "world_list")
        .unwrap();
    let old = login.root.children.remove(at);
    let find = |id: &str| old.children.iter().find(|node| node.id == id).unwrap().clone();
    let (name, mut pick) = (find("group_1"), find("connect"));
    let NodeKind::Text(text) = &name.kind else {
        panic!("expected a text control");
    };
    let mut list = name.clone();
    list.id = "server_list".into();
    list.rect = [30, 40, 180, 220];
    list.kind = NodeKind::List {
        font: text.font.clone(),
        row_colour: 0xffff_ffff,
    };
    pick.id = "pick".into();
    pick.rect = [30, 225, 110, 245];
    let group = LayoutNode {
        id: "servers".into(),
        rect: [120, 40, 330, 290],
        kind: NodeKind::Window { styles: vec![] },
        children: vec![list, pick],
        ..old.clone()
    };
    login.root.children.insert(at, group);
    source.insert("ui/login.cslayout", layout::write(&login).unwrap());
    source.insert(
        cs_profile::engine::front::SCREENS_FILE,
        "[login]\nworld_list = 'servers/server_list'\nconnect = 'servers/pick'\n",
    );
    source
}

// GST-052A, GST-052 (Q-2132): a list-form world list is a control of the login layout, not GST-052's world list
// window: it stays where its layout puts it inside its group, and its rows are drawn inside it. The selected row's
// outline lies inside the list's rect on screen, the group's on-screen origin plus the list's authored rect.
#[test]
fn gst_052a_q2132_a_list_in_an_offset_group_draws_its_rows_inside_the_list() {
    let source = grouped_list_form_source();
    let (mut driver, _) = flat_list_driver(&source);
    let cs_ui::controls::ControlState::List(rows) = &driver.panel("servers/server_list").control else {
        panic!("expected a list control");
    };
    let names: Vec<_> = rows.rows().iter().map(|row| row.text.as_str()).collect();
    assert_eq!(names, ["one", "two", "three", "four"]);
    assert_eq!(rows.selected(), Some(0));
    let [left, top, _, _] = driver.front.ui.windows.window(driver.id("login")).unwrap().rect();
    let [gl, gt, gr, gb] = driver.panel("servers").rect;
    assert_eq!([gl, gt, gr, gb], [left + 120, top + 40, left + 330, top + 290]);
    // The list's rect on screen: the group's origin plus the list's authored rect.
    let list = [gl + 30, gt + 40, gl + 180, gt + 220];

    // A fixed row height, so the rows' place does not hang on the font's line height.
    let window = driver.id("login");
    let node = driver.node_id("login", "servers/server_list");
    let tree = &mut driver.front.ui.windows.window_mut(window).unwrap().tree;
    let cs_ui::controls::ControlState::List(rows) = &mut tree.node_mut(node).unwrap().control else {
        panic!("expected a list control");
    };
    rows.set_row_height(ROW as f32);
    let mut draw = UiDrawList::default();
    driver.front.draw_ui(&mut draw);
    let outline: Vec<_> = draw
        .quads
        .iter()
        .filter(|quad| quad.texture == UiTexture::Solid && quad.colour == 0xff00_ff00)
        .map(|quad| quad.rect)
        .collect();
    assert!(!outline.is_empty(), "the selected row draws no outline");
    let [l, t, r, b] = list.map(|n| n as f32);
    for [ql, qt, qr, qb] in &outline {
        assert!(
            l <= *ql && *qr <= r && t <= *qt && *qb <= b,
            "row outline {:?} outside the list {list:?}",
            [ql, qt, qr, qb]
        );
    }
    assert_eq!(driver.panel("servers/server_list").rect, list);
}

// GST-040A: with `front.login.scene` the login windows are placed and work exactly as without it, and the scene takes
// no input: the same clicks, text, Tab and Return fill the same entries and log in, and the login window's controls,
// the world list among them, are placed as without it.
#[test]
fn gst_040a_login_windows_work_unchanged_with_a_login_scene() {
    const INTRO: &str = "profile/front/scenes/intro.toml";
    let mut outcomes = Vec::new();
    for scene in [false, true] {
        let mut source = fixture(false, false);
        if scene {
            source = source
                .with(
                    "profile/front/front.toml",
                    format!("login.scene = 'intro'\n{}", data::FRONT),
                )
                .with(
                    INTRO,
                    "
                    view = { eye = [0, 1, -4], at = [0, 1, 0] }
                    images = [{ texture = 'textures/moon.ktx2', at = [0, 0], scale = 4 }]
                    figures = [{ model = 'characters/figure.cschr', clip = 0 }]
                    ",
                );
        }
        let mut driver = default_driver(&source, "", "");
        driver.until(|front| front.screen() == Screen::Login);
        assert_eq!(driver.front.login_camera().is_some(), scene);
        let login = driver.id("login");
        let placed = |driver: &Driver| {
            let window = driver.front.ui.windows.window(login).unwrap();
            let nodes: Vec<_> = window
                .tree
                .visible_nodes()
                .map(|(_, node)| (node.control_id.clone(), node.rect))
                .collect();
            (window.rect(), nodes)
        };
        let before = placed(&driver);
        driver.click("login", "panel_account/password");
        driver.click("login", "panel_account/account");
        driver.type_text(data::ACCOUNT);
        driver.key(NamedKey::Tab, KeyCode::Tab);
        driver.type_text(data::PASSWORD);
        let typed = [
            driver.panel("panel_account/account").text.clone(),
            driver.panel("panel_account/password").text.clone(),
        ];
        driver.key(NamedKey::Enter, KeyCode::Enter);
        driver.until(|front| !front.worlds().is_empty());
        driver.frame();
        outcomes.push((before, typed, placed(&driver), driver.front.worlds().len()));
    }
    assert_eq!(
        outcomes[1].1,
        [Some(data::ACCOUNT.to_owned()), Some(data::PASSWORD.to_owned())]
    );
    assert_eq!(outcomes[0], outcomes[1]);
}
