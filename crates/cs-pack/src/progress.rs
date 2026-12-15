use std::{
    fmt,
    io::{self, IsTerminal, Write},
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

const REFRESH_INTERVAL: Duration = Duration::from_millis(200);
const LOG_INTERVAL: Duration = Duration::from_secs(3);
const CLEAR_LINE: &str = "\r\x1b[2K";

/// The step a build or a release composition is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Phase {
    /// Reading and checking sources or resolved assets.
    Reading,
    /// Compiling meshes.
    Meshes,
    /// Encoding textures.
    Textures,
    /// Compiling or checking tables.
    Tables,
    /// Writing blobs, the package manifest or the release file.
    Writing,
}

impl Phase {
    /// The phase's lowercase name, as the command line shows it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Reading => "reading",
            Self::Meshes => "meshes",
            Self::Textures => "textures",
            Self::Tables => "tables",
            Self::Writing => "writing",
        }
    }
}

/// Receives the progress and the warnings of [`build_package`](crate::build_package),
/// [`compose_release`](crate::compose_release) and [`load_folder_with`](crate::load_folder_with).
///
/// Every method has an empty default, so an implementation overrides only what it shows. Calls come from the thread
/// that runs the work, in order; warnings from parallel work are reported in input order. With a sink the library
/// prints nothing: every warning comes here, the profile's own load warnings (a quest without a step 1, for one)
/// included ([`cs_profile::collect_warnings`]). Without one, [`build_package`](crate::build_package),
/// [`compose_release`](crate::compose_release), [`load_folder`](crate::load_folder) and `load_folder_with` print
/// their warnings to standard error, and report no progress.
pub trait ProgressSink: Send + Sync {
    /// The options were accepted and the work begins. Called once, before any other method.
    fn start(&self) {}

    /// The work moved to `phase`.
    fn phase(&self, phase: Phase) {
        let _ = phase;
    }

    /// The number of assets the work counts through, once known.
    fn total(&self, total: usize) {
        let _ = total;
    }

    /// `count` more assets are done.
    fn advance(&self, count: usize) {
        let _ = count;
    }

    /// A warning about the input that does not stop the work, as one line without its trailing newline.
    fn diagnostic(&self, message: &str) {
        let _ = message;
    }
}

/// Where the work's progress goes.
enum Output {
    /// Warnings to standard error, no progress: the default for in-process callers inside the crate.
    Stderr,
    /// Everything to a sink.
    Sink(Arc<dyn ProgressSink>),
    /// Warnings held back for [`Progress::replay`], so a build that compiles outputs on several threads reports
    /// them in input order (ARCH-031).
    Held(Mutex<Vec<String>>),
}

pub(crate) struct Progress {
    output: Output,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            output: Output::Stderr,
        }
    }
}

impl Progress {
    /// A progress that reports to `sink`; without one, warnings go to standard error and progress nowhere, as
    /// [`Progress::default`].
    pub(crate) fn reporting(sink: Option<Arc<dyn ProgressSink>>) -> Self {
        Self {
            output: sink.map_or(Output::Stderr, Output::Sink),
        }
    }

    /// A progress that shows nothing and holds its diagnostics until [`Progress::replay`].
    pub(crate) fn holding() -> Self {
        Self {
            output: Output::Held(Mutex::new(Vec::new())),
        }
    }

    /// Report the diagnostics `held` (from [`Progress::holding`]) on this progress, in the order they were made.
    pub(crate) fn replay(&self, held: Self) {
        let messages = match held.output {
            Output::Held(held) => held.into_inner().unwrap_or_else(PoisonError::into_inner),
            Output::Stderr | Output::Sink(_) => Vec::new(),
        };
        for message in messages {
            self.diagnostic(format_args!("{message}"));
        }
    }

    /// The diagnostics held so far.
    #[cfg(test)]
    pub(crate) fn held(&self) -> Vec<String> {
        match &self.output {
            Output::Held(held) => held.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            Output::Stderr | Output::Sink(_) => Vec::new(),
        }
    }

    fn sink(&self) -> Option<&dyn ProgressSink> {
        match &self.output {
            Output::Sink(sink) => Some(sink.as_ref()),
            Output::Stderr | Output::Held(_) => None,
        }
    }

    pub(crate) fn start(&self) {
        if let Some(sink) = self.sink() {
            sink.start();
        }
    }

    pub(crate) fn phase(&self, phase: Phase) {
        if let Some(sink) = self.sink() {
            sink.phase(phase);
        }
    }

    pub(crate) fn total(&self, total: usize) {
        if let Some(sink) = self.sink() {
            sink.total(total);
        }
    }

    pub(crate) fn advance(&self, count: usize) {
        if let Some(sink) = self.sink() {
            sink.advance(count);
        }
    }

    /// Runs `load`, a profile load: with a sink (or holding), the profile's warnings go to [`Self::diagnostic`] as
    /// the other warnings do; otherwise the profile prints them to standard error, as a profile load always does.
    pub(crate) fn profile_load<T>(&self, load: impl FnOnce() -> T) -> T {
        match &self.output {
            Output::Stderr => load(),
            Output::Sink(_) | Output::Held(_) => {
                let (value, warnings) = cs_profile::collect_warnings(load);
                for warning in warnings {
                    self.diagnostic(format_args!("warning: {warning}"));
                }
                value
            }
        }
    }

