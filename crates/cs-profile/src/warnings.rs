//! Warnings a profile load finds that do not stop it (ENG-164).
//!
//! A load prints its warnings to standard error, one line each, unless the thread that runs it is inside
//! [`collect_warnings`], which hands them back to the caller instead: a tool that embeds the loader has no standard
//! error its user sees, and forwards them to its own report. A loaded profile keeps its warnings either way
//! ([`Profile::warnings`](crate::Profile::warnings)).

use std::cell::RefCell;
use std::fmt;

/// A warning about a profile that does not stop it loading.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LoadWarning {
    /// The file the warning is about, such as `tables/quests.cstbl`.
    pub file: String,
    /// Where in the file, such as `row 7`, if the warning is about one place.
    pub at: Option<String>,
    /// What is wrong.
    pub message: String,
}

impl LoadWarning {
    pub(crate) fn at(file: &str, at: String, message: &str) -> Self {
        Self {
            file: file.to_owned(),
            at: Some(at),
            message: message.to_owned(),
        }
    }
}

impl fmt::Display for LoadWarning {
    /// `file at: message`, the line a load prints, such as `tables/quests.cstbl row 7: quest has no step 1`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.at {
            Some(at) => write!(f, "{} {at}: {}", self.file, self.message),
            None => write!(f, "{}: {}", self.file, self.message),
        }
    }
}

thread_local! {
    /// The warnings held for the innermost [`collect_warnings`] on this thread, if one runs.
    static HELD: RefCell<Option<Vec<LoadWarning>>> = const { RefCell::new(None) };
}

/// Runs `load` with every profile load it makes on this thread handing its warnings back instead of printing them,
/// and returns its result with those warnings, in the order they were found.
///
/// The loads may be nested anywhere in `load`, as in a runtime profile load that reads the profile through
/// [`Profile::load_with_rule_exports`](crate::Profile::load_with_rule_exports). A load that fails gives its warnings
/// too. Loads on other threads are not affected. Inside a `collect_warnings`, an inner one takes the warnings of its
/// own loads.
pub fn collect_warnings<T>(load: impl FnOnce() -> T) -> (T, Vec<LoadWarning>) {
    /// Puts back the outer collection, also when `load` panics.
    struct Restore(Option<Vec<LoadWarning>>);

    impl Drop for Restore {
        fn drop(&mut self) {
            let outer = self.0.take();
            HELD.with(|held| *held.borrow_mut() = outer);
        }
    }

    let restore = Restore(HELD.with(|held| held.borrow_mut().replace(Vec::new())));
    let value = load();
    let warnings = HELD.with(|held| held.borrow_mut().take()).unwrap_or_default();
    drop(restore);
    (value, warnings)
}

