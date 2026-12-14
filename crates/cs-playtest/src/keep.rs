//! TST-046A: keeping a playtest realm between sessions (`--keep [<run folder>]`).
//!
//! - Each start records its run folder as the last run (`<state>/last-run.toml`); stopping leaves the record.
//! - A kept run keeps its database, TLS certificate and key, realm id, signing keys and client folders. Its
//!   content release, server configuration, port and client realm file are made again, and a release the tool
//!   signs gets a number above the run's last one, so a kept client takes it as an update.
//! - Before the server starts, the database is copied with `cs-server backup` into `<run>/backups/` (the newest
//!   three are kept) and migrated with `cs-server migrate`. When either fails, the run is left as it was.

use std::ffi::OsStr;
use std::fs;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use crate::Error;
use crate::config::DATABASE;
use crate::folders::{Folders, private_dir, write_atomic};
use crate::server::{self, READY_FILE, Scope, Server};

/// The folder of a run's database backups.
pub const BACKUPS: &str = "backups";
/// How many backups a run keeps.
pub const BACKUPS_KEPT: usize = 3;

/// Record `run` as the last run started.
pub fn record(folders: &Folders, run: &Path) -> Result<(), Error> {
    let mut table = toml::Table::new();
    table.insert("run".into(), run.to_string_lossy().into_owned().into());
    write_atomic(&folders.last_run(), table.to_string().as_bytes())
}

/// The last run started, if one is recorded.
pub fn recorded(folders: &Folders) -> Option<PathBuf> {
    let table: toml::Table = fs::read_to_string(folders.last_run()).ok()?.parse().ok()?;
    Some(PathBuf::from(table.get("run")?.as_str()?))
}

/// The run `--keep` continues.
#[derive(Debug, PartialEq, Eq)]
pub struct Kept {
    pub run: PathBuf,
    /// The realm id of the run, which the new release keeps.
    pub realm: String,
}

/// The run folder named, or else the last run recorded. Reads only: a refusal changes and creates nothing.
pub fn choose(folders: &Folders, named: Option<&Path>) -> Result<Kept, Error> {
    let run = match named {
        Some(folder) => std::path::absolute(folder).map_err(|error| Error::io(folder, error))?,
        None => recorded(folders).ok_or_else(|| {
            Error::msg(format!(
                "--keep: no earlier playtest run is recorded in {}; start one without --keep first",
                folders.state.display()
            ))
        })?,
    };
    let not_a_run = || {
        Error::msg(format!(
            "--keep: {} is not a playtest run (it needs server.toml and {DATABASE}); nothing was changed",
            run.display()
        ))
    };
    let config = run.join("server.toml");
    if !config.is_file() || !run.join(DATABASE).is_file() {
        return Err(not_a_run());
    }
    let text = fs::read_to_string(&config).map_err(|error| Error::io(&config, error))?;
    let realm = crate::config::realm_of(&text).ok_or_else(not_a_run)?;
    Ok(Kept { run, realm })
}

/// Refuse a run whose realm is still running, as a second start is refused.
pub fn refuse_running(run: &Path) -> Result<(), Error> {
    if server::may_be_running(&run.join(READY_FILE)) {
        return Err(Error::msg(format!(
            "the realm of {} is still running; stop it with --stop first",
            run.display()
        )));
    }
    Ok(())
}

/// The release number in a release file of a store.
pub fn release_number(path: &Path) -> Option<NonZeroU64> {
    let bytes = fs::read(path).ok()?;
    let manifest =
        cs_pack_core::ReleaseManifest::decode_zstd(&bytes, &cs_pack_core::Limits::default()).ok()?;
    Some(manifest.identity().release)
}

