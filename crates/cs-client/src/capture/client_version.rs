//! REF-004 (Q-1960): the client version a capture recorded, the one a release was converted from, and whether the
//! runner compares the two.

use std::fmt;
use std::path::{Component, Path};

use cs_engine::capture::model::DEFAULT_CLIENT;
use cs_formats::table::{Table, Value};
use cs_profile::ProfileSource;
use serde::Deserialize;

/// The client a release was converted from, and where that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReleaseClient {
    pub value: String,
    pub from: String,
}

/// The client a release was converted from: its client table's, else [`DEFAULT_CLIENT`].
pub(crate) fn release_client(source: &impl ProfileSource) -> ReleaseClient {
    table_client(source).unwrap_or_else(|| ReleaseClient {
        value: DEFAULT_CLIENT.into(),
        from: "no client table".into(),
    })
}

/// The first non-empty `client_version` of a profile `<namespace>/client` table (CONV-062: written only for a client
/// other than the default).
pub(crate) fn table_client(source: &impl ProfileSource) -> Option<ReleaseClient> {
    let tables = source.list("tables/").unwrap_or_default();
    for id in tables.iter().filter(|id| id.ends_with("/client.cstbl")) {
        let version = source
            .read(id, cs_profile::MAX_FILE_BYTES)
            .ok()
            .and_then(|bytes| Table::from_bytes(&bytes).ok())
            .and_then(|table| {
                table.rows().find_map(|row| match row.get("client_version")? {
                    Value::Str(value) if !value.is_empty() => Some(value.to_owned()),
                    _ => None,
                })
            });
        if let Some(value) = version {
            return Some(ReleaseClient {
                value,
                from: format!("{id} client_version"),
            });
        }
    }
    None
}

/// The version folder a capture lives under: the first component of its path relative to the reference root when it
/// is `v` followed by digits (`v1298/hud/status-1024`).
pub(crate) fn version_folder(relative: &Path) -> Option<&str> {
    match relative.components().next()? {
        Component::Normal(name) => {
            let name = name.to_str()?;
            let digits = name.strip_prefix('v')?;
            (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then_some(name)
        }
        _ => None,
    }
}

/// The path inside the version folder, which has the reference root's own layout; other paths are unchanged.
pub(crate) fn within_version(relative: &Path) -> &Path {
    match version_folder(relative) {
        Some(folder) => relative.strip_prefix(folder).unwrap_or(relative),
        None => relative,
    }
}

/// The capture's client: its `client` field, else its version folder's, else [`DEFAULT_CLIENT`].
pub(crate) fn capture_client(field: Option<&str>, relative: &Path) -> String {
    field
        .map(str::to_owned)
        .or_else(|| version_folder(relative).map(|folder| format!("client-{}", &folder[1..])))
        .unwrap_or_else(|| DEFAULT_CLIENT.into())
}

/// Whether a capture's client and a release's client are the same version: their trailing version numbers
/// (`client-1298` and a package's `…1298`), or the whole values when either has none.
pub(crate) fn same_client(capture: &str, release: &str) -> bool {
    match (number(capture), number(release)) {
        (Some(capture), Some(release)) => capture == release,
        _ => capture == release,
    }
}

fn number(value: &str) -> Option<&str> {
    let start = value
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map_or(0, |index| index + 1);
    let number = value[start..].trim_matches('.');
    number.bytes().any(|byte| byte.is_ascii_digit()).then_some(number)
}

/// Reads only the `client` field of a `capture.toml`; a file that cannot be read or parsed gives none, and the
/// capture's own reader reports it.
pub(crate) fn client_field(file: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Field {
        client: Option<String>,
    }
    let text = std::fs::read_to_string(file).ok()?;
    toml::from_str::<Field>(&text).ok()?.client
}

/// A capture of another client than the release's; the runner skips it (REF-004).
#[derive(Debug)]
pub(crate) struct OtherClient {
    pub capture: String,
    pub release: ReleaseClient,
}

impl fmt::Display for OtherClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "other client: the capture is {}, the release {} ({})",
            self.capture, self.release.value, self.release.from
        )
    }
}

impl std::error::Error for OtherClient {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_004_versions_match_by_number() {
        assert!(same_client("client-1534", DEFAULT_CLIENT));
        assert!(same_client("client-1298", "pkg1298"));
        assert!(!same_client("client-1534", "pkg1298"));
        assert!(!same_client("client-1298", DEFAULT_CLIENT));
        assert!(same_client("client-1.298", "v1.298"));
        assert!(same_client("custom", "custom"));
        assert!(!same_client("custom", "client-1534"));
    }

    #[test]
    fn ref_004_version_folders_carry_their_client() {
        let nested = Path::new("v1298/hud/status-1024/capture.toml");
        assert_eq!(version_folder(nested), Some("v1298"));
        assert_eq!(within_version(nested), Path::new("hud/status-1024/capture.toml"));
        assert_eq!(capture_client(None, nested), "client-1298");
        assert_eq!(capture_client(Some("client-1264"), nested), "client-1264");

        let top = Path::new("hud/status-1024/capture.toml");
        assert_eq!(version_folder(top), None);
        assert_eq!(within_version(top), top);
        assert_eq!(capture_client(None, top), DEFAULT_CLIENT);
        for name in ["viewer", "v", "vx12", "version"] {
            assert_eq!(
                version_folder(Path::new(name).join("a").as_path()),
                None,
                "{name}"
            );
        }
    }
}
