//! ENG-164: a folder load reports its warnings to the caller's sink and writes nothing to standard error, or without a
//! sink prints them to standard error. Each test loads the folder in a child process of the test binary, so that the
//! parent can read the child's standard error.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
    sync::{Arc, Mutex, PoisonError},
};

use cs_pack_core::Limits;

use super::load_folder_with;
use crate::{
    kinds,
    progress::{Phase, ProgressSink},
    validate::zone_server::tests::{SERVER, dock},
};

/// Names the test the child process runs.
const CHILD: &str = "CS_PACK_SINK_TEST_CHILD";

/// The warnings the folder of [`folder`] gives, one from each check that reports one.
const WARNINGS: [&str; 4] = [
    // STR-004
    "warning: strings/en/settings.toml: missing string settings.display_recovered (SET-064)",
    // STR-005
    "string settings.tip: malformed placeholder",
    // STR-005A
    "warning: strings/en/settings.toml: string settings.won (en): placeholder {loser} is not among its declared args",
    // TER-033
    "warning: zones/dock.cszsrv: spawn[2].area: area extends outside terrain (TER-033)",
];

/// In the child process that runs `test` (given as `concat!(module_path!(), "::<test name>")`), `None`. In any other
/// process, runs that test alone in a child process, asserts that it ran and passed, and returns its output.
fn in_child(test: &str) -> Option<Output> {
    let name = test.split_once("::").map_or(test, |(_, path)| path);
    if std::env::var(CHILD).is_ok_and(|child| child == name) {
        return None;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{name} in its own process: {output:?}"
    );
    Some(output)
}

/// A folder package over [`dock`] with a strings source that lacks required strings, has a malformed placeholder
/// and uses an undeclared one, and a spawn area that extends past the terrain.
fn folder(root: &Path) {
    dock(root);
    fs::write(
        root.join("zones/dock.cszsrv"),
        format!("{SERVER}[[spawn]]\ntemplate = 1\narea = {{ rect = [-5, -5, 3, 3] }}\n"),
    )
    .unwrap();
    fs::create_dir_all(root.join("strings/en")).unwrap();
    fs::write(
        root.join("strings/en/settings.toml"),
        r#"settings.unsaved = "Apply the changes?"
"settings.tip" = "{unfinished"
settings.won = { text = "{winner} beat {loser}", args = ["winner"] }
"#,
    )
    .unwrap();
}

/// Records each call, warnings with their message.
#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl Recorder {
    fn push(&self, call: String) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(call);
    }

    fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl ProgressSink for Recorder {
    fn start(&self) {
        self.push("start".to_owned());
    }

    fn phase(&self, phase: Phase) {
        self.push(format!("phase {}", phase.name()));
    }

    fn total(&self, total: usize) {
        self.push(format!("total {total}"));
    }

    fn advance(&self, count: usize) {
        self.push(format!("advance {count}"));
    }

    fn diagnostic(&self, message: &str) {
        self.push(format!("warning {message}"));
    }
}