/// The highest content release number the run has had: its composed store's release, and what its client cache
/// installed (the `current` marker and the `releases/live-<n>.release` files).
pub fn last_content_release(run: &Path, realm: &str) -> Option<NonZeroU64> {
    let cache = run.join("client/cache").join(realm);
    let marker = fs::read_to_string(cache.join("current")).ok();
    let marked = marker
        .as_deref()
        .and_then(|text| text.trim().strip_prefix("live "))
        .and_then(|number| number.parse().ok());
    let installed = fs::read_dir(cache.join("releases"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            name.to_str()?
                .strip_prefix("live-")?
                .strip_suffix(".release")?
                .parse()
                .ok()
        })
        .max();
    [
        release_number(&run.join("store/channels/live.release")),
        marked,
        installed,
    ]
    .into_iter()
    .flatten()
    .max()
}

/// The number of a release this tool signs: 1 for a fresh run, else one above the kept run's last.
pub fn next_release(last: Option<NonZeroU64>) -> Result<NonZeroU64, Error> {
    match last {
        None => Ok(NonZeroU64::MIN),
        Some(last) => last
            .checked_add(1)
            .ok_or_else(|| Error::msg("the kept run's release number cannot grow")),
    }
}

/// A new backup file in `backups`, named by the UTC time so names sort oldest first.
pub fn backup_file(backups: &Path, now: time::OffsetDateTime) -> Result<PathBuf, Error> {
    let format =
        time::macros::format_description!("[year][month][day]T[hour][minute][second].[subsecond digits:3]Z");
    let stamp = now
        .to_offset(time::UtcOffset::UTC)
        .format(format)
        .map_err(|error| Error::msg(error.to_string()))?;
    Ok(backups.join(format!("realm-{stamp}.sqlite")))
}

fn is_backup(name: &str) -> bool {
    name.strip_prefix("realm-")
        .and_then(|rest| rest.strip_suffix(".sqlite"))
        .is_some_and(|stamp| {
            !stamp.is_empty()
                && stamp
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'T' | b'Z' | b'.'))
        })
}

/// Remove all but the newest `kept` backups this tool made. Other files in the folder are left alone.
pub fn prune_backups(backups: &Path, kept: usize) -> Result<(), Error> {
    let mut names: Vec<String> = fs::read_dir(backups)
        .map_err(|error| Error::io(backups, error))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| is_backup(name))
        .collect();
    names.sort_unstable_by(|a, b| b.cmp(a));
    for name in names.iter().skip(kept) {
        let path = backups.join(name);
        fs::remove_file(&path).map_err(|error| Error::io(&path, error))?;
    }
    Ok(())
}

/// `cs-server backup` into `<run>/backups/`, then `cs-server migrate`, both on the database alone. Returns the
/// backup. On failure the backup just made (and the folder, if this made it) is removed again and older backups
/// stay, so the run is as it was; the error carries the server's message.
pub fn backup_and_migrate(server: &Server, now: time::OffsetDateTime) -> Result<PathBuf, Error> {
    let backups = server.run.join(BACKUPS);
    let made_folder = !backups.exists();
    private_dir(&backups).map_err(|error| Error::io(&backups, error))?;
    let file = backup_file(&backups, now)?;
    let undo = |file: Option<&Path>| {
        if let Some(file) = file {
            let _ = fs::remove_file(file);
        }
        if made_folder {
            let _ = fs::remove_dir(&backups);
        }
    };
    let backup = match server.query(&[OsStr::new("backup"), file.as_os_str()], Scope::Database) {
        Ok(output) => output,
        Err(error) => {
            undo(None);
            return Err(error);
        }
    };
    let migrate = match server.query(&[OsStr::new("migrate")], Scope::Database) {
        Ok(output) => output,
        Err(error) => {
            undo(Some(&file));
            return Err(error);
        }
    };
    prune_backups(&backups, BACKUPS_KEPT)?;
    // Both commands print a line about the database, never a password.
    let log = server.run.join("admin.log");
    let mut text = fs::read_to_string(&log).unwrap_or_default();
    text.push_str(&backup);
    text.push_str(&migrate);
    fs::write(&log, text).map_err(|error| Error::io(&log, error))?;
    Ok(file)
}

