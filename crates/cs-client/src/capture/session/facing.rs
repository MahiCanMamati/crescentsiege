//! Q-1993 (REF-030): the start's `[[npc_facing]]` entries, the measured facings of the NPCs whose facing the
//! recording's client drew at random. The replay's server gives each matching spawn that heading in place of its own
//! draw, through the copy of the release that holds a start's `[server]` values (Q-1905): the start zone's server file
//! there has the matching spawn rows' `heading` set.

use cs_engine::assets::Result;
use cs_formats::zone_server::{Spawn, SpawnArea, SpawnHeading, ZoneServer};
use cs_server::content::ContentBundle;

use super::start::Start;

/// The horizontal distance, in metres, within which an entry's `at` names a spawn row's fixed position.
const MATCH_METRES: f32 = 0.5;

/// The spawn rows of the start zone's server file that the start's `[[npc_facing]]` entries face.
pub(super) struct Facings {
    /// The zone's ID.
    pub zone: u16,
    /// The zone's server file (`.cszsrv`) asset ID.
    pub asset: String,
    /// Each faced row: its index in the file's `spawn` list and its heading in CS radians, in [0, 2π).
    pub rows: Vec<(usize, f32)>,
    /// A setup note per entry.
    pub notes: Vec<String>,
}

/// Q-1993: the x/z point a spawn row always places its NPC at: its `position`, or an `area` with no extent (a rect
/// whose corners coincide, or a circle of radius 0), the way converted server data writes a fixed spawn. `None` for a
/// spawn placed anywhere in an area.
fn fixed_point(spawn: &Spawn) -> Option<[f32; 2]> {
    if let Some([x, _, z]) = spawn.position {
        return Some([x, z]);
    }
    match spawn.area? {
        SpawnArea::Rect {
            rect: [x1, z1, x2, z2],
        } if x1 == x2 && z1 == z2 => Some([x1, z1]),
        SpawnArea::Circle { circle: [x, z, 0.0] } => Some([x, z]),
        _ => None,
    }
}