// ENG-164: with a sink, every warning the folder load finds (missing strings, string templates and placeholders, a
// spawn area past its terrain) goes to the sink, after its start, phases and counts, and none to standard error.
#[test]
fn eng_164_load_folder_with_a_sink_reports_warnings_there_and_none_to_stderr() {
    let Some(output) = in_child(concat!(
        module_path!(),
        "::eng_164_load_folder_with_a_sink_reports_warnings_there_and_none_to_stderr"
    )) else {
        let dir = tempfile::tempdir().unwrap();
        folder(dir.path());
        let recorder = Arc::new(Recorder::default());
        load_folder_with(
            dir.path(),
            None,
            &Limits::default(),
            &kinds::supported(),
            Some(recorder.clone()),
        )
        .unwrap();
        let calls = recorder.calls();
        assert_eq!(calls.first().map(String::as_str), Some("start"), "{calls:#?}");
        for call in ["phase reading", "phase tables"] {
            assert!(calls.iter().any(|line| line == call), "{call}: {calls:#?}");
        }
        assert!(calls.iter().any(|line| line.starts_with("total ")), "{calls:#?}");
        assert!(
            calls.iter().any(|line| line.starts_with("advance ")),
            "{calls:#?}"
        );
        for call in calls {
            println!("sink: {call}");
        }
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for warning in WARNINGS {
        assert!(
            stdout
                .lines()
                .any(|line| line.starts_with("sink: warning warning: ") && line.contains(warning)),
            "{warning:?} not given to the sink:\n{stdout}"
        );
    }
    assert!(
        !stderr.contains("warning"),
        "the load wrote to standard error:\n{stderr}"
    );
}

// ENG-164: without a sink, the folder load prints the same warnings to standard error, as `load_folder` does.
#[test]
fn eng_164_load_folder_with_no_sink_prints_warnings_to_stderr() {
    let Some(output) = in_child(concat!(
        module_path!(),
        "::eng_164_load_folder_with_no_sink_prints_warnings_to_stderr"
    )) else {
        let dir = tempfile::tempdir().unwrap();
        folder(dir.path());
        load_folder_with(dir.path(), None, &Limits::default(), &kinds::supported(), None).unwrap();
        return;
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    for warning in WARNINGS {
        assert!(
            stderr
                .lines()
                .any(|line| line.starts_with("warning: ") && line.contains(warning)),
            "{warning:?} not on standard error:\n{stderr}"
        );
    }
}

// ENG-164: `build_package` without a sink prints the folder's warnings to standard error, as `cs-pack build` and
// `load_folder` do, rather than dropping them.
#[test]
fn eng_164_build_package_with_no_sink_prints_warnings_to_stderr() {
    let Some(output) = in_child(concat!(
        module_path!(),
        "::eng_164_build_package_with_no_sink_prints_warnings_to_stderr"
    )) else {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        folder(&input);
        crate::build_package(&crate::BuildOptions::new(&input, dir.path().join("store"))).unwrap();
        return;
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    for warning in WARNINGS {
        assert!(
            stderr
                .lines()
                .any(|line| line.starts_with("warning: ") && line.contains(warning)),
            "{warning:?} not on standard error:\n{stderr}"
        );
    }
}

/// The warning the profile of [`quest_folder`] gives when a release is composed from it.
const QUEST_WARNING: &str = "tables/quests.cstbl row 7: quest has no step 1";

/// A folder package with a profile and a quest 7 that has a step 2 and no step 1.
fn quest_folder(root: &Path) {
    for (file, text) in [
        ("package.toml", "name = 'base'\nversion = '1.0.0'\n"),
        (
            "profile/profile.toml",
            "name = 'demo'\nversion = '1.0.0'\nprofile_api = '1.0'\n",
        ),
        ("tables/quests.toml", "[[row]]\nid = 7\ntitle = 'quest.seven'\n"),
        (
            "tables/quest_steps.toml",
            "[[row]]\nquest = 7\nstep = 2\nvariant = 0\n",
        ),
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

/// Builds [`quest_folder`] into a store and composes a release of it, reporting to `sink`.
fn compose_quests(sink: Option<Arc<dyn ProgressSink>>) {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let out = dir.path().join("store");
    quest_folder(&input);
    let built = crate::build_package(&crate::BuildOptions::new(&input, &out)).unwrap();
    let mut options = crate::ReleaseOptions::new(
        &out,
        "test-realm".parse().unwrap(),
        "live".parse().unwrap(),
        std::num::NonZeroU64::MIN,
        time::OffsetDateTime::UNIX_EPOCH,
        vec![built.package],
    );
    options.progress = sink;
    crate::compose_release(&options).unwrap();
}

// ENG-164: composing a release with a sink sends the profile's own load warnings (a quest without a step 1) to the
// sink as warnings, and none to standard error.
#[test]
fn eng_164_compose_release_with_a_sink_reports_profile_warnings_there() {
    let Some(output) = in_child(concat!(
        module_path!(),
        "::eng_164_compose_release_with_a_sink_reports_profile_warnings_there"
    )) else {
        let recorder = Arc::new(Recorder::default());
        compose_quests(Some(recorder.clone()));
        for call in recorder.calls() {
            println!("sink: {call}");
        }
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout
            .lines()
            .any(|line| line == format!("sink: warning warning: {QUEST_WARNING}")),
        "{QUEST_WARNING:?} not given to the sink:\n{stdout}"
    );
    assert!(
        !stderr.contains("quest has no step 1"),
        "the release wrote to standard error:\n{stderr}"
    );
}

// ENG-164: without a sink, the profile's load warnings are printed to standard error, as a profile load prints them.
#[test]
fn eng_164_compose_release_with_no_sink_prints_profile_warnings_to_stderr() {
    let Some(output) = in_child(concat!(
        module_path!(),
        "::eng_164_compose_release_with_no_sink_prints_profile_warnings_to_stderr"
    )) else {
        compose_quests(None);
        return;
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.lines().any(|line| line == QUEST_WARNING),
        "{QUEST_WARNING:?} not on standard error:\n{stderr}"
    );
}