/// The two printed test accounts; the second is the level-2 GM.
pub const TEST_ACCOUNTS: [&str; 2] = ["Playtester", "PlaytestGM"];

/// Give the test accounts new passwords and make the GM level 2. A fresh run creates both; a kept run sets new
/// passwords with `cs-server account set-password`, creates either account that is missing, and leaves other
/// accounts alone. Passwords go to the server on its standard input, never in a file or on the command line.
/// Returns the passwords in [`TEST_ACCOUNTS`] order.
pub fn test_accounts(
    server: &Server,
    kept: bool,
    mut password: impl FnMut() -> Result<String, Error>,
) -> Result<[String; 2], Error> {
    let list = if kept {
        server.query(&[OsStr::new("account"), OsStr::new("list")], Scope::Config)?
    } else {
        String::new()
    };
    let existing = account_names(&list);
    let mut gm = TEST_ACCOUNTS[1];
    let mut passwords = [String::new(), String::new()];
    for (name, slot) in TEST_ACCOUNTS.into_iter().zip(&mut passwords) {
        let secret = password()?;
        match existing.iter().find(|stored| stored.eq_ignore_ascii_case(name)) {
            Some(stored) => {
                server.admin(&["account", "set-password", stored], Some(&secret))?;
                if name == TEST_ACCOUNTS[1] {
                    gm = stored;
                }
            }
            None => server.admin(&["account", "create", name], Some(&secret))?,
        }
        *slot = secret;
    }
    server.admin(&["account", "set-gm", gm, "2"], None)?;
    Ok(passwords)
}

