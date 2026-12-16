//! LCH-045 game settings (Q-1953): for a realm whose installed package has no settings window, the
//! launcher edits that realm's `realm`-scope video, effects, interface and audio settings (SET-010,
//! SET-011) in `<realm>/settings.toml` (SET-030).
//!
//! The keys, types, ranges and defaults are the engine's settings schema in `cs-profile`, built from
//! the engine's own profile defaults, so no realm content is read (LCH-041). The file is read
//! leniently (SET-032) and changed one key at a time: each change reads the file again, sets or
//! removes that one key, keeps every other key (unknown ones too) as read, and replaces the file
//! atomically (PLAT-032).

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use cs_platform::fs::atomic_write_with_staged_hook;
use cs_profile::Profile;
use cs_profile::engine::{engine_tables, profile_schema};
use cs_profile::settings_schema::{self, Scope, Setting, SettingType};
use serde::Serialize as _;
use toml::{Table, Value};

/// The realm-scope settings file in the realm's settings folder (SET-030).
pub const FILE_NAME: &str = "settings.toml";
/// SET-031's size limit.
pub const MAX_FILE_BYTES: usize = 256 * 1024;

/// The engine schema and the rows this view edits, in the order shown.
#[derive(Debug)]
struct GameSchema {
    all: settings_schema::Schema,
    rows: Vec<Setting>,
}

/// Whether `setting` is one of LCH-045's keys: the `realm`-scope keys of SET-010 (`video.*`,
/// `effects.*`, `ui.scale`, `interface.cursor`) and SET-011 (`audio.*`).
fn listed(setting: &Setting) -> bool {
    setting.scope == Scope::Realm
        && (["video.", "effects.", "ui.", "audio."]
            .iter()
            .any(|prefix| setting.key.starts_with(prefix))
            || setting.key == "interface.cursor")
}

/// Sections in display order: SET-010's video, effects and interface rows, then SET-011's audio.
fn section(key: &str) -> usize {
    ["video.", "effects.", "ui.", "interface.", "audio."]
        .iter()
        .position(|prefix| key.starts_with(prefix))
        .unwrap_or(usize::MAX)
}

fn schema() -> Option<&'static GameSchema> {
    static SCHEMA: OnceLock<Option<GameSchema>> = OnceLock::new();
    SCHEMA
        .get_or_init(|| {
            let profile = match (profile_schema(), engine_tables()) {
                (Ok(schema), Ok(tables)) => Profile::defaults(&schema, &tables),
                (Err(error), _) => {
                    tracing::error!(%error, "the compiled-in profile schema did not build");
                    return None;
                }
                (_, Err(error)) => {
                    tracing::error!(%error, "the compiled-in engine tables did not build");
                    return None;
                }
            };
            // The engine's own profile defaults: a profile-narrowed range (view distance) is shown
            // as the schema's, and the client clamps it (LCH-045).
            let all = settings_schema::schema(&profile);
            let mut rows: Vec<_> = all.values().filter(|s| listed(s)).cloned().collect();
            rows.sort_by_key(|setting| section(&setting.key));
            Some(GameSchema { all, rows })
        })
        .as_ref()
}

/// The settings LCH-045 shows, in display order. Empty only if the compiled-in schema failed to
/// build, which the log reports.
pub fn settings() -> &'static [Setting] {
    schema().map_or(&[], |schema| schema.rows.as_slice())
}

fn setting(key: &str) -> Option<&'static Setting> {
    settings().iter().find(|setting| setting.key == key)
}

/// One key as the file holds it, read as SET-032 says.
#[derive(Clone, Debug, PartialEq)]
pub enum Stored {
    /// The file does not set the key: the client resolves it from the package's profile (KOP-141).
    Default,
    /// A valid value.
    Set(Value),
    /// A number outside its range or between steps: the client uses `used`. The file keeps `stored`
    /// until the player changes or resets the key.
    Adjusted { stored: Value, used: Value },
    /// A value of the wrong type or an enum value the schema lacks: the client uses the default.
    Invalid(Value),
}

impl Stored {
    /// The value the client uses from the file, or `None` for the default.
    pub fn used(&self) -> Option<&Value> {
        match self {
            Self::Set(value) | Self::Adjusted { used: value, .. } => Some(value),
            Self::Default | Self::Invalid(_) => None,
        }
    }
}

