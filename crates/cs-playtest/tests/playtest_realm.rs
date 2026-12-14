//! T-TST-06, Linux half: the playtest tool starts a realm from an assets checkout, a headless client
//! logs in and enters the world, and `--stop` from another process brings the realm down with its
//! database closed cleanly.
//!
//! T-TST-07, Linux half: `--keep` continues that run with its accounts, characters and bags, under the
//! same TLS pin and with new passwords for the test accounts; without a run it fails and creates nothing.
//!
//! The tool builds the release server, client and launcher, so the realm tests are ignored by default.
//! Run them by name with `--ignored`. The Crescent case needs `CS_PLAYTEST_CRESCENT` (an assets
//! checkout with its Git LFS files) and is skipped without it. The `--keep` refusals need no build.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use base64::Engine as _;
use cs_bot::{Bot, BotTls, proto};

/// The first build of the release binaries can take a long time on a cold target folder.
const STARTUP: Duration = Duration::from_secs(3 * 3600);

#[test]
#[ignore = "builds the release server, client and launcher; run by name with --ignored"]
fn t_tst_06_synthetic_realm_logs_in_enters_the_world_and_stops() {
    let temp = tempfile::tempdir().unwrap();
    let assets = temp.path().join("assets");
    cs_testdata::smoke::generate(&assets.join("package")).unwrap();
    playtest_round_trip(temp.path(), &assets);
}

#[test]
#[ignore = "builds the release server, client and launcher; run by name with --ignored"]
fn t_tst_06_crescent_realm_logs_in_enters_the_world_and_stops() {
    let Some(assets) = std::env::var_os("CS_PLAYTEST_CRESCENT") else {
        eprintln!("SKIPPED: set CS_PLAYTEST_CRESCENT to an assets checkout");
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    playtest_round_trip(temp.path(), Path::new(&assets));
}

#[test]
#[ignore = "builds the release server, client and launcher; run by name with --ignored"]
fn t_tst_07_synthetic_realm_is_kept_between_sessions() {
    let temp = tempfile::tempdir().unwrap();
    let assets = temp.path().join("assets");
    cs_testdata::smoke::generate(&assets.join("package")).unwrap();
    keep_round_trip(temp.path(), &assets);
}

#[test]
fn t_tst_07_keep_without_a_run_fails_and_creates_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let assets = temp.path().join("assets");
    cs_testdata::smoke::generate(&assets.join("package")).unwrap();
    keep_refusals(temp.path(), &assets);
}

/// The tool with the PLAT-030 folders of a private user under `home`. The XDG variables move them on Linux only:
/// Windows takes Local AppData from the shell's known folders, not from the environment. The end-to-end tests that
/// use this are ignored by default and run on Linux; a test the release's Windows run executes uses
/// [`portable_tool`] instead.
fn tool(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cs-playtest"));
    command
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .stdin(Stdio::null());
    command
}

/// A copy of the tool in `install` beside a `portable.toml`, so its settings, cache and logs live under `install`
/// on every platform (PLAT-030 portable mode) and never in the user's own folders. Returns the command and the
/// playtest state folder it uses.
fn portable_tool(install: &Path) -> (Command, PathBuf) {
    fs::create_dir_all(install).unwrap();
    let copy = install.join(format!("cs-playtest{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_cs-playtest"), &copy).unwrap();
    fs::write(install.join("portable.toml"), "").unwrap();
    let mut command = Command::new(copy);
    command.stdin(Stdio::null());
    (command, install.join("logs").join("playtest"))
}

/// The tool's standard output, line by line.
fn lines(child: &mut Child) -> Receiver<String> {
    let (sender, receiver) = channel();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            println!("tool: {line}");
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    receiver
}

/// A playtest started by the test, running until [`Started::stop`].
struct Started {
    child: Child,
    output: Receiver<String>,
    /// What it printed up to its stop hint.
    printed: Vec<String>,
}