/// The account names in `cs-server account list` output (tab-separated, after a header line).
pub fn account_names(list: &str) -> Vec<&str> {
    list.lines()
        .filter(|line| !line.starts_with("id\t"))
        .filter_map(|line| line.split('\t').nth(1))
        .filter(|name| !name.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(root: &Path) -> Folders {
        Folders {
            state: root.join("state/logs/playtest"),
            cache: root.join("cache/_playtest"),
        }
    }

    /// Every path under `root`, sorted.
    fn tree(root: &Path) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let mut folders = vec![root.to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path.clone());
                }
                paths.push(path);
            }
        }
        paths.sort();
        paths
    }

    #[test]
    fn tst_046a_the_last_run_is_recorded_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let folders = folders(dir.path());
        assert_eq!(recorded(&folders), None);
        private_dir(&folders.state).unwrap();
        let first = folders.state.join("run.00000001");
        let second = folders.state.join("run.00000002");
        record(&folders, &first).unwrap();
        assert_eq!(recorded(&folders), Some(first));
        record(&folders, &second).unwrap();
        assert_eq!(recorded(&folders), Some(second.clone()));
        // The record is apart from the running realm's, which a stop removes.
        assert_ne!(folders.last_run(), folders.current());
        fs::write(folders.current(), "run = \"x\"\nstop = \"stop-file\"\n").unwrap();
        fs::remove_file(folders.current()).unwrap();
        assert_eq!(recorded(&folders), Some(second));
    }

    #[test]
    fn tst_046a_keep_without_a_run_refuses_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let folders = folders(dir.path());
        // No recorded run: the message names the state folder, which is not created.
        let error = choose(&folders, None).unwrap_err().to_string();
        assert!(error.contains(&folders.state.display().to_string()), "{error}");
        assert!(error.contains("no earlier playtest run"), "{error}");
        assert!(tree(dir.path()).is_empty(), "{:?}", tree(dir.path()));

        // A folder that is not a run: the message names it, and nothing in it changes.
        let other = dir.path().join("photos");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("server.toml"), "[content]\nrealm = \"x\"\n").unwrap();
        let before = tree(dir.path());
        let error = choose(&folders, Some(&other)).unwrap_err().to_string();
        assert!(error.contains(&other.display().to_string()), "{error}");
        assert!(error.contains("is not a playtest run"), "{error}");
        assert_eq!(tree(dir.path()), before);
        // A missing folder, and a recorded run that is gone.
        let absent = dir.path().join("absent");
        let error = choose(&folders, Some(&absent)).unwrap_err().to_string();
        assert!(error.contains(&absent.display().to_string()), "{error}");
        private_dir(&folders.state).unwrap();
        record(&folders, &absent).unwrap();
        let error = choose(&folders, None).unwrap_err().to_string();
        assert!(error.contains(&absent.display().to_string()), "{error}");
        assert!(!absent.exists());

        // A run: its server configuration and database.
        fs::write(other.join(DATABASE), "").unwrap();
        let kept = choose(&folders, Some(&other)).unwrap();
        assert_eq!(kept.run, other);
        assert_eq!(kept.realm, "x");
        record(&folders, &other).unwrap();
        assert_eq!(choose(&folders, None).unwrap(), kept);
    }

    #[test]
    fn tst_046a_a_running_realm_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        refuse_running(dir.path()).unwrap();
        fs::write(dir.path().join(READY_FILE), format!("{}\n", std::process::id())).unwrap();
        let error = refuse_running(dir.path()).unwrap_err().to_string();
        assert!(error.contains("still running"), "{error}");
        assert!(error.contains(&dir.path().display().to_string()), "{error}");
    }

    #[test]
    fn tst_046a_backups_keep_the_newest_three() {
        let dir = tempfile::tempdir().unwrap();
        let start = time::macros::datetime!(2026-12-13 10:00:00 UTC);
        let mut made = Vec::new();
        for minutes in [5, 1, 4, 2, 3] {
            let file = backup_file(dir.path(), start + time::Duration::minutes(minutes)).unwrap();
            fs::write(&file, "").unwrap();
            made.push((minutes, file));
        }
        fs::write(dir.path().join("notes.txt"), "mine").unwrap();
        fs::write(dir.path().join("realm-old.sqlite.bak"), "mine").unwrap();
        prune_backups(dir.path(), BACKUPS_KEPT).unwrap();
        for (minutes, file) in &made {
            assert_eq!(file.exists(), *minutes >= 3, "{}", file.display());
        }
        assert!(dir.path().join("notes.txt").exists());
        assert!(dir.path().join("realm-old.sqlite.bak").exists());
        let name = backup_file(dir.path(), start).unwrap();
        assert_eq!(name.file_name().unwrap(), "realm-20261213T100000.000Z.sqlite");
        // Names sort in time order, within a second too.
        let later = backup_file(dir.path(), start + time::Duration::milliseconds(20)).unwrap();
        assert!(later > name);
    }

    #[test]
    fn tst_046a_a_signed_release_number_grows_past_the_kept_one() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path();
        assert_eq!(last_content_release(run, "playtest"), None);
        assert_eq!(next_release(None).unwrap().get(), 1);
        let cache = run.join("client/cache/playtest");
        fs::create_dir_all(cache.join("releases")).unwrap();
        fs::write(cache.join("current"), "live 4\n").unwrap();
        assert_eq!(
            last_content_release(run, "playtest").map(NonZeroU64::get),
            Some(4)
        );
        // A release the client installed later than the marker says.
        fs::write(cache.join("releases/live-6.release"), "").unwrap();
        fs::write(cache.join("releases/live-6.release.sig"), "").unwrap();
        fs::write(cache.join("releases/test-9.release"), "").unwrap();
        let last = last_content_release(run, "playtest");
        assert_eq!(last.map(NonZeroU64::get), Some(6));
        assert_eq!(next_release(last).unwrap().get(), 7);
        // Another realm's cache is not this run's.
        assert_eq!(last_content_release(run, "other"), None);
        assert!(next_release(Some(NonZeroU64::MAX)).is_err());
        assert_eq!(release_number(&run.join("store/channels/live.release")), None);

        // The run's composed release, numbered above what the client installed.
        let limits = cs_pack_core::Limits::default();
        let json = br#"{"format_version":1,"realm":"playtest","channel":"live","release":9,"created":"2026-12-13T10:00:00Z","packages":[],"client":{"minimum":"0.1.0","recommended":"0.1.0"}}"#;
        let manifest = cs_pack_core::ReleaseManifest::decode_json(json, &limits).unwrap();
        fs::create_dir_all(run.join("store/channels")).unwrap();
        fs::write(
            run.join("store/channels/live.release"),
            manifest.encode_zstd(&limits).unwrap(),
        )
        .unwrap();
        let last = last_content_release(run, "playtest");
        assert_eq!(last.map(NonZeroU64::get), Some(9));
        assert_eq!(next_release(last).unwrap().get(), 10);
    }

    /// A stand-in `cs-server` (a shell script in `outside`) for a run folder: it prints its arguments (which
    /// land in the run's `admin.log`), backs up by copying, refuses to migrate while `outside/newer` exists, lists
    /// the accounts in `outside/accounts`, and keeps the passwords it reads and the GM levels it sets in `outside`.
    #[cfg(unix)]
    fn fake_server(run: &Path, outside: &Path) -> Server {
        use std::os::unix::fs::PermissionsExt as _;
        let o = outside.display();
        let script = format!(
            r#"#!/bin/sh
echo "cs-server $*"
case "$1" in
backup) cp realm.sqlite "$2" || exit 1; echo "backed up and checked realm.sqlite to $2" ;;
migrate)
  if [ -e '{o}/newer' ]; then
    echo "cs-server: database schema version 99 is newer than supported version 3" >&2; exit 1
  fi
  echo "database schema is up to date at version 3" ;;