/// Why a file's contents read as defaults (SET-032).
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FileProblem {
    #[error("the settings file exceeds 256 KiB")]
    TooLarge,
    #[error("the settings file is not UTF-8")]
    Utf8,
    #[error("the settings file is not valid TOML")]
    Toml,
    #[error("the settings file needs format = 1")]
    Format,
    /// The file exists but could not be read. Changes are refused, so its contents are never lost.
    #[error("the settings file could not be read: {0}")]
    Unreadable(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    #[error("{0} is not a game setting the launcher edits")]
    UnknownKey(String),
    #[error("{key} does not accept {value}")]
    Refused { key: String, value: String },
    #[error(transparent)]
    File(#[from] FileProblem),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The realm's `settings.toml` as read: every key, LCH-045's and all others, without `format`.
#[derive(Clone, Debug, PartialEq)]
pub struct GameSettings {
    path: PathBuf,
    table: Table,
    problem: Option<FileProblem>,
}

impl GameSettings {
    /// Reads `path` leniently (SET-032). A missing file has every key at its default. A file that is
    /// too large, not UTF-8, not TOML or not `format = 1` reads as all defaults and reports why;
    /// reading never renames or changes it.
    pub fn read(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let (table, problem) = match read_table(&path) {
            Ok(table) => (table, None),
            Err(problem) => {
                tracing::warn!(file = %path.display(), %problem, "game settings read as defaults");
                (Table::new(), Some(problem))
            }
        };
        Self { path, table, problem }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn problem(&self) -> Option<&FileProblem> {
        self.problem.as_ref()
    }

    /// The raw value at a dotted key, of any key the file holds.
    pub fn raw(&self, key: &str) -> Option<&Value> {
        nested(&self.table, key)
    }

    /// LCH-045's view of one of its keys. Other keys read as [`Stored::Default`].
    pub fn stored(&self, key: &str) -> Stored {
        let (Some(setting), Some(value)) = (setting(key), self.raw(key)) else {
            return Stored::Default;
        };
        match normalize(&setting.ty, value) {
            Some(used) if &used == value => Stored::Set(used),
            Some(used) => Stored::Adjusted {
                stored: value.clone(),
                used,
            },
            None => Stored::Invalid(value.clone()),
        }
    }

    /// Sets one key (`Some`) or removes it (`None`, "reset"), and writes the file. The file is read
    /// again first, so every other key stays as it is on disk. A value outside the schema's range is
    /// clamped and rounded to its step (SET-032); one of the wrong type, an enum value the schema lacks
    /// or a string over its length is refused. Writing nothing changes nothing on disk.
    pub fn change(path: impl Into<PathBuf>, key: &str, value: Option<Value>) -> Result<Self, ChangeError> {
        Self::change_with_staged_hook(path, key, value, || {})
    }

    /// [`Self::change`] with a hook that runs once the new file is durable beside the old one and
    /// before it replaces it (PLAT-032), for tests.
    #[doc(hidden)]
    pub fn change_with_staged_hook(
        path: impl Into<PathBuf>,
        key: &str,
        value: Option<Value>,
        staged: impl FnOnce(),
    ) -> Result<Self, ChangeError> {
        let setting = setting(key).ok_or_else(|| ChangeError::UnknownKey(key.to_owned()))?;
        let value = value
            .map(|value| {
                accept(&setting.ty, &value).ok_or_else(|| ChangeError::Refused {
                    key: key.to_owned(),
                    value: value.to_string(),
                })
            })
            .transpose()?;
        let mut current = Self::read(path);
        let bad = match &current.problem {
            None => false,
            Some(problem @ FileProblem::Unreadable(_)) => return Err(ChangeError::File(problem.clone())),
            Some(_) => true,
        };
        if !bad && nested(&current.table, key) == value.as_ref() {
            return Ok(current);
        }
        set_nested(&mut current.table, key, value);
        let bytes = encode(&current.table)?;
        if let Some(parent) = current.path.parent() {
            fs::create_dir_all(parent)?;
        }
        if bad {
            // SET-032: an invalid file is kept as `<file>.bad`, replacing an older one.
            fs::rename(&current.path, bad_path(&current.path))?;
            current.problem = None;
        }
        atomic_write_with_staged_hook(&current.path, bytes.as_bytes(), staged)?;
        Ok(current)
    }
}

/// `settings.toml.bad` beside `settings.toml`.
pub fn bad_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bad");
    path.with_file_name(name)
}

fn read_table(path: &Path) -> Result<Table, FileProblem> {
    let mut bytes = Vec::new();
    match File::open(path).and_then(|file| file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes)) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Table::new()),
        Err(error) => return Err(FileProblem::Unreadable(error.to_string())),
    }
    if bytes.len() > MAX_FILE_BYTES {
        return Err(FileProblem::TooLarge);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| FileProblem::Utf8)?;
    let mut table: Table = toml::from_str(text).map_err(|_| FileProblem::Toml)?;
    if table.remove("format") != Some(Value::Integer(1)) {
        return Err(FileProblem::Format);
    }
    Ok(table)
}