/// Q-1993: matches each `[[npc_facing]]` entry of `start` to the spawn row of the start zone (`character.zone`) whose
/// `template` is the entry's and whose fixed point (`fixed_point`) is within 0.5 m of its `at` (x and z). An entry that matches no
/// such row, or more than one, or a row another entry already faces, is a setup error naming the entry. A row whose
/// heading the release fixes is faced too, and its note gives the release's heading: the recording's client turned it
/// at random as it did the others. `None` when the start has no entries.
pub(super) fn npc_facings(content: &ContentBundle, start: &Start) -> Result<Option<Facings>> {
    if start.npc_facing.is_empty() {
        return Ok(None);
    }
    let zone = super::server::zone_id(content, &start.character.zone)?;
    let hosted = content
        .hosted_zones
        .get(&zone)
        .ok_or_else(|| format!("session.start.npc_facing: the replay zone {zone} is not hosted (Q-1993)"))?;
    let mut rows: Vec<(usize, f32)> = Vec::new();
    let mut notes = Vec::new();
    for (index, facing) in start.npc_facing.iter().enumerate() {
        let [x, z] = facing.at;
        let entry = format!(
            "session.start.npc_facing entry {} (template {} at [{x}, {z}])",
            index + 1,
            facing.template
        );
        let matching: Vec<usize> = hosted
            .data
            .spawns
            .iter()
            .enumerate()
            .filter(|(_, spawn)| {
                spawn.template == facing.template
                    && fixed_point(spawn).is_some_and(|[px, pz]| (px - x).hypot(pz - z) <= MATCH_METRES)
            })
            .map(|(row, _)| row)
            .collect();
        let row = match matching[..] {
            [row] => row,
            [] => {
                return Err(format!(
                    "{entry}: zone {zone} has no spawn of template {} with a fixed position within {MATCH_METRES} m \
                     of it (Q-1993)",
                    facing.template
                )
                .into());
            }
            _ => {
                return Err(format!(
                    "{entry}: {} spawns of zone {zone} (rows {}) have template {} and a fixed position within \
                     {MATCH_METRES} m of it; an entry must name one (Q-1993)",
                    matching.len(),
                    matching
                        .iter()
                        .map(|row| (row + 1).to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                    facing.template
                )
                .into());
            }
        };
        if rows.iter().any(|&(faced, _)| faced == row) {
            return Err(format!(
                "{entry}: zone {zone}'s spawn row {} is faced by an earlier entry (Q-1993)",
                row + 1
            )
            .into());
        }
        let heading = facing.radians();
        let was = match hosted.data.spawns.get(row).map(|spawn| spawn.heading) {
            Some(SpawnHeading::Radians(fixed)) => format!("the release's heading {fixed}"),
            _ => "its random draw".to_owned(),
        };
        notes.push(format!(
            "{entry}: zone {zone}'s spawn row {} faces {heading} rad in place of {was} (Q-1993)",
            row + 1
        ));
        rows.push((row, heading));
    }
    Ok(Some(Facings {
        zone,
        asset: hosted.asset_id.as_str().to_owned(),
        rows,
        notes,
    }))
}

/// Q-1993: the zone server file `bytes` with the `heading` of each spawn row in `rows` set to its radians. The file is
/// TOML (ZON-101): it is read as a table and written again, and the rewritten file must read back as the release's
/// file but for those headings.
pub(super) fn face_spawns(bytes: &[u8], rows: &[(usize, f32)]) -> Result<Vec<u8>> {
    let mut doc: toml::Table = toml::from_slice(bytes)?;
    let spawns = doc
        .get_mut("spawn")
        .and_then(toml::Value::as_array_mut)
        .ok_or("session.start.npc_facing: the zone server file has no spawn list (Q-1993)")?;
    for &(row, heading) in rows {
        spawns
            .get_mut(row)
            .and_then(toml::Value::as_table_mut)
            .ok_or_else(|| {
                format!(
                    "session.start.npc_facing: the zone server file has no spawn row {}",
                    row + 1
                )
            })?
            .insert("heading".into(), toml::Value::Float(f64::from(heading)));
    }
    let text = toml::to_string(&doc)?;
    let mut expected = ZoneServer::from_slice(bytes)?;
    for &(row, heading) in rows {
        if let Some(spawn) = expected.spawns.get_mut(row) {
            spawn.heading = SpawnHeading::Radians(heading);
        }
    }
    if ZoneServer::from_slice(text.as_bytes())? != expected {
        return Err(
            "session.start.npc_facing: the rewritten zone server file does not read back as the release's \
                    with the given headings (Q-1993)"
                .into(),
        );
    }
    Ok(text.into_bytes())
}

/// Q-1993: the server loaded from the copy has each faced spawn row at its given heading.
pub(super) fn check(loaded: &ContentBundle, facings: &Facings) -> Result<()> {
    let spawns = &loaded
        .hosted_zones
        .get(&facings.zone)
        .ok_or("session.start.npc_facing: the replay's copy does not host the start zone (Q-1993)")?
        .data
        .spawns;
    for &(row, heading) in &facings.rows {
        let found = spawns.get(row).map(|spawn| spawn.heading);
        if found != Some(SpawnHeading::Radians(heading)) {
            return Err(format!(
                "session.start.npc_facing: the replay's zone {} gives spawn row {} the heading {found:?}, not {heading} \
                 (Q-1993)",
                facings.zone,
                row + 1
            )
            .into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZONE: &str = "format = 1\nstart = { position = [7.0, 0.25, 7.0], heading = 0.0 }\n\
        [[spawn]]\ntemplate = 1\nposition = [20.0, 0.0, 12.0]\nmove = 'stand'\nrespawn_mode = 'never'\n\
        [[spawn]]\ntemplate = 2\narea = { rect = [0.0, 0.0, 4.0, 4.0] }\ncount = 3\nheading = 1.5\n";

    /// Q-1993: the rewritten file holds the given heading on the named row and reads back as the release's otherwise.
    #[test]
    fn q1993_face_spawns_sets_only_the_named_rows_heading() {
        let bytes = face_spawns(ZONE.as_bytes(), &[(0, 2.25)]).unwrap();
        let before = ZoneServer::from_slice(ZONE.as_bytes()).unwrap();
        let after = ZoneServer::from_slice(&bytes).unwrap();
        assert_eq!(before.spawns[0].heading, SpawnHeading::Random);
        assert_eq!(after.spawns[0].heading, SpawnHeading::Radians(2.25));
        assert_eq!(after.spawns[1], before.spawns[1]);
        let mut expected = before;
        expected.spawns[0].heading = SpawnHeading::Radians(2.25);
        assert_eq!(after, expected);
        // A row the file does not have is refused.
        let error = face_spawns(ZONE.as_bytes(), &[(2, 1.0)]).unwrap_err().to_string();
        assert!(error.contains("no spawn row 3"), "{error}");
    }
}