account)
  case "$2" in
  list) printf 'id\tname\tgm_level\tbanned\tcreated_at\tlast_login_at\n'; cat '{o}/accounts' 2>/dev/null ;;
  create|set-password) read -r password; printf '%s %s %s\n' "$2" "$3" "$password" >> '{o}/passwords' ;;
  set-gm) printf '%s %s\n' "$3" "$4" >> '{o}/gm' ;;
  esac ;;
esac
"#
        );
        let binary = outside.join("cs-server");
        fs::write(&binary, script).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        // Another test's child may briefly hold the new file open for writing ("text file busy").
        for _ in 0..50 {
            match std::process::Command::new(&binary).arg("noop").output() {
                Err(error) if error.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                result => {
                    result.unwrap();
                    break;
                }
            }
        }
        Server {
            binary,
            run: run.to_owned(),
        }
    }

    /// Every file under `root` with its contents.
    #[cfg(unix)]
    fn contents(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        tree(root)
            .into_iter()
            .filter(|path| path.is_file())
            .map(|path| {
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn tst_046a_the_database_is_backed_up_then_migrated_and_a_newer_schema_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (run, outside) = (dir.path().join("run"), dir.path().join("outside"));
        fs::create_dir_all(&run).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(run.join(DATABASE), "the realm").unwrap();
        let server = fake_server(&run, &outside);
        let now = time::macros::datetime!(2026-12-13 12:00:00 UTC);

        // A newer schema on a run's first keep: no backup and no backups folder are left.
        fs::write(outside.join("newer"), "").unwrap();
        let before = contents(&run);
        let error = backup_and_migrate(&server, now).unwrap_err().to_string();
        assert!(
            error.contains("database schema version 99 is newer than supported version 3"),
            "{error}"
        );
        assert_eq!(contents(&run), before);
        assert!(!run.join(BACKUPS).exists());
        fs::remove_file(outside.join("newer")).unwrap();

        // Three earlier backups: the new one is made, and the oldest goes.
        let backups = run.join(BACKUPS);
        fs::create_dir(&backups).unwrap();
        let older: Vec<PathBuf> = (1..=3)
            .map(|hours| {
                let file = backup_file(&backups, now - time::Duration::hours(hours)).unwrap();
                fs::write(&file, "older").unwrap();
                file
            })
            .collect();
        let file = backup_and_migrate(&server, now).unwrap();
        assert_eq!(file.parent(), Some(backups.as_path()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "the realm");
        assert!(older[0].exists() && older[1].exists() && !older[2].exists());
        let log = fs::read_to_string(run.join("admin.log")).unwrap();
        assert!(log.contains("backed up and checked"), "{log}");
        assert!(log.contains("up to date"), "{log}");

        // A newer schema later: the run, its backups included, is as it was.
        fs::write(outside.join("newer"), "").unwrap();
        let before = contents(&run);
        let later = now + time::Duration::hours(1);
        assert!(backup_and_migrate(&server, later).is_err());
        assert_eq!(contents(&run), before);
    }

    #[cfg(unix)]
    #[test]
    fn tst_046a_test_accounts_get_new_passwords_that_never_reach_the_run_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (run, outside) = (dir.path().join("run"), dir.path().join("outside"));
        fs::create_dir_all(&run).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let server = fake_server(&run, &outside);
        let read = |name: &str| fs::read_to_string(outside.join(name)).unwrap_or_default();

        // A fresh run creates both accounts.
        let fresh = test_accounts(&server, false, crate::account_password).unwrap();
        assert_eq!(
            read("passwords"),
            format!("create Playtester {}\ncreate PlaytestGM {}\n", fresh[0], fresh[1])
        );
        assert_eq!(read("gm"), "PlaytestGM 2\n");

        // A kept run: the player exists, the GM is missing, another account is there too.
        fs::write(outside.join("passwords"), "").unwrap();
        fs::write(outside.join("gm"), "").unwrap();
        fs::write(
            outside.join("accounts"),
            "1\tPlaytester\t0\tno\t-\t-\n3\tWanderer\t0\tno\t-\t-\n",
        )
        .unwrap();
        let kept = test_accounts(&server, true, crate::account_password).unwrap();
        assert_eq!(
            read("passwords"),
            format!(
                "set-password Playtester {}\ncreate PlaytestGM {}\n",
                kept[0], kept[1]
            )
        );
        assert_eq!(read("gm"), "PlaytestGM 2\n");
        for password in kept.iter().chain(&fresh) {
            // GST-040's length rule.
            assert!((8..=20).contains(&password.len()), "{password}");
        }
        assert!(kept.iter().all(|password| !fresh.contains(password)));

        // Both exist (the GM in another case): new passwords for both, and the GM level again.
        fs::write(outside.join("passwords"), "").unwrap();
        fs::write(outside.join("gm"), "").unwrap();
        fs::write(
            outside.join("accounts"),
            "1\tPlaytester\t0\tno\t-\t-\n2\tplaytestgm\t2\tno\t-\t-\n",
        )
        .unwrap();
        let again = test_accounts(&server, true, crate::account_password).unwrap();
        assert_eq!(
            read("passwords"),
            format!(
                "set-password Playtester {}\nset-password playtestgm {}\n",
                again[0], again[1]
            )
        );
        assert_eq!(read("gm"), "playtestgm 2\n");

        // No password was written anywhere in the run folder (admin.log holds the commands).
        assert!(run.join("admin.log").is_file());
        for (path, bytes) in contents(&run) {
            for password in fresh.iter().chain(&kept).chain(&again) {
                assert!(
                    !bytes
                        .windows(password.len())
                        .any(|window| window == password.as_bytes()),
                    "a password is in {}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn tst_046a_account_names_come_from_the_list() {
        let list = "id\tname\tgm_level\tbanned\tcreated_at\tlast_login_at\n\
                    1\tPlaytester\t0\tno\t2026-12-13T10:00:00Z\t-\n\
                    2\tWanderer\t0\tno\t2026-12-13T10:00:00Z\t-\n";
        assert_eq!(account_names(list), ["Playtester", "Wanderer"]);
        assert!(account_names("id\tname\tgm_level\n").is_empty());
    }
}