/// SET-031: `format = 1` first, then the values as dotted keys: the keys the schema names in schema
/// order, as the client writes them (SET-035), then the file's other keys as read.
fn encode(table: &Table) -> io::Result<String> {
    let mut rest = table.clone();
    let mut output = String::from("format = 1\n");
    if let Some(schema) = schema() {
        for key in schema.all.keys() {
            if let Some(value) = nested(table, key) {
                append(&mut output, &key.split('.').collect::<Vec<_>>(), value)?;
                set_nested(&mut rest, key, None);
            }
        }
    }
    append_tree(&mut output, &mut Vec::new(), &rest)?;
    if output.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, FileProblem::TooLarge));
    }
    Ok(output)
}

/// Every value under `table` as a dotted key, so no table header can clash with a dotted key above it.
fn append_tree<'a>(output: &mut String, path: &mut Vec<&'a str>, table: &'a Table) -> io::Result<()> {
    for (part, value) in table {
        path.push(part);
        match value.as_table() {
            Some(child) if !child.is_empty() => append_tree(output, path, child)?,
            _ => append(output, path, value)?,
        }
        path.pop();
    }
    Ok(())
}

fn append(output: &mut String, path: &[&str], value: &Value) -> io::Result<()> {
    for (index, part) in path.iter().enumerate() {
        if index > 0 {
            output.push('.');
        }
        key_part(output, part);
    }
    output.push_str(" = ");
    value
        .serialize(toml::ser::ValueSerializer::new(output))
        .map_err(io::Error::other)?;
    output.push('\n');
    Ok(())
}

/// A bare key part as it is, any other quoted.
fn key_part(output: &mut String, part: &str) {
    if !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        output.push_str(part);
        return;
    }
    output.push('"');
    for ch in part.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{0}'..='\u{1f}' | '\u{7f}' => output.push_str(&format!("\\u{:04x}", u32::from(ch))),
            _ => output.push(ch),
        }
    }
    output.push('"');
}

fn nested<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
    let mut parts = key.split('.').peekable();
    let mut table = table;
    while let Some(part) = parts.next() {
        let value = table.get(part)?;
        if parts.peek().is_none() {
            return Some(value);
        }
        table = value.as_table()?;
    }
    None
}

/// Sets or removes a dotted key, dropping tables it leaves empty.
fn set_nested(table: &mut Table, key: &str, value: Option<Value>) {
    if let Some((head, rest)) = key.split_once('.') {
        if value.is_some() && !table.get(head).is_some_and(Value::is_table) {
            table.insert(head.to_owned(), Value::Table(Table::new()));
        }
        if let Some(child) = table.get_mut(head).and_then(Value::as_table_mut) {
            set_nested(child, rest, value);
            if child.is_empty() {
                table.remove(head);
            }
        }
    } else if let Some(value) = value {
        table.insert(key.to_owned(), value);
    } else {
        table.remove(key);
    }
}

/// A player's value as the launcher writes it: valid values as given, numbers clamped and rounded as
/// SET-032 reads them, anything else refused.
fn accept(ty: &SettingType, value: &Value) -> Option<Value> {
    let value = normalize(ty, value)?;
    Some(match (ty, value) {
        // Whole numbers for a float setting are written as floats, without rounding noise.
        (SettingType::Float { .. }, value) => {
            match value.as_float().or_else(|| value.as_integer().map(|n| n as f64)) {
                Some(n) => Value::Float((n * 1e6).round() / 1e6),
                None => value,
            }
        }
        (_, value) => value,
    })
}