/// Reports a load's `warnings`: to the [`collect_warnings`] running on this thread, else to standard error.
pub(crate) fn report(warnings: &[LoadWarning]) {
    let printed = HELD.with(|held| match held.borrow_mut().as_mut() {
        Some(held) => {
            held.extend_from_slice(warnings);
            false
        }
        None => true,
    });
    if printed {
        for warning in warnings {
            eprintln!("{warning}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Output};

    use cs_formats::table::{KeyRef, Lookup, source};

    use super::*;
    use crate::{MemorySource, PROFILE_API, Profile, engine};

    /// Names the test the child process runs.
    const CHILD: &str = "CS_PROFILE_WARNING_TEST_CHILD";
    /// The warning [`quest_without_step_1`] gives.
    const LINE: &str = "tables/quests.cstbl row 7: quest has no step 1";

    /// In the child process that runs `test` (given as `concat!(module_path!(), "::<test name>")`), `None`. In any
    /// other process, runs that test alone in a child process, asserts that it ran and passed, and returns its output.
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

    /// A synthetic profile whose quest 7 has a step 2 and no step 1.
    fn quest_without_step_1() -> MemorySource {
        quests_with(b"[[row]]\nid = 7\ntitle = 'quest.seven'\n")
    }

    /// A synthetic profile with the given `quests` rows, whose quest 7 has a step 2 and no step 1.
    fn quests_with(quests: &[u8]) -> MemorySource {
        let tables = engine::engine_tables().unwrap();
        let compile = |name: &str, rows: &[u8]| {
            source::compile_with_schema(
                tables.get(name).unwrap(),
                &format!("tables/{name}.toml"),
                rows,
                &|_: &str, _: KeyRef<'_>| Lookup::Found,
                &Default::default(),
            )
            .unwrap()
            .bytes
        };
        MemorySource::new()
            .with(
                crate::MANIFEST_ID,
                format!("name = 'example'\nversion = '1.0.0'\nprofile_api = '{PROFILE_API}'\n"),
            )
            .with("tables/quests.cstbl", compile("quests", quests))
            .with(
                "tables/quest_steps.cstbl",
                compile("quest_steps", b"[[row]]\nquest = 7\nstep = 2\nvariant = 0\n"),
            )
    }

    fn load() -> Result<Profile, crate::LoadError> {
        Profile::load(
            &quest_without_step_1(),
            &engine::profile_schema().unwrap(),
            &engine::engine_tables().unwrap(),
        )
    }

    // ENG-164: a load inside `collect_warnings` hands its warning back, and the profile keeps it, with the text the
    // load prints; nothing goes to standard error.
    #[test]
    fn eng_164_collected_profile_warnings_are_handed_back_not_printed() {
        let Some(output) = in_child(concat!(
            module_path!(),
            "::eng_164_collected_profile_warnings_are_handed_back_not_printed"
        )) else {
            let (profile, warnings) = collect_warnings(load);
            let profile = profile.unwrap();
            assert_eq!(
                warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
                [LINE]
            );
            assert_eq!(profile.warnings(), warnings);
            // The collection ended with the call: a load after it prints again, which the parent sees.
            assert!(load().is_ok());
            println!("collected: {}", warnings.len());
            return;
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains("collected: 1"), "{stdout}");
        assert_eq!(
            stderr.lines().filter(|line| *line == LINE).count(),
            1,
            "only the load after the collection prints:\n{stderr}"
        );
    }

    // ENG-164: a load outside `collect_warnings` prints its warning to standard error as it always did, and the
    // profile still keeps it.
    #[test]
    fn eng_164_a_plain_profile_load_prints_its_warnings_to_stderr() {
        let Some(output) = in_child(concat!(
            module_path!(),
            "::eng_164_a_plain_profile_load_prints_its_warnings_to_stderr"
        )) else {
            let profile = load().unwrap();
            assert_eq!(
                profile
                    .warnings()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
                [LINE]
            );
            return;
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.lines().any(|line| line == LINE), "{stderr}");
    }

    // NQS-040 (Q-2150): a hidden quest without a step 1 is a flag set by `quest_set` and is not reported; a shown
    // quest without one still is.
    #[test]
    fn q2150_a_hidden_quest_without_step_1_is_not_reported() {
        let source = quests_with(
            b"[[row]]\nid = 7\ntitle = 'quest.seven'\nlist = 'hidden'\n\n[[row]]\nid = 8\ntitle = 'quest.eight'\n",
        );
        let (profile, warnings) = collect_warnings(|| {
            Profile::load(
                &source,
                &engine::profile_schema().unwrap(),
                &engine::engine_tables().unwrap(),
            )
        });
        profile.unwrap();
        assert_eq!(
            warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["tables/quests.cstbl row 8: quest has no step 1"]
        );
    }

    // ENG-164: an inner collection takes its own loads' warnings and the outer one goes on after it, also after a
    // panic inside.
    #[test]
    fn eng_164_nested_collections_take_their_own_warnings() {
        let warning = |message: &str| LoadWarning::at("tables/example.cstbl", "row 1".into(), message);
        let ((inner, panicked), outer) = collect_warnings(|| {
            report(&[warning("first")]);
            let (_, inner) = collect_warnings(|| report(&[warning("inner")]));
            let panicked = std::panic::catch_unwind(|| collect_warnings(|| panic!("load failed")));
            report(&[warning("last")]);
            (inner, panicked.is_err())
        });
        assert!(panicked);
        assert_eq!(inner, [warning("inner")]);
        assert_eq!(outer, [warning("first"), warning("last")]);
        assert_eq!(warning("inner").to_string(), "tables/example.cstbl row 1: inner");
        HELD.with(|held| assert!(held.borrow().is_none()));
    }
}