impl Started {
    /// Start the tool and wait until it prints how to stop the realm.
    fn new(home: &Path, args: &[&std::ffi::OsStr]) -> Self {
        let mut child = tool(home).args(args).stdout(Stdio::piped()).spawn().unwrap();
        let output = lines(&mut child);
        let mut printed = Vec::new();
        let deadline = Instant::now() + STARTUP;
        while !printed.iter().any(|line: &String| line.starts_with("Stop with")) {
            let left = deadline.saturating_duration_since(Instant::now());
            match output.recv_timeout(left) {
                Ok(line) => printed.push(line),
                Err(error) => {
                    let _ = child.kill();
                    panic!("the playtest did not start ({error}): {}", printed.join("\n"));
                }
            }
        }
        Self {
            child,
            output,
            printed,
        }
    }

    /// The rest of the line that starts with `prefix`.
    fn value(&self, prefix: &str) -> String {
        self.printed
            .iter()
            .find_map(|line| line.strip_prefix(prefix))
            .unwrap_or_else(|| panic!("no {prefix:?} line"))
            .trim()
            .to_owned()
    }

    /// The run folder, the two test accounts' passwords, the realm's login address and its TLS pins.
    fn realm(&self) -> (PathBuf, String, String, std::net::SocketAddr, Vec<String>) {
        let run = PathBuf::from(self.value("Building release binaries. Run directory "));
        let player = self.value("Playtester password ");
        let gm = self.value("PlaytestGM (GM level 2) password ");
        let realm =
            cs_pack_core::Realm::read(run.join("client/settings/playtest/realm.csrealm"), true).unwrap();
        let address = std::net::SocketAddr::from(([127, 0, 0, 1], realm.login().port.get()));
        let pins = realm
            .tls_pins()
            .iter()
            .map(|pin| base64::engine::general_purpose::STANDARD.encode(pin))
            .collect();
        (run, player, gm, address, pins)
    }

    /// `--stop` from another process; returns what the tool printed after its stop hint.
    fn stop(mut self, home: &Path) -> Vec<String> {
        let stop = tool(home).arg("--stop").output().unwrap();
        let said = String::from_utf8_lossy(&stop.stdout);
        assert!(stop.status.success(), "--stop failed: {said}");
        assert!(said.contains("Playtest realm stopped."), "{said}");

        let deadline = Instant::now() + Duration::from_secs(150);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the playtest did not exit after --stop"
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        // The reader ends with the tool's output.
        let rest: Vec<String> = self.output.iter().collect();
        assert!(status.success(), "the playtest exited with {status}: {rest:?}");
        assert!(
            rest.iter().any(|line| line == "Playtest realm stopped."),
            "{rest:?}"
        );
        rest
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(120), future)
                .await
                .expect("the headless client timed out")
        })
}