/// SET-032's reading of one value: a valid value as it is; a number outside its range clamped to the
/// nearest bound (`0` where the range allows it and is nearer); a float between steps rounded to the
/// nearest step; a pair clamped per side; anything else `None` (the default).
fn normalize(ty: &SettingType, value: &Value) -> Option<Value> {
    if ty.accepts(value) {
        return Some(value.clone());
    }
    match ty {
        SettingType::Int {
            min, max, or_zero, ..
        } => {
            let n = value.as_integer()?;
            let clamped = n.clamp(*min, *max);
            Some(Value::Integer(
                if *or_zero && n.abs_diff(0) < n.abs_diff(clamped) {
                    0
                } else {
                    clamped
                },
            ))
        }
        SettingType::Float { min, max, step, .. } => {
            let n = value
                .as_float()
                .or_else(|| value.as_integer().map(|n| n as f64))?;
            if !n.is_finite() {
                return None;
            }
            let ticks = ((n.clamp(*min, *max) - min) / step).round();
            Some(Value::Float((min + ticks * step).clamp(*min, *max)))
        }
        SettingType::Pair { min, max, .. } => {
            let [a, b] = value.as_array()?.as_slice() else {
                return None;
            };
            let side = |value: &Value| Some(Value::Integer(value.as_integer()?.clamp(*min, *max)));
            Some(Value::Array(vec![side(a)?, side(b)?]))
        }
        _ => None,
    }
}

/// One video mode a monitor reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoMode {
    pub size: [u16; 2],
    /// Rounded to whole hertz.
    pub refresh_hz: u16,
}

/// One monitor as the platform reports it to the launcher.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub primary: bool,
    pub modes: Vec<VideoMode>,
}

/// What the platform and GPU report to the launcher, for the lists that depend on them (LCH-045).
/// The client validates every value again at start (SET-033).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeviceLists {
    pub monitors: Vec<Monitor>,
    /// The `video.msaa` values the GPU supports, `off` first; `None` when unknown.
    pub msaa: Option<Vec<String>>,
}

impl DeviceLists {
    /// `video.monitor`'s choices: `""` (the primary) and each named monitor, the primary first.
    fn monitor_names(&self) -> Option<Vec<Value>> {
        if self.monitors.is_empty() {
            return None;
        }
        let mut monitors: Vec<_> = self.monitors.iter().collect();
        monitors.sort_by_key(|monitor| !monitor.primary);
        let mut names = vec![Value::String(String::new())];
        for monitor in monitors {
            let name = Value::String(monitor.name.clone());
            if !monitor.name.is_empty() && monitor.name.len() <= 128 && !names.contains(&name) {
                names.push(name);
            }
        }
        Some(names)
    }

    /// The monitor `name` names, else the primary, else the first.
    fn monitor(&self, name: &str) -> Option<&Monitor> {
        self.monitors
            .iter()
            .find(|monitor| !name.is_empty() && monitor.name == name)
            .or_else(|| self.monitors.iter().find(|monitor| monitor.primary))
            .or_else(|| self.monitors.first())
    }

    fn resolutions(&self, monitor: &str) -> Option<Vec<Value>> {
        let monitor = self.monitor(monitor)?;
        let mut sizes: Vec<_> = monitor
            .modes
            .iter()
            .map(|mode| mode.size)
            .filter(|size| size.iter().all(|side| (640..=16384).contains(side)))
            .collect();
        sizes.sort_unstable();
        sizes.dedup();
        Some(sizes.into_iter().map(pair).collect())
    }

    fn refresh_rates(&self, monitor: &str, size: Option<[u16; 2]>) -> Option<Vec<Value>> {
        let monitor = self.monitor(monitor)?;
        let mut rates: Vec<_> = monitor
            .modes
            .iter()
            .filter(|mode| size.is_none_or(|size| mode.size == size))
            .map(|mode| mode.refresh_hz)
            .filter(|rate| (24..=1000).contains(rate))
            .collect();
        rates.sort_unstable();
        rates.dedup();
        Some(
            std::iter::once(0)
                .chain(rates)
                .map(|rate| Value::Integer(rate.into()))
                .collect(),
        )
    }
}

fn pair([width, height]: [u16; 2]) -> Value {
    Value::Array(vec![Value::Integer(width.into()), Value::Integer(height.into())])
}

fn as_pair(value: &Value) -> Option<[u16; 2]> {
    let [width, height] = value.as_array()?.as_slice() else {
        return None;
    };
    Some([
        u16::try_from(width.as_integer()?).ok()?,
        u16::try_from(height.as_integer()?).ok()?,
    ])
}

/// One row of LCH-045's section.
#[derive(Clone, Debug, PartialEq)]
pub struct GameSettingRow {
    pub key: String,
    pub ty: SettingType,
    /// The engine schema's default, which the control shows for an unset key beside "default",
    /// labelled as the engine's value: the package's profile may give another (KOP-141, Q-1957).
    pub schema_default: Option<Value>,
    pub stored: Stored,
    /// The device's choices for the device-dependent rows (LCH-045), with the stored value kept
    /// selectable; `None` for free entry within the schema's range.
    pub choices: Option<Vec<Value>>,
    /// A value being edited in the window, not yet committed. The model always sets `None`.
    pub edit: Option<Value>,
}

