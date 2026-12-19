//! Q-1993 (REF-030): the start's `[[npc_facing]]` entries, the measured facings of the NPCs whose facing the
//! recording's client drew at random. Q-2032: an entry names a start placement's NPC, else a spawn row
//! ([`named_npc`], shared with `[[npc_pose]]`). The replay's server gives each matching spawn that heading in place of
//! its own draw, through the copy of the release that holds a start's `[server]` values (Q-1905): the start zone's
//! server file there has the matching spawn rows' `heading` set. A faced placement's NPC is spawned at that heading.

use std::collections::BTreeMap;

use cs_engine::assets::Result;
use cs_formats::zone_server::{Spawn, SpawnArea, SpawnHeading, ZoneServer};
use cs_server::content::ContentBundle;
use cs_world::terrain::Terrain;

use super::{
    setup::{Placement, PlacementKind},
    start::Start,
};

/// The horizontal distance, in metres, within which an entry's `at` names a spawn row's fixed position or a
/// placement's place.
pub(super) const MATCH_METRES: f32 = 0.5;

/// What the start's `[[npc_facing]]` entries face: spawn rows of the start zone's server file, and placements.
pub(super) struct Facings {
    /// The zone's ID.
    pub zone: u16,
    /// The zone's server file (`.cszsrv`) asset ID.
    pub asset: String,
    /// Each faced row: its index in the file's `spawn` list and its heading in CS radians, in [0, 2π).
    pub rows: Vec<(usize, f32)>,
    /// Q-2032: each faced placement's heading in CS radians, in [0, 2π), by placement ID.
    pub placements: BTreeMap<String, f32>,
    /// A setup note per entry.
    pub notes: Vec<String>,
}

/// Q-2032: the NPC an `[[npc_facing]]` or `[[npc_pose]]` entry names.
pub(super) enum Named<'a> {
    /// A start placement of kind `npc` with a position, and its place [x, z].
    Placement(&'a Placement, [f32; 2]),
    /// A spawn row of the start zone, by its index, and its fixed point [x, z].
    Row(usize, [f32; 2]),
}

impl Named<'_> {
    /// The NPC's place [x, z].
    pub fn point(&self) -> [f32; 2] {
        match *self {
            Self::Placement(_, point) | Self::Row(_, point) => point,
        }
    }

    /// The NPC in notes and errors.
    pub fn describe(&self, zone: u16) -> String {
        match self {
            Self::Placement(placement, _) => format!("the placement {:?}", placement.id),
            Self::Row(row, _) => format!("zone {zone}'s spawn row {}", row + 1),
        }
    }

    /// Whether `self` and `other` name the same NPC.
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Placement(a, _), Self::Placement(b, _)) => a.id == b.id,
            (Self::Row(a, _), Self::Row(b, _)) => a == b,
            _ => false,
        }
    }
}

/// Q-2032: the placements of `start` that place a new NPC of kind `npc`, each with the place [x, z] the replay puts it
/// at on `terrain` (the start zone's) from the start's character, as it seeds it. A placement with no position binds
/// to the zone's own spawn of its template (Q-1731), which its spawn row names; one off the terrain stands nowhere.
pub(super) fn placed_npcs<'a>(start: &'a Start, terrain: Option<&Terrain>) -> Vec<(&'a Placement, [f32; 2])> {
    let origin = start.character.position;
    let heading = super::start::clockwise_radians(start.character.heading);
    start
        .placements
        .iter()
        .filter(|placement| placement.kind == PlacementKind::Npc && placement.has_position())
        .filter_map(|placement| {
            let ([x, _, z], _) = super::server::placed_at(placement, terrain?, origin, heading)?;
            Some((placement, [x, z]))
        })
        .collect()
}