fn playtest_round_trip(home: &Path, assets: &Path) {
    let playtest = Started::new(
        home,
        &["--crescent".as_ref(), assets.as_os_str(), "--no-client".as_ref()],
    );
    let (run, player, gm, address, pins) = playtest.realm();
    // GST-040: the printed passwords fit the smallest login entry a package sets (20 bytes), so a player can type them.
    for password in [&player, &gm] {
        assert!((8..=20).contains(&password.len()), "{password}");
    }
    // State and logs are in the PLAT-030 logs folder.
    assert!(
        run.starts_with(home.join("state/crescentsiege/logs/playtest")),
        "{}",
        run.display()
    );
    let current = fs::read_to_string(home.join("state/crescentsiege/logs/playtest/current.toml")).unwrap();
    let method = current
        .lines()
        .find_map(|line| line.strip_prefix("stop = "))
        .unwrap()
        .trim_matches('"')
        .to_owned();
    let server_help = String::from_utf8(
        Command::new(server_binary())
            .args(["run", "--help"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let expected = if server_help.contains("--stop-file") {
        "stop-file"
    } else {
        "signal"
    };
    assert_eq!(method, expected);
    eprintln!("T-TST-06: --stop uses the {method} path");

    let creation = Creation::read(&assets.join("package"));
    let pins: Vec<&str> = pins.iter().map(String::as_str).collect();
    block_on(async {
        enter_world(address, &pins, "Playtester", &player, "Fieldhand", &creation).await;
        // The GM account's printed password works, and a new name creates an account
        // (ACC-005A).
        login(address, &pins, "PlaytestGM", &gm).await;
        login(address, &pins, "Newcomer7", "fresh-password-1").await;
    });

    playtest.stop(home);

    // The server shut down cleanly: every save confirmed and storage closed, which also ends
    // SQLite's write-ahead log.
    let log = fs::read_to_string(run.join("server.log")).unwrap();
    assert!(log.contains("cs-server stopped cleanly"), "{log}");
    assert!(run.join("realm.sqlite").is_file());
    assert!(
        !run.join("realm.sqlite-wal").exists(),
        "the database was left open"
    );
    assert!(!run.join("cs-server.ready").exists());
    assert!(
        !home
            .join("state/crescentsiege/logs/playtest/current.toml")
            .exists()
    );
    let again = tool(home).arg("--stop").output().unwrap();
    assert!(String::from_utf8_lossy(&again.stdout).contains("No running playtest realm."));
}

fn keep_round_trip(temp: &Path, assets: &Path) {
    let home = temp.join("home");
    let crescent = ["--crescent".as_ref(), assets.as_os_str(), "--no-client".as_ref()];
    let keep = [
        "--crescent".as_ref(),
        assets.as_os_str(),
        "--keep".as_ref(),
        "--no-client".as_ref(),
    ];
    let creation = Creation::read(&assets.join("package"));

    // A fresh run: a character on Playtester and on an auto-registered account.
    let first = Started::new(&home, &crescent);
    let (run, player, gm, address, pins) = first.realm();
    assert!(first.printed.iter().all(|line| !line.starts_with("Kept realm")));
    let pin_refs: Vec<&str> = pins.iter().map(String::as_str).collect();
    let (player_bag, other_bag) = block_on(async {
        let player_bag = enter_world(address, &pin_refs, "Playtester", &player, "Fieldhand", &creation).await;
        let other_bag = enter_world(
            address,
            &pin_refs,
            "Newcomer7",
            "fresh-password-1",
            "Wanderer",
            &creation,
        )
        .await;
        (player_bag, other_bag)
    });
    first.stop(&home);
    assert!(!run.join("backups").exists());
    // Stopping leaves the record of the last run.
    let last = fs::read_to_string(home.join("state/crescentsiege/logs/playtest/last-run.toml")).unwrap();
    assert!(
        last.contains(run.file_name().unwrap().to_str().unwrap()),
        "{last}"
    );

    // --keep: the same run and pin, new passwords for the test accounts, and the characters with their bags.
    let second = Started::new(&home, &keep);
    let (kept_run, kept_player, kept_gm, address, kept_pins) = second.realm();
    assert_eq!(kept_run, run);
    assert_eq!(kept_pins, pins, "the TLS pin changed");
    assert!(kept_player != player && kept_gm != gm);
    for password in [&kept_player, &kept_gm] {
        assert!((8..=20).contains(&password.len()), "{password}");
    }
    let kept_line = format!(
        "Kept realm playtest from {} (database backed up to ",
        run.display()
    );
    let at = |prefix: &str| second.printed.iter().position(|line| line.starts_with(prefix));
    let kept_at = at(&kept_line).unwrap_or_else(|| panic!("no kept line: {:?}", second.printed));
    assert!(kept_at < at("Playtester password ").unwrap());
    let backups: Vec<PathBuf> = fs::read_dir(run.join("backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let [backup] = backups.as_slice() else {
        panic!("expected one backup: {backups:?}");
    };
    assert_eq!(
        second.printed.get(kept_at),
        Some(&format!("{kept_line}{})", backup.display()))
    );
    let pin_refs: Vec<&str> = kept_pins.iter().map(String::as_str).collect();
    block_on(async {
        let bag = enter_kept(address, &pin_refs, "Playtester", &kept_player, "Fieldhand").await;
        assert_eq!(bag, player_bag);
        let bag = enter_kept(address, &pin_refs, "Newcomer7", "fresh-password-1", "Wanderer").await;
        assert_eq!(bag, other_bag);
        login(address, &pin_refs, "PlaytestGM", &kept_gm).await;
        // The old passwords are refused.
        refused(address, &pin_refs, "Playtester", &player).await;
        refused(address, &pin_refs, "PlaytestGM", &gm).await;
    });
    second.stop(&home);
    let log = fs::read_to_string(run.join("server.log")).unwrap();
    assert!(log.contains("cs-server stopped cleanly"), "{log}");

    keep_refusals(temp, assets);

    // A start without --keep is fresh again: a new run, without the characters.
    let third = Started::new(&home, &crescent);
    let (fresh_run, fresh_player, _, address, pins) = third.realm();
    assert_ne!(fresh_run, run);
    let pin_refs: Vec<&str> = pins.iter().map(String::as_str).collect();
    block_on(async {
        for (account, password) in [
            ("Playtester", fresh_player.as_str()),
            ("Newcomer7", "fresh-password-1"),
        ] {
            let (_, list) = world_session(address, &pin_refs, account, password).await;
            assert!(list.slots.iter().all(Option::is_none), "{account}: {list:?}");
        }
    });
    third.stop(&home);
    // The kept run is still there.
    assert!(run.join("realm.sqlite").is_file());
}

/// `--keep` with no earlier run, and with a folder that is not a run: the tool fails with a message naming the
/// folder and creates nothing.
fn keep_refusals(temp: &Path, assets: &Path) {
    let install = temp.join("install");
    let (_, state) = portable_tool(&install);
    let installed = || {
        let mut names: Vec<_> = fs::read_dir(&install)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = installed();
    let refused = |extra: &[&std::ffi::OsStr], expected: &[String]| {
        let mut args = vec!["--crescent".as_ref(), assets.as_os_str(), "--keep".as_ref()];
        args.extend_from_slice(extra);
        args.push("--no-client".as_ref());
        let output = portable_tool(&install).0.args(&args).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{said}");
        for text in expected {
            assert!(said.contains(text.as_str()), "{text:?} not in {said}");
        }
        // Nothing beside the tool and its portable.toml: no logs, state or cache folder.
        assert_eq!(installed(), before, "{said}");
    };
    // The folder's unique tail: Windows may print the temporary folder's prefix in its short or long form.
    let tail = Path::new(temp.file_name().unwrap()).join(state.strip_prefix(temp).unwrap());
    refused(
        &[],
        &["no earlier playtest run".to_owned(), tail.display().to_string()],
    );
    let folder = temp.join("not-a-run");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("notes.txt"), "mine").unwrap();
    refused(
        &[folder.as_os_str()],
        &[
            "is not a playtest run".to_owned(),
            Path::new(temp.file_name().unwrap())
                .join("not-a-run")
                .display()
                .to_string(),
        ],
    );
    let left: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["notes.txt"]);
}

/// The release `cs-server` beside the tool's own target folder, as the tool builds it.
fn server_binary() -> PathBuf {
    let tool = Path::new(env!("CARGO_BIN_EXE_cs-playtest"));
    let target = tool.parent().and_then(Path::parent).unwrap();
    target
        .join("release")
        .join(format!("cs-server{}", std::env::consts::EXE_SUFFIX))
}

/// A valid character choice from the package's TOML creation tables: the first creation row of a
/// race of the first nation, and its stat points on the first creation stat.
#[derive(Debug)]
struct Creation {
    nation: u8,
    race: u16,
    class: u16,
    stats: Vec<proto::CreationStat>,
}

impl Creation {
    fn read(package: &Path) -> Self {
        let rows = |name: &str| -> Vec<toml::Table> {
            let Ok(text) = fs::read_to_string(package.join("tables").join(name)) else {
                return Vec::new();
            };
            let mut table: toml::Table = text.parse().unwrap();
            match table.remove("row") {
                Some(toml::Value::Array(rows)) => rows
                    .into_iter()
                    .filter_map(|row| row.as_table().cloned())
                    .collect(),
                _ => Vec::new(),
            }
        };
        let int = |row: &toml::Table, key: &str| row.get(key).and_then(toml::Value::as_integer);
        let nation = rows("nations.toml")
            .iter()
            .filter_map(|row| int(row, "id"))
            .min()
            .unwrap();
        let races: Vec<i64> = rows("races.toml")
            .iter()
            .filter(|row| int(row, "nation") == Some(nation))
            .filter_map(|row| int(row, "id"))
            .collect();
        let creation = rows("creation.toml")
            .into_iter()
            .find(|row| int(row, "race").is_some_and(|race| races.contains(&race)))
            .expect("a creation row for the first nation");
        let mut stats: BTreeMap<i64, i64> = rows("creation_stats.toml")
            .iter()
            .filter_map(|row| Some((int(row, "order")?, int(row, "id")?)))
            .collect();
        let points = int(&creation, "points").unwrap_or(0);
        let stats = std::mem::take(&mut stats)
            .into_values()
            .enumerate()
            .map(|(index, id)| proto::CreationStat {
                id: u16::try_from(id).unwrap(),
                points: if index == 0 {
                    u16::try_from(points).unwrap()
                } else {
                    0
                },
            })
            .collect();
        Self {
            nation: u8::try_from(nation).unwrap(),
            race: u16::try_from(int(&creation, "race").unwrap()).unwrap(),
            class: u16::try_from(int(&creation, "class").unwrap()).unwrap(),
            stats,
        }
    }
}

fn hello(role: proto::Role) -> proto::Hello {
    Bot::hello_request(
        env!("CARGO_PKG_VERSION"),
        proto::Platform::Linux,
        "playtest",
        role,
    )
}

async fn login(address: std::net::SocketAddr, pins: &[&str], account: &str, password: &str) -> Bot {
    let mut bot = Bot::connect(address, "127.0.0.1", BotTls::pinned(pins).unwrap())
        .await
        .unwrap();
    bot.hello(hello(proto::Role::Login)).await.unwrap().unwrap();
    bot.login(account, password)
        .await
        .unwrap()
        .unwrap_or_else(|fail| panic!("{account} could not log in: {fail:?}"));
    bot
}

/// A world session at character select, with the account's character list.
async fn world_session(
    address: std::net::SocketAddr,
    pins: &[&str],
    account: &str,
    password: &str,
) -> (Bot, proto::CharacterList) {
    let mut bot = login(address, pins, account, password).await;
    let ticket = bot.select_server(1).await.unwrap();
    assert_eq!(ticket.host, "127.0.0.1");
    let world_address = std::net::SocketAddr::from(([127, 0, 0, 1], ticket.port));
    let mut world = Bot::connect(world_address, "127.0.0.1", BotTls::pinned(pins).unwrap())
        .await
        .unwrap();
    world.hello(hello(proto::Role::World)).await.unwrap().unwrap();
    let list = world.ticket(&ticket.ticket).await.unwrap();
    (world, list)
}

/// A login with a wrong password fails.
async fn refused(address: std::net::SocketAddr, pins: &[&str], account: &str, password: &str) {
    let mut bot = Bot::connect(address, "127.0.0.1", BotTls::pinned(pins).unwrap())
        .await
        .unwrap();
    bot.hello(hello(proto::Role::Login)).await.unwrap().unwrap();
    let answer = bot.login(account, password).await.unwrap();
    assert!(answer.is_err(), "{account} logged in with an old password");
}

/// Enter the world with the account's character `name` and return its bag.
async fn enter_kept(
    address: std::net::SocketAddr,
    pins: &[&str],
    account: &str,
    password: &str,
    name: &str,
) -> proto::Inventory {
    let (mut world, list) = world_session(address, pins, account, password).await;
    let character = list
        .slots
        .iter()
        .flatten()
        .find(|character| character.name == name)
        .unwrap_or_else(|| panic!("{account} has no {name}: {list:?}"));
    let entered = world.select_character(character.id).await.unwrap();
    let entry = world.zone_ready(entered.zone).await.unwrap();
    world.close(proto::DisconnectReason::Other);
    entry.inventory.expect("no bag snapshot")
}

/// Create the character `name` on the account, enter the world with it and return its bag.
async fn enter_world(
    address: std::net::SocketAddr,
    pins: &[&str],
    account: &str,
    password: &str,
    name: &str,
    creation: &Creation,
) -> proto::Inventory {
    let (mut world, _) = world_session(address, pins, account, password).await;
    let created = world
        .create_character(proto::CreateCharacter {
            slot: 0,
            name: name.into(),
            nation: creation.nation,
            race: creation.race,
            class: creation.class,
            appearance: vec![0, 0],
            stats: creation.stats.clone(),
        })
        .await
        .unwrap();
    assert_eq!(created.result, proto::CreateCharacterReason::Ok, "{creation:?}");
    let entered = world.select_character(created.summary.unwrap().id).await.unwrap();
    eprintln!("entered zone {:?}", entered.zone);
    let entry = world.zone_ready(entered.zone).await.unwrap();
    world.close(proto::DisconnectReason::Other);
    entry.inventory.expect("no bag snapshot")
}