impl GameSettingRow {
    /// The value the widgets show: the edit, else what the client uses from the file, else the
    /// schema default.
    pub fn shown(&self) -> Option<&Value> {
        self.edit
            .as_ref()
            .or_else(|| self.stored.used())
            .or(self.schema_default.as_ref())
    }
}

/// LCH-045's rows for a file, with the device's lists.
pub fn rows(file: &GameSettings, device: Option<&DeviceLists>) -> Vec<GameSettingRow> {
    let used = |key: &str| {
        file.stored(key)
            .used()
            .cloned()
            .or_else(|| setting(key).and_then(|s| s.default.clone()))
    };
    let monitor = used("video.monitor")
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    let resolution = used("video.resolution").as_ref().and_then(as_pair);
    settings()
        .iter()
        .map(|setting| {
            let stored = file.stored(&setting.key);
            let choices = device.and_then(|device| match setting.key.as_str() {
                "video.monitor" => device.monitor_names(),
                "video.resolution" => device.resolutions(&monitor),
                "video.refresh_rate" => device.refresh_rates(&monitor, resolution),
                "video.msaa" => device
                    .msaa
                    .as_ref()
                    .map(|levels| levels.iter().map(|level| Value::String(level.clone())).collect()),
                _ => None,
            });
            let choices = choices.map(|mut choices: Vec<Value>| {
                if let Some(value) = stored.used()
                    && !choices.contains(value)
                {
                    choices.push(value.clone());
                }
                choices
            });
            GameSettingRow {
                key: setting.key.clone(),
                ty: setting.ty.clone(),
                schema_default: setting.default.clone(),
                stored,
                choices,
                edit: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lch_045_lists_the_realm_scope_video_effects_interface_and_audio_keys_of_the_schema() {
        let keys: Vec<_> = settings().iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys.len(), 31, "{keys:?}");
        assert_eq!(keys.first(), Some(&"video.background_fps"));
        assert!(keys.contains(&"ui.scale") && keys.contains(&"interface.cursor"));
        assert!(keys.contains(&"audio.mute_in_background"));
        assert!(
            !keys
                .iter()
                .any(|key| key.starts_with("input.") || *key == "interface.language")
        );
        let order: Vec<_> = keys.iter().map(|key| section(key)).collect();
        assert!(order.is_sorted(), "{keys:?}");
    }

    #[test]
    fn lch_045_numbers_clamp_and_round_as_set_032_reads_them_and_other_values_are_refused() {
        let int = |n| Value::Integer(n);
        let float = |n| Value::Float(n);
        let ty = |key| setting(key).map(|s| s.ty.clone()).unwrap();
        assert_eq!(accept(&ty("video.frame_cap"), &int(10)), Some(int(0)));
        assert_eq!(accept(&ty("video.frame_cap"), &int(20)), Some(int(30)));
        assert_eq!(accept(&ty("video.frame_cap"), &int(9000)), Some(int(500)));
        assert_eq!(accept(&ty("audio.effect_distance"), &int(3)), Some(int(20)));
        assert_eq!(accept(&ty("audio.master_volume"), &float(1.7)), Some(float(1.0)));
        assert_eq!(accept(&ty("video.brightness"), &float(0.71)), Some(float(0.7)));
        assert_eq!(accept(&ty("ui.scale"), &int(2)), Some(float(2.0)));
        assert_eq!(
            accept(&ty("ui.scale"), &Value::from("auto")),
            Some(Value::from("auto"))
        );
        assert_eq!(
            accept(&ty("video.resolution"), &pair([100, 20000])),
            Some(pair([640, 16384]))
        );
        assert_eq!(accept(&ty("video.msaa"), &Value::from("x8")), None);
        assert_eq!(accept(&ty("video.vsync"), &int(1)), None);
        assert_eq!(accept(&ty("video.monitor"), &Value::from("m".repeat(129))), None);
    }

    #[test]
    fn lch_045_a_change_replaces_the_file_atomically() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE_NAME);
        let old = "format = 1\naudio.music = false\n";
        fs::write(&path, old).unwrap();
        let mut staged = false;
        let file = GameSettings::change_with_staged_hook(
            &path,
            "video.shadows",
            Some(Value::Boolean(false)),
            || {
                // The new file is durable beside the old one, which is still whole (PLAT-032).
                assert_eq!(fs::read_to_string(&path).unwrap(), old);
                assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
                staged = true;
            },
        )
        .unwrap();
        assert!(staged);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "format = 1\naudio.music = false\nvideo.shadows = false\n"
        );
        assert_eq!(file, GameSettings::read(&path));
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    #[test]
    fn lch_045_an_invalid_file_reads_as_defaults_and_a_change_keeps_it_as_bad() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE_NAME);
        for (bytes, problem) in [
            (b"format = 2\naudio.music = false\n".to_vec(), FileProblem::Format),
            (b"format = 1\naudio.music = \n".to_vec(), FileProblem::Toml),
            (b"format = 1\n# \xff\n".to_vec(), FileProblem::Utf8),
            (vec![b'#'; MAX_FILE_BYTES + 1], FileProblem::TooLarge),
        ] {
            fs::write(&path, &bytes).unwrap();
            let file = GameSettings::read(&path);
            assert_eq!(file.problem(), Some(&problem));
            assert_eq!(file.stored("audio.music"), Stored::Default);
            // Reading leaves the file alone.
            assert_eq!(fs::read(&path).unwrap(), bytes);
            let file = GameSettings::change(&path, "audio.music", Some(Value::Boolean(true))).unwrap();
            assert_eq!(file.problem(), None);
            assert_eq!(fs::read(bad_path(&path)).unwrap(), bytes, "{problem}");
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                "format = 1\naudio.music = true\n"
            );
        }
        let missing = folder.path().join("missing").join(FILE_NAME);
        assert_eq!(GameSettings::read(&missing).problem(), None);
        GameSettings::change(&missing, "ui.scale", Some(Value::from("auto"))).unwrap();
        assert_eq!(
            fs::read_to_string(&missing).unwrap(),
            "format = 1\nui.scale = \"auto\"\n"
        );
        assert!(matches!(
            GameSettings::change(&missing, "input.invert_pitch", Some(Value::Boolean(true))),
            Err(ChangeError::UnknownKey(_))
        ));
    }

    #[test]
    fn lch_045_device_lists_offer_the_monitors_modes_and_msaa_levels() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE_NAME);
        fs::write(
            &path,
            "format = 1\nvideo.monitor = \"Side\"\nvideo.resolution = [1600, 900]\n",
        )
        .unwrap();
        let mode = |size, refresh_hz| VideoMode { size, refresh_hz };
        let device = DeviceLists {
            monitors: vec![
                Monitor {
                    name: "Side".into(),
                    primary: false,
                    modes: vec![
                        mode([1600, 900], 60),
                        mode([1600, 900], 75),
                        mode([1920, 1080], 144),
                    ],
                },
                Monitor {
                    name: "Main".into(),
                    primary: true,
                    modes: vec![mode([2560, 1440], 165), mode([320, 200], 70)],
                },
            ],
            msaa: Some(vec!["off".into(), "x4".into()]),
        };
        let rows = rows(&GameSettings::read(&path), Some(&device));
        let choices = |key: &str| {
            rows.iter()
                .find(|row| row.key == key)
                .and_then(|row| row.choices.clone())
                .unwrap()
        };
        let text = |s: &str| Value::String(s.into());
        let int = |n: i64| Value::Integer(n);
        assert_eq!(choices("video.monitor"), [text(""), text("Main"), text("Side")]);
        assert_eq!(
            choices("video.resolution"),
            [pair([1600, 900]), pair([1920, 1080])]
        );
        assert_eq!(choices("video.refresh_rate"), [int(0), int(60), int(75)]);
        assert_eq!(choices("video.msaa"), [text("off"), text("x4")]);
        assert!(
            rows.iter()
                .find(|row| row.key == "video.vsync")
                .unwrap()
                .choices
                .is_none()
        );

        // Without a stored monitor the primary's modes are offered; with no device, free entry.
        fs::write(&path, "format = 1\n").unwrap();
        let rows_primary = super::rows(&GameSettings::read(&path), Some(&device));
        let resolution = rows_primary
            .iter()
            .find(|row| row.key == "video.resolution")
            .unwrap();
        assert_eq!(
            resolution.choices.as_deref(),
            Some([pair([2560, 1440])].as_slice())
        );
        assert!(
            super::rows(&GameSettings::read(&path), None)
                .iter()
                .all(|row| row.choices.is_none())
        );
    }
}