/// Q-2032: whether a start's `[[npc_facing]]` or `[[npc_pose]]` entries may name a placed NPC ([`placed_npcs`]), so
/// that the setup needs the start zone's terrain to place them.
pub(super) fn names_placements(start: &Start) -> bool {
    (!start.npc_facing.is_empty() || !start.npc_pose.is_empty())
        && start
            .placements
            .iter()
            .any(|placement| placement.kind == PlacementKind::Npc && placement.has_position())
}

/// Q-2032 (Q-1993, Q-2029): the NPC an entry (`entry`) of template `template` at `at` names: the placed NPC of
/// `placed` ([`placed_npcs`]) of that template within 0.5 m of `at`, else the spawn row of the zone `zone`'s `spawns`
/// whose fixed point is ([`spawn_row`]). Two placements, a placement and a spawn row, or neither, is a setup error
/// naming the entry and citing `question`.
pub(super) fn named_npc<'a>(
    placed: &[(&'a Placement, [f32; 2])],
    (spawns, zone): (&[Spawn], u16),
    template: u32,
    at: [f32; 2],
    entry: &str,
    question: &str,
) -> Result<Named<'a>> {
    let [x, z] = at;
    let near: Vec<_> = placed
        .iter()
        .filter(|(placement, [px, pz])| {
            placement.template == Some(template) && (px - x).hypot(pz - z) <= MATCH_METRES
        })
        .collect();
    match near[..] {
        [] => {
            let row = spawn_row(spawns, zone, template, at, entry, question)?;
            let point = spawns
                .get(row)
                .and_then(fixed_point)
                .ok_or_else(|| format!("{entry}: zone {zone}'s spawn row {} has no fixed point", row + 1))?;
            Ok(Named::Row(row, point))
        }
        [&(placement, point)] => {
            let rows = spawn_rows(spawns, template, at);
            if rows.is_empty() {
                return Ok(Named::Placement(placement, point));
            }
            Err(format!(
                "{entry}: the placement {:?} and zone {zone}'s spawn row{} {} have template {template} within \
                 {MATCH_METRES} m of it; an entry must name one ({question})",
                placement.id,
                if rows.len() == 1 { "" } else { "s" },
                rows.iter()
                    .map(|row| (row + 1).to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            )
            .into())
        }
        _ => Err(format!(
            "{entry}: {} placements ({}) of template {template} stand within {MATCH_METRES} m of it; an entry must \
             name one ({question})",
            near.len(),
            near.iter()
                .map(|(placement, _)| format!("{:?}", placement.id))
                .collect::<Vec<_>>()
                .join(", "),
        )
        .into()),
    }
}

/// Q-1993: the x/z point a spawn row always places its NPC at: its `position`, or an `area` with no extent (a rect
/// whose corners coincide, or a circle of radius 0), the way converted server data writes a fixed spawn. `None` for a
/// spawn placed anywhere in an area.
pub(super) fn fixed_point(spawn: &Spawn) -> Option<[f32; 2]> {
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

/// Q-1993, Q-2029: the rows of `spawns` whose `template` is `template` and whose fixed point (`fixed_point`) is within
/// 0.5 m of `at` (x and z), in row order.
pub(super) fn spawn_rows(spawns: &[Spawn], template: u32, [x, z]: [f32; 2]) -> Vec<usize> {
    spawns
        .iter()
        .enumerate()
        .filter(|(_, spawn)| {
            spawn.template == template
                && fixed_point(spawn).is_some_and(|[px, pz]| (px - x).hypot(pz - z) <= MATCH_METRES)
        })
        .map(|(row, _)| row)
        .collect()
}

/// Q-1993, Q-2029: the row of the zone `zone`'s `spawns` whose `template` is `template` and whose fixed point
/// (`fixed_point`) is within 0.5 m of `at` (x and z) ([`spawn_rows`]). None such, or more than one, is a setup error
/// naming the entry (`entry`) and citing `question`.
pub(super) fn spawn_row(
    spawns: &[Spawn],
    zone: u16,
    template: u32,
    at: [f32; 2],
    entry: &str,
    question: &str,
) -> Result<usize> {
    let matching = spawn_rows(spawns, template, at);
    match matching[..] {
        [row] => Ok(row),
        [] => Err(format!(
            "{entry}: zone {zone} has no spawn of template {template} with a fixed position within {MATCH_METRES} m \
             of it ({question})"
        )
        .into()),
        _ => Err(format!(
            "{entry}: {} spawns of zone {zone} (rows {}) have template {template} and a fixed position within \
             {MATCH_METRES} m of it; an entry must name one ({question})",
            matching.len(),
            matching
                .iter()
                .map(|row| (row + 1).to_string())
                .collect::<Vec<_>>()
                .join(", "),
        )
        .into()),
    }
}

/// Q-1993: matches each `[[npc_facing]]` entry of `start` to the NPC its `at` names ([`named_npc`], Q-2032): a start
/// placement's NPC placed within 0.5 m of it on `terrain` (the start zone's, where the start places NPCs), else the
/// spawn row of the start zone (`character.zone`) whose `template` is the entry's and whose fixed point
/// (`fixed_point`) is within 0.5 m of its `at` (x and z). An entry that matches no such NPC, or more than one, or one
/// another entry already faces, is a setup error naming the entry. A row whose heading the release fixes is faced
/// too, and its note gives the release's heading: the recording's client turned it at random as it did the others; a
/// faced placement is faced in place of the heading it gives or takes from the character. `None` when the start has
/// no entries.
pub(super) fn npc_facings(
    content: &ContentBundle,
    start: &Start,
    terrain: Option<&Terrain>,
) -> Result<Option<Facings>> {
    if start.npc_facing.is_empty() {
        return Ok(None);
    }
    let zone = super::server::zone_id(content, &start.character.zone)?;
    let hosted = content
        .hosted_zones
        .get(&zone)
        .ok_or_else(|| format!("session.start.npc_facing: the replay zone {zone} is not hosted (Q-1993)"))?;
    let placed = placed_npcs(start, terrain);
    let mut faced: Vec<Named<'_>> = Vec::new();
    let mut rows: Vec<(usize, f32)> = Vec::new();
    let mut placements = BTreeMap::new();
    let mut notes = Vec::new();
    for (index, facing) in start.npc_facing.iter().enumerate() {
        let [x, z] = facing.at;
        let entry = format!(
            "session.start.npc_facing entry {} (template {} at [{x}, {z}])",
            index + 1,
            facing.template
        );
        let named = named_npc(
            &placed,
            (&hosted.data.spawns, zone),
            facing.template,
            facing.at,
            &entry,
            "Q-1993",
        )?;
        let what = named.describe(zone);
        if faced.iter().any(|earlier| earlier.same(&named)) {
            return Err(format!("{entry}: {what} is faced by an earlier entry (Q-1993)").into());
        }
        let heading = facing.radians();
        let was = match &named {
            Named::Row(row, _) => match hosted.data.spawns.get(*row).map(|spawn| spawn.heading) {
                Some(SpawnHeading::Radians(fixed)) => format!("the release's heading {fixed}"),
                _ => "its random draw".to_owned(),
            },
            Named::Placement(placement, _) => match placement.heading {
                Some(degrees) => format!("its heading {degrees}°"),
                None => "the character's heading".to_owned(),
            },
        };
        let question = match &named {
            Named::Row(row, _) => {
                rows.push((*row, heading));
                "Q-1993"
            }
            Named::Placement(placement, _) => {
                placements.insert(placement.id.clone(), heading);
                "Q-1993, Q-2032"
            }
        };
        notes.push(format!(
            "{entry}: {what} faces {heading} rad in place of {was} ({question})"
        ));
        faced.push(named);
    }
    Ok(Some(Facings {
        zone,
        asset: hosted.asset_id.as_str().to_owned(),
        rows,
        placements,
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