    pub(crate) fn diagnostic(&self, message: fmt::Arguments<'_>) {
        match &self.output {
            Output::Held(held) => held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(message.to_string()),
            Output::Sink(sink) => sink.diagnostic(&message.to_string()),
            Output::Stderr => {
                let _ = writeln!(io::stderr().lock(), "{message}");
            }
        }
    }
}

/// The command line's progress on standard error: warnings, and unless quiet a status line, redrawn in place on a
/// terminal and logged at phase changes otherwise.
pub(crate) struct StatusLine {
    quiet: bool,
    terminal: bool,
    display: Mutex<Option<Display>>,
}

impl StatusLine {
    /// Run `work` with a status line (no status line if `quiet`), which shows from [`ProgressSink::start`] until
    /// `work` returns.
    pub(crate) fn run<T, E>(
        quiet: bool,
        work: impl FnOnce(Arc<dyn ProgressSink>) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let status = Arc::new(Self {
            quiet,
            terminal: io::stderr().is_terminal(),
            display: Mutex::new(None),
        });
        if quiet {
            return work(status);
        }
        let result = thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel::<()>();
            let display = &status;
            let _ = thread::Builder::new().spawn_scoped(scope, move || {
                while stopped.recv_timeout(REFRESH_INTERVAL) == Err(mpsc::RecvTimeoutError::Timeout) {
                    display.refresh();
                }
            });
            let result = work(status.clone());
            drop(stop);
            result
        });
        if let Some(display) = status.display().as_mut() {
            let mut stderr = io::stderr().lock();
            if display.terminal && result.is_err() {
                let _ = write!(stderr, "{CLEAR_LINE}");
            } else {
                display.draw(&mut stderr, Instant::now());
                if display.terminal {
                    let _ = writeln!(stderr);
                }
            }
            let _ = stderr.flush();
        }
        result
    }

    fn refresh(&self) {
        if let Some(display) = self.display().as_mut() {
            let mut stderr = io::stderr().lock();
            display.draw(&mut stderr, Instant::now());
            let _ = stderr.flush();
        }
    }

    fn display(&self) -> MutexGuard<'_, Option<Display>> {
        self.display.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ProgressSink for StatusLine {
    fn start(&self) {
        if self.quiet {
            return;
        }
        *self.display() = Some(Display {
            terminal: self.terminal,
            started: Instant::now(),
            last_log: None,
            phase: Phase::Reading,
            done: 0,
            total: None,
        });
        self.refresh();
    }

    fn phase(&self, phase: Phase) {
        if let Some(display) = self.display().as_mut() {
            display.phase = phase;
        }
    }

    fn total(&self, total: usize) {
        if let Some(display) = self.display().as_mut() {
            display.total = Some(total);
        }
    }

    fn advance(&self, count: usize) {
        if let Some(display) = self.display().as_mut() {
            display.done += count;
        }
    }

    fn diagnostic(&self, message: &str) {
        let mut display = self.display();
        let mut stderr = io::stderr().lock();
        if let Some(display) = display.as_mut().filter(|display| display.terminal) {
            let _ = writeln!(stderr, "{CLEAR_LINE}{message}");
            display.draw(&mut stderr, Instant::now());
            let _ = stderr.flush();
        } else {
            let _ = writeln!(stderr, "{message}");
        }
    }
}

struct Display {
    terminal: bool,
    started: Instant,
    last_log: Option<(Phase, Instant)>,
    phase: Phase,
    done: usize,
    total: Option<usize>,
}

impl Display {
    fn draw(&mut self, out: &mut impl Write, now: Instant) {
        if !self.terminal
            && self
                .last_log
                .is_some_and(|(phase, at)| phase == self.phase || now.duration_since(at) < LOG_INTERVAL)
        {
            return;
        }

        let total = self
            .total
            .map_or_else(|| "?".to_owned(), |total| total.to_string());
        let phase = self.phase.name();
        let done = self.done;
        let elapsed = now.duration_since(self.started).as_secs_f64();
        if self.terminal {
            let _ = write!(
                out,
                "{CLEAR_LINE}cs-pack: {phase}, assets {done}/{total} ({elapsed:.1}s)"
            );
        } else {
            let _ = writeln!(out, "cs-pack: {phase}, assets {done}/{total} ({elapsed:.1}s)");
            self.last_log = Some((self.phase, now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Engine #43 playtest acceptance, PKG-090.
    #[test]
    fn redirected_progress_logs_phase_changes_at_most_once_per_interval() {
        let started = Instant::now();
        let mut display = Display {
            terminal: false,
            started,
            last_log: None,
            phase: Phase::Reading,
            done: 0,
            total: None,
        };
        let mut out = Vec::new();
        display.draw(&mut out, started);
        display.phase = Phase::Meshes;
        display.total = Some(10);
        display.done = 2;
        display.draw(&mut out, started + REFRESH_INTERVAL);
        display.phase = Phase::Textures;
        display.done = 5;
        display.draw(&mut out, started + LOG_INTERVAL);
        display.draw(&mut out, started + LOG_INTERVAL * 2);
        display.phase = Phase::Writing;
        display.done = 10;
        display.draw(&mut out, started + LOG_INTERVAL * 2);
        assert_eq!(
            out,
            b"cs-pack: reading, assets 0/? (0.0s)\n\
              cs-pack: textures, assets 5/10 (3.0s)\n\
              cs-pack: writing, assets 10/10 (6.0s)\n"
        );
    }
}
