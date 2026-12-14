//! Folder and file pickers. The shell has none of its own (ENG-162): a host may supply one, and a
//! [`PickButton`] asks it when clicked.
//!
//! The shell never blocks its frame on the host's picker (Q-1831): [`Ui::pick`] asks it on a
//! thread of its own and returns a [`PendingPick`], which a later frame finds answered. Only one
//! pick is open at a time; a pick asked for while one is open is refused.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{geom::Rect, ui::Ui, widgets::Button};

/// The name of the thread the host's picker is asked on.
pub const PICK_THREAD: &str = "cs-tool-shell-pick";

/// What to pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickKind {
    Folder,
    File,
}

/// A named group of file extensions, such as "Images" with `png` and `jpg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter {
    pub name: String,
    /// Extensions without the dot.
    pub extensions: Vec<String>,
}

/// What the host's picker should show.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PickRequest {
    pub title: String,
    /// The folder to open in, if any.
    pub start: Option<PathBuf>,
    /// File filters; empty for any file. Folders ignore them.
    pub filters: Vec<FileFilter>,
}

/// A native folder and file picker supplied by the host. Both calls may block until the user
/// chooses; `None` means cancelled. The shell calls them on a thread of its own, never on the UI
/// thread, so a picker must be [`Send`].
pub trait Picker {
    fn pick_folder(&mut self, request: &PickRequest) -> Option<PathBuf>;
    fn pick_file(&mut self, request: &PickRequest) -> Option<PathBuf>;
}

/// The host's picker as the shell holds it: shared with the thread a pick runs on.
#[derive(Clone)]
pub(crate) struct SharedPicker {
    picker: Arc<Mutex<Box<dyn Picker + Send>>>,
    /// Whether a pick is open.
    open: Arc<AtomicBool>,
}

impl SharedPicker {
    pub(crate) fn new(picker: Box<dyn Picker + Send>) -> Self {
        Self {
            picker: Arc::new(Mutex::new(picker)),
            open: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Whether a pick is open.
    pub(crate) fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    /// Asks the picker on a thread of its own; `None` when a pick is open already or the thread
    /// did not start.
    pub(crate) fn ask(&self, kind: PickKind, request: &PickRequest) -> Option<PendingPick> {
        if self
            .open
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let pending = PendingPick::default();
        let answer = pending.clone();
        let picker = Arc::clone(&self.picker);
        let open = Arc::clone(&self.open);
        let request = request.clone();
        let started = std::thread::Builder::new()
            .name(PICK_THREAD.to_owned())
            .spawn(move || {
                // Ends the pick even when the host's picker panics: the pick then counts as cancelled.
                let mut closed = Closed {
                    answer: &answer,
                    open: &open,
                    picked: None,
                };
                let mut picker = picker.lock().unwrap_or_else(PoisonError::into_inner);
                closed.picked = match kind {
                    PickKind::Folder => picker.pick_folder(&request),
                    PickKind::File => picker.pick_file(&request),
                };
            });
        match started {
            Ok(_) => Some(pending),
            Err(error) => {
                tracing::warn!(%error, "the pick thread did not start");
                self.open.store(false, Ordering::Release);
                None
            }
        }
    }
}

/// Closes a pick when its thread ends, then answers it: with the path picked, or as cancelled when
/// the picker panicked. A frame that finds the answer finds the pick closed.
struct Closed<'a> {
    answer: &'a PendingPick,
    open: &'a AtomicBool,
    picked: Option<PathBuf>,
}

impl Drop for Closed<'_> {
    fn drop(&mut self) {
        self.open.store(false, Ordering::Release);
        self.answer.answer(self.picked.take());
    }
}

#[derive(Debug, Default)]
enum Answer {
    #[default]
    Waiting,
    Answered(Option<PathBuf>),
    Taken,
}

/// A pick the host's picker is answering on a thread of its own (from [`Ui::pick`]). Poll it each
/// frame with [`Self::take`]; clones share the one answer.
#[derive(Debug, Clone, Default)]
pub struct PendingPick {
    answer: Arc<Mutex<Answer>>,
}

impl PendingPick {
    fn slot(&self) -> std::sync::MutexGuard<'_, Answer> {
        self.answer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answer(&self, picked: Option<PathBuf>) {
        let mut slot = self.slot();
        if matches!(*slot, Answer::Waiting) {
            *slot = Answer::Answered(picked);
        }
    }

    /// Whether the picker has not answered yet.
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        matches!(*self.slot(), Answer::Waiting)
    }

    /// The answer, once: `Some(Some(path))` when the user chose `path`, `Some(None)` when the
    /// pick was cancelled, `None` while the picker has not answered (or the answer was taken).
    pub fn take(&self) -> Option<Option<PathBuf>> {
        let mut slot = self.slot();
        match std::mem::replace(&mut *slot, Answer::Taken) {
            Answer::Answered(picked) => Some(picked),
            other => {
                *slot = other;
                None
            }
        }
    }
}

/// A button that asks the host's picker for a folder or file. Disabled when the host supplied no
/// picker. The picker is asked off the UI thread; the chosen path arrives in a later frame. While
/// the pick is open the button is disabled and its label ends in `...`, so a second press
/// does not open a second picker.
#[derive(Debug, Clone)]
pub struct PickButton {
    pub button: Button,
    pub kind: PickKind,
    pub request: PickRequest,
    /// The last path picked.
    pub picked: Option<PathBuf>,
    /// The open pick, if any.
    pending: Option<PendingPick>,
}

impl PickButton {
    /// What the label ends in while the pick is open.
    pub const WAITING: &'static str = "...";

    #[must_use]
    pub fn new(label: impl Into<String>, kind: PickKind, request: PickRequest) -> Self {
        Self {
            button: Button::new(label),
            kind,
            request,
            picked: None,
            pending: None,
        }
    }

    /// Whether the button waits for the host's picker to answer.
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// Draws the button. On a click it asks the picker, off the UI thread, and returns at once;
    /// returns the path the user chose in the frame that finds the answer (`None` in every other
    /// frame, and when the pick was cancelled).
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> Option<PathBuf> {
        let answered = self.pending.as_ref().and_then(PendingPick::take);
        if answered.is_some() {
            self.pending = None;
        }
        let waiting = self.pending.is_some();
        let enabled = self.button.enabled;
        self.button.enabled = enabled && ui.has_picker() && !waiting;
        let clicked = if waiting {
            let label = std::mem::take(&mut self.button.label);
            self.button.label = format!("{label}{}", Self::WAITING);
            let clicked = self.button.show(ui, rect);
            self.button.label = label;
            clicked
        } else {
            self.button.show(ui, rect)
        };
        self.button.enabled = enabled;
        if clicked && !waiting {
            self.pending = ui.pick(self.kind, &self.request);
        }
        let picked = answered.flatten()?;
        self.picked = Some(picked.clone());
        Some(picked)
    }
}
