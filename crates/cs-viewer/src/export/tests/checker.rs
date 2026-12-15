//! A structural check of an exported glb: the rules the Khronos glTF validator reports as errors for the content the
//! exporter writes (it is not installed here). Every problem found is listed in one panic message.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::super::glb::{BIN_CHUNK, JSON_CHUNK, MAGIC};

const FLOAT: u64 = 5126;
const UNSIGNED_BYTE: u64 = 5121;
const UNSIGNED_SHORT: u64 = 5123;
const UNSIGNED_INT: u64 = 5125;
const ARRAY_BUFFER: u64 = 34962;
const ELEMENT_ARRAY_BUFFER: u64 = 34963;

/// A parsed glb.
#[derive(Debug)]
pub(crate) struct Gltf {
    pub json: Value,
    pub bin: Vec<u8>,
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn components(kind: &str) -> Option<usize> {
    Some(match kind {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT2" => 4,
        "MAT3" => 9,
        "MAT4" => 16,
        _ => return None,
    })
}

fn component_size(component: u64) -> Option<usize> {
    Some(match component {
        5120 | UNSIGNED_BYTE => 1,
        5122 | UNSIGNED_SHORT => 2,
        UNSIGNED_INT | FLOAT => 4,
        _ => return None,
    })
}

fn index(value: &Value) -> Option<usize> {
    value.as_u64().and_then(|value| usize::try_from(value).ok())
}

fn list<'a>(json: &'a Value, key: &str) -> &'a [Value] {
    json.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Every extension name used on any object of the document.
fn extensions_in(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if key == "extensions"
                    && let Value::Object(extensions) = value
                {
                    found.extend(extensions.keys().cloned());
                }
                if key != "extras" {
                    extensions_in(value, found);
                }
            }
        }
        Value::Array(values) => values.iter().for_each(|value| extensions_in(value, found)),
        _ => {}
    }
}

impl Gltf {
    /// Parses `bytes` and checks it, panicking with every problem found.
    pub fn check(bytes: &[u8]) -> Self {
        let mut problems = Vec::new();
        let gltf = Self::parse(bytes, &mut problems);
        if let Some(gltf) = &gltf {
            gltf.check_document(&mut problems);
        }
        assert!(
            problems.is_empty(),
            "the glb has problems:\n{}",
            problems.join("\n")
        );
        gltf.expect("the glb did not parse")
    }

    fn parse(bytes: &[u8], problems: &mut Vec<String>) -> Option<Self> {
        let header = |at| u32_at(bytes, at);
        if header(0) != Some(MAGIC) || header(4) != Some(2) {
            problems.push("the header is not glTF version 2".to_owned());
            return None;
        }
        if header(8).map(|length| length as usize) != Some(bytes.len()) {
            problems.push(format!(
                "the header length {:?} is not the file's {}",
                header(8),
                bytes.len()
            ));
        }
        let json_length = header(12)? as usize;
        if header(16) != Some(JSON_CHUNK) {
            problems.push("the first chunk is not JSON".to_owned());
        }
        if !json_length.is_multiple_of(4) {
            problems.push(format!(
                "the JSON chunk length {json_length} is not a multiple of 4"
            ));
        }
        let json_bytes = bytes.get(20..20 + json_length)?;
        let json: Value = match serde_json::from_slice(json_bytes) {
            Ok(json) => json,
            Err(error) => {
                problems.push(format!("the JSON chunk does not parse: {error}"));
                return None;
            }
        };
        let mut at = 20 + json_length;
        let mut bin = Vec::new();
        if at < bytes.len() {
            let length = header(at)? as usize;
            if header(at + 4) != Some(BIN_CHUNK) {
                problems.push("the second chunk is not BIN".to_owned());
            }
            if !length.is_multiple_of(4) || !at.is_multiple_of(4) {
                problems.push(format!(
                    "the BIN chunk at {at} of length {length} is not 4-byte aligned"
                ));
            }
            bin = bytes.get(at + 8..at + 8 + length)?.to_vec();
            at += 8 + length;
        }
        if at != bytes.len() {
            problems.push(format!("{} bytes follow the last chunk", bytes.len() - at));
        }
        Some(Self { json, bin })
    }

    /// The bytes of accessor `accessor`'s elements, each `size` bytes, and its element count.
    fn elements(&self, accessor: usize) -> Option<(Vec<&[u8]>, &Value)> {
        let accessor = list(&self.json, "accessors").get(accessor)?;
        let view = list(&self.json, "bufferViews").get(index(accessor.get("bufferView")?)?)?;
        let comps = components(accessor.get("type")?.as_str()?)?;
        let size = comps * component_size(accessor.get("componentType")?.as_u64()?)?;
        let stride = view.get("byteStride").and_then(index).unwrap_or(size);
        let start = view.get("byteOffset").and_then(index).unwrap_or(0)
            + accessor.get("byteOffset").and_then(index).unwrap_or(0);
        let count = index(accessor.get("count")?)?;
        let elements = (0..count)
            .map(|element| {
                self.bin
                    .get(start + element * stride..start + element * stride + size)
            })
            .collect::<Option<Vec<_>>>()?;
        Some((elements, accessor))
    }

    /// Accessor `accessor`'s components as numbers, element by element.
    pub fn read(&self, accessor: usize) -> Vec<Vec<f64>> {
        let Some((elements, info)) = self.elements(accessor) else {
            return Vec::new();
        };
        let component = info.get("componentType").and_then(Value::as_u64).unwrap_or(0);
        let size = component_size(component).unwrap_or(4);
        elements
            .iter()
            .map(|element| {
                element
                    .chunks_exact(size)
                    .map(|bytes| match component {
                        FLOAT => f64::from(f32::from_le_bytes(bytes.try_into().unwrap_or_default())),
                        UNSIGNED_BYTE => f64::from(bytes[0]),
                        UNSIGNED_SHORT => f64::from(u16::from_le_bytes(bytes.try_into().unwrap_or_default())),
                        _ => f64::from(u32::from_le_bytes(bytes.try_into().unwrap_or_default())),
                    })
                    .collect()
            })
            .collect()
    }

    /// The parent of each node that has one.
    pub fn parents(&self) -> BTreeMap<usize, usize> {
        let mut parents = BTreeMap::new();
        for (node, value) in list(&self.json, "nodes").iter().enumerate() {
            for child in list(value, "children").iter().filter_map(index) {
                parents.insert(child, node);
            }
        }
        parents
    }

    fn check_document(&self, problems: &mut Vec<String>) {
        let json = &self.json;
        let mut problem = |text: String| problems.push(text);
        if json.pointer("/asset/version") != Some(&Value::from("2.0")) {
            problem("asset.version is not 2.0".to_owned());
        }
        if json.get("extensionsRequired").is_some() {
            problem(
                "extensionsRequired is present: a reader without the extensions would refuse the file"
                    .to_owned(),
            );
        }
        for key in [
            "nodes",
            "meshes",
            "materials",
            "textures",
            "images",
            "samplers",
            "skins",
            "animations",
            "accessors",
            "bufferViews",
            "buffers",
        ] {
            if json
                .get(key)
                .is_some_and(|value| value.as_array().is_none_or(Vec::is_empty))
            {
                problem(format!("{key} is present but empty"));
            }
        }
        // Extensions: every one used is listed, and every one listed is used.
        let mut found = BTreeSet::new();
        extensions_in(json, &mut found);
        let listed: BTreeSet<String> = list(json, "extensionsUsed")
            .iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect();
        if found != listed {
            problem(format!(
                "extensionsUsed {listed:?} is not the extensions used {found:?}"
            ));
        }

        // Buffers and views.
        let buffers = list(json, "buffers");
        let buffer_length = buffers
            .first()
            .and_then(|buffer| buffer.get("byteLength"))
            .and_then(index);
        if buffers.len() > 1 || buffers.first().is_some_and(|buffer| buffer.get("uri").is_some()) {
            problem("a glb has one buffer, the BIN chunk".to_owned());
        }
        match buffer_length {
            Some(length) if length > self.bin.len() || self.bin.len() - length >= 4 => {
                problem(format!(
                    "buffer 0 is {length} bytes, the BIN chunk {}",
                    self.bin.len()
                ));
            }
            None if !self.bin.is_empty() => problem("the BIN chunk has no buffer".to_owned()),
            _ => {}
        }
        let views = list(json, "bufferViews");
        for (number, view) in views.iter().enumerate() {
            let offset = view.get("byteOffset").and_then(index).unwrap_or(0);
            let length = view.get("byteLength").and_then(index).unwrap_or(0);
            if view.get("buffer").and_then(index) != Some(0) {
                problem(format!("bufferView {number} is not on buffer 0"));
            }
            if length == 0 || offset + length > buffer_length.unwrap_or(0) {
                problem(format!(
                    "bufferView {number} ({offset}+{length}) is outside the buffer"
                ));
            }
            if !offset.is_multiple_of(4) {
                problem(format!("bufferView {number} starts at {offset}, not on 4 bytes"));
            }
            if let Some(stride) = view.get("byteStride").and_then(index)
                && (!(4..=252).contains(&stride) || !stride.is_multiple_of(4))
            {
                problem(format!("bufferView {number} has byteStride {stride}"));
            }
        }

        // Accessors.
        let accessors = list(json, "accessors");
        for (number, accessor) in accessors.iter().enumerate() {
            let component = accessor.get("componentType").and_then(Value::as_u64).unwrap_or(0);
            let kind = accessor.get("type").and_then(Value::as_str).unwrap_or("");
            let (Some(size), Some(comps)) = (component_size(component), components(kind)) else {
                problem(format!(
                    "accessor {number} has componentType {component} and type {kind}"
                ));
                continue;
            };
            let count = accessor.get("count").and_then(index).unwrap_or(0);
            if count == 0 {
                problem(format!("accessor {number} has count 0"));
            }
            let Some(view) = accessor
                .get("bufferView")
                .and_then(index)
                .and_then(|view| views.get(view))
            else {
                problem(format!("accessor {number} has no valid bufferView"));
                continue;
            };
            let element = size * comps;
            let stride = view.get("byteStride").and_then(index).unwrap_or(element);
            let offset = accessor.get("byteOffset").and_then(index).unwrap_or(0);
            let view_offset = view.get("byteOffset").and_then(index).unwrap_or(0);
            let view_length = view.get("byteLength").and_then(index).unwrap_or(0);
            if stride < element {
                problem(format!(
                    "accessor {number}'s stride {stride} is below its element size {element}"
                ));
            }
            if count > 0 && offset + stride * (count - 1) + element > view_length {
                problem(format!(
                    "accessor {number} ({count} × {element} bytes) does not fit its bufferView"
                ));
            }
            if (view_offset + offset) % size != 0 {
                problem(format!("accessor {number} is not aligned to its component size"));
            }
            let values = self.read(number);
            if values.len() != count {
                problem(format!("accessor {number}'s data could not be read"));
                continue;
            }
            if component == FLOAT && values.iter().flatten().any(|value| !value.is_finite()) {
                problem(format!("accessor {number} holds a value that is not finite"));
            }
            for (key, pick) in [("min", f64::min as fn(f64, f64) -> f64), ("max", f64::max)] {
                let Some(bound) = accessor.get(key) else {
                    continue;
                };
                let actual: Vec<f64> = (0..comps)
                    .map(|c| {
                        values
                            .iter()
                            .filter_map(|value| value.get(c).copied())
                            .reduce(pick)
                            .unwrap_or(0.0)
                    })
                    .collect();
                let stored: Vec<f64> = bound
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default();
                // The data are f32: serde_json reads a number to within one f64 rounding, so compare as f32.
                let as_f32 = |values: &[f64]| values.iter().map(|&value| value as f32).collect::<Vec<_>>();
                if as_f32(&stored) != as_f32(&actual) {
                    problem(format!(
                        "accessor {number}'s {key} {stored:?} is not its data's {actual:?}"
                    ));
                }
            }
        }
        let accessor = |value: Option<&Value>| {
            value
                .and_then(index)
                .and_then(|i| accessors.get(i).map(|a| (i, a)))
        };
        let is = |accessor: &Value, component: &[u64], kind: &str| {
            component.contains(&accessor.get("componentType").and_then(Value::as_u64).unwrap_or(0))
                && accessor.get("type").and_then(Value::as_str) == Some(kind)
        };
        let view_of = |accessor: &Value| {
            accessor
                .get("bufferView")
                .and_then(index)
                .and_then(|view| views.get(view))
        };

        // Nodes and scenes.
        let nodes = list(json, "nodes");
        let meshes = list(json, "meshes");
        let skins = list(json, "skins");
        let mut parent_count = vec![0usize; nodes.len()];
        for (number, node) in nodes.iter().enumerate() {
            for child in list(node, "children") {
                match index(child).filter(|&child| child < nodes.len() && child != number) {
                    Some(child) => parent_count[child] += 1,
                    None => problem(format!("node {number} has an invalid child {child}")),
                }
            }
            if node
                .get("mesh")
                .is_some_and(|mesh| index(mesh).is_none_or(|mesh| mesh >= meshes.len()))
            {
                problem(format!("node {number} has an invalid mesh"));
            }
            if let Some(skin) = node.get("skin") {
                if index(skin).is_none_or(|skin| skin >= skins.len()) {
                    problem(format!("node {number} has an invalid skin"));
                }
                if node.get("mesh").is_none() {
                    problem(format!("node {number} has a skin and no mesh"));
                }
            }
            if node.get("matrix").is_some() {
                problem(format!("node {number} has a matrix; the exporter writes TRS"));
            }
            if let Some(rotation) = node.get("rotation").and_then(Value::as_array) {
                let length: f64 = rotation
                    .iter()
                    .filter_map(Value::as_f64)
                    .map(|v| v * v)
                    .sum::<f64>()
                    .sqrt();
                if rotation.len() != 4 || (length - 1.0).abs() > 5e-6 {
                    problem(format!("node {number}'s rotation is not a unit quaternion"));
                }
            }
        }
        if let Some(node) = parent_count.iter().position(|&count| count > 1) {
            problem(format!("node {node} has more than one parent"));
        }
        let parents = self.parents();
        for node in 0..nodes.len() {
            let mut seen = BTreeSet::new();
            let mut at = node;
            while let Some(&parent) = parents.get(&at) {
                if !seen.insert(parent) {
                    problem(format!("node {node} is in a cycle"));
                    break;
                }
                at = parent;
            }
        }
        for scene in list(json, "scenes") {
            for root in list(scene, "nodes") {
                match index(root) {
                    Some(root) if root < nodes.len() && !parents.contains_key(&root) => {}
                    _ => problem(format!("scene root {root} is not a root node")),
                }
            }
        }
        if json
            .get("scene")
            .and_then(index)
            .is_none_or(|scene| scene >= list(json, "scenes").len())
        {
            problem("the default scene is not a scene".to_owned());
        }

        // Skins.
        for (number, skin) in skins.iter().enumerate() {
            let joints: Vec<usize> = list(skin, "joints").iter().filter_map(index).collect();
            if joints.is_empty() || joints.iter().any(|&joint| joint >= nodes.len()) {
                problem(format!("skin {number}'s joints are not nodes"));
            }
            if joints.iter().collect::<BTreeSet<_>>().len() != joints.len() {
                problem(format!("skin {number} lists a joint twice"));
            }
            match accessor(skin.get("inverseBindMatrices")) {
                Some((_, matrices)) if is(matrices, &[FLOAT], "MAT4") => {
                    if matrices.get("count").and_then(index) != Some(joints.len()) {
                        problem(format!(
                            "skin {number}'s inverseBindMatrices count is not its joint count"
                        ));
                    }
                }
                _ => problem(format!("skin {number} has no MAT4 inverseBindMatrices")),
            }
            if let Some(skeleton) = skin.get("skeleton").and_then(index) {
                // The skeleton is a common root: every joint is it or below it.
                for &joint in &joints {
                    let mut at = Some(joint);
                    while at.is_some_and(|at| at != skeleton) {
                        at = at.and_then(|at| parents.get(&at).copied());
                    }
                    if at.is_none() {
                        problem(format!(
                            "skin {number}'s joint {joint} is not under its skeleton {skeleton}"
                        ));
                    }
                }
            }
        }

        // Meshes.
        let materials = list(json, "materials");
        let skin_of_mesh: BTreeMap<usize, usize> = nodes
            .iter()
            .filter_map(|node| Some((index(node.get("mesh")?)?, index(node.get("skin")?)?)))
            .collect();
        for (number, mesh) in meshes.iter().enumerate() {
            let primitives = list(mesh, "primitives");
            if primitives.is_empty() {
                problem(format!("mesh {number} has no primitive"));
            }
            for (p, primitive) in primitives.iter().enumerate() {
                let at = format!("mesh {number} primitive {p}");
                let attributes = primitive.get("attributes").and_then(Value::as_object);
                let Some(attributes) = attributes else {
                    problem(format!("{at} has no attributes"));
                    continue;
                };
                let mut counts = BTreeSet::new();
                for (name, value) in attributes {
                    let Some((i, a)) = accessor(Some(value)) else {
                        problem(format!("{at} {name} is not an accessor"));
                        continue;
                    };
                    counts.insert(a.get("count").and_then(index).unwrap_or(0));
                    if view_of(a).is_none_or(|view| {
                        view.get("byteStride").is_none()
                            || view.get("target").and_then(Value::as_u64) != Some(ARRAY_BUFFER)
                    }) {
                        problem(format!(
                            "{at} {name}'s bufferView has no byteStride or ARRAY_BUFFER target"
                        ));
                    }
                    let ok = match name.as_str() {
                        "POSITION" => {
                            is(a, &[FLOAT], "VEC3") && a.get("min").is_some() && a.get("max").is_some()
                        }
                        "NORMAL" => {
                            let unit = self
                                .read(i)
                                .iter()
                                .all(|n| (n.iter().map(|v| v * v).sum::<f64>().sqrt() - 1.0).abs() < 5e-4);
                            if !unit {
                                problem(format!("{at} NORMAL holds a vector that is not unit length"));
                            }
                            is(a, &[FLOAT], "VEC3")
                        }
                        "TEXCOORD_0" | "TEXCOORD_1" => is(a, &[FLOAT], "VEC2"),
                        "COLOR_0" => is(a, &[FLOAT], "VEC4") || is(a, &[FLOAT], "VEC3"),
                        name if name.starts_with("JOINTS_") => {
                            is(a, &[UNSIGNED_BYTE, UNSIGNED_SHORT], "VEC4")
                        }
                        name if name.starts_with("WEIGHTS_") => is(a, &[FLOAT], "VEC4"),
                        _ => false,
                    };
                    if !ok {
                        problem(format!("{at} {name} has the wrong type or no bounds"));
                    }
                }
                if counts.len() != 1 {
                    problem(format!("{at}'s attributes differ in count: {counts:?}"));
                }
                let vertices = counts.first().copied().unwrap_or(0);
                if !attributes.contains_key("POSITION") {
                    problem(format!("{at} has no POSITION"));
                }
                if primitive.get("mode").and_then(Value::as_u64).unwrap_or(4) != 4 {
                    problem(format!("{at} is not a triangle list"));
                }
                match accessor(primitive.get("indices")) {
                    Some((i, a)) if is(a, &[UNSIGNED_BYTE, UNSIGNED_SHORT, UNSIGNED_INT], "SCALAR") => {
                        let values = self.read(i);
                        if !values.len().is_multiple_of(3)
                            || values.iter().flatten().any(|&v| v >= vertices as f64)
                        {
                            problem(format!("{at}'s indices are not triangles of its vertices"));
                        }
                        if view_of(a)
                            .and_then(|view| view.get("target"))
                            .and_then(Value::as_u64)
                            != Some(ELEMENT_ARRAY_BUFFER)
                        {
                            problem(format!(
                                "{at}'s indices bufferView is not an ELEMENT_ARRAY_BUFFER"
                            ));
                        }
                    }
                    Some(_) => problem(format!("{at}'s indices are not unsigned scalars")),
                    None => {}
                }
                if primitive
                    .get("material")
                    .is_some_and(|m| index(m).is_none_or(|m| m >= materials.len()))
                {
                    problem(format!("{at} has an invalid material"));
                }
                // Skinning: joint indices under the joint count, weights at least 0 summing to 1, no joint twice.
                let sets = (0..)
                    .take_while(|set| attributes.contains_key(&format!("JOINTS_{set}")))
                    .count();
                if attributes.keys().any(|name| name.starts_with("WEIGHTS_")) != (sets > 0)
                    || (0..sets).any(|set| !attributes.contains_key(&format!("WEIGHTS_{set}")))
                {
                    problem(format!("{at}'s JOINTS_n and WEIGHTS_n sets do not pair"));
                }
                if sets > 0 {
                    let Some(skin) = skin_of_mesh.get(&number).and_then(|&skin| skins.get(skin)) else {
                        problem(format!("{at} has joints but no node skins it"));
                        continue;
                    };
                    let joint_count = list(skin, "joints").len() as f64;
                    let read = |name: String| attributes.get(&name).and_then(index).map(|i| self.read(i));
                    let joints: Vec<_> = (0..sets)
                        .filter_map(|set| read(format!("JOINTS_{set}")))
                        .collect();
                    let weights: Vec<_> = (0..sets)
                        .filter_map(|set| read(format!("WEIGHTS_{set}")))
                        .collect();
                    for vertex in 0..vertices {
                        let mut sum = 0.0f64;
                        let mut used = BTreeSet::new();
                        for (joints, weights) in joints.iter().zip(&weights) {
                            for (&joint, &weight) in joints[vertex].iter().zip(&weights[vertex]) {
                                if weight < 0.0 || joint >= joint_count {
                                    problem(format!("{at} vertex {vertex}: joint {joint} weight {weight}"));
                                }
                                if weight > 0.0 && !used.insert(joint as u64) {
                                    problem(format!("{at} vertex {vertex} names joint {joint} twice"));
                                }
                                sum += weight;
                            }
                        }
                        if (sum - 1.0).abs() > 2e-6 {
                            problem(format!("{at} vertex {vertex}'s weights sum to {sum}"));
                        }
                    }
                }
            }
        }

        // Materials, textures, samplers and images.
        let textures = list(json, "textures");
        for (number, material) in materials.iter().enumerate() {
            for pointer in [
                "/pbrMetallicRoughness/baseColorTexture/index",
                "/emissiveTexture/index",
            ] {
                if material
                    .pointer(pointer)
                    .is_some_and(|t| index(t).is_none_or(|t| t >= textures.len()))
                {
                    problem(format!("material {number} has an invalid texture at {pointer}"));
                }
            }
            let mode = material
                .get("alphaMode")
                .and_then(Value::as_str)
                .unwrap_or("OPAQUE");
            if !["OPAQUE", "MASK", "BLEND"].contains(&mode) {
                problem(format!("material {number} has alphaMode {mode}"));
            }
            if material.get("alphaCutoff").is_some() && mode != "MASK" {
                problem(format!("material {number} has an alphaCutoff without MASK"));
            }
        }
        let images = list(json, "images");
        let samplers = list(json, "samplers");
        for (number, texture) in textures.iter().enumerate() {
            if texture
                .get("source")
                .and_then(index)
                .is_none_or(|i| i >= images.len())
                || texture
                    .get("sampler")
                    .is_some_and(|s| index(s).is_none_or(|s| s >= samplers.len()))
            {
                problem(format!("texture {number} has an invalid image or sampler"));
            }
        }
        for (number, image) in images.iter().enumerate() {
            let bytes = image
                .get("bufferView")
                .and_then(index)
                .and_then(|view| views.get(view))
                .and_then(|view| {
                    let offset = view.get("byteOffset").and_then(index).unwrap_or(0);
                    self.bin
                        .get(offset..offset + view.get("byteLength").and_then(index)?)
                });
            if image.get("mimeType").and_then(Value::as_str) != Some("image/png") {
                problem(format!("image {number} is not image/png"));
            }
            let decodes = bytes.is_some_and(|bytes| {
                png::Decoder::new(std::io::Cursor::new(bytes))
                    .read_info()
                    .and_then(|mut reader| {
                        let mut pixels = vec![0; reader.output_buffer_size().unwrap_or(0)];
                        reader.next_frame(&mut pixels).map(|_| ())
                    })
                    .is_ok()
            });
            if !decodes {
                problem(format!("image {number} is not a valid PNG"));
            }
        }

        // Animations.
        for (number, animation) in list(json, "animations").iter().enumerate() {
            let samplers = list(animation, "samplers");
            let channels = list(animation, "channels");
            if channels.is_empty() || samplers.is_empty() {
                problem(format!("animation {number} has no channel or sampler"));
            }
            let mut targets = BTreeSet::new();
            for (c, channel) in channels.iter().enumerate() {
                let at = format!("animation {number} channel {c}");
                let Some(sampler) = channel
                    .get("sampler")
                    .and_then(index)
                    .and_then(|s| samplers.get(s))
                else {
                    problem(format!("{at} has an invalid sampler"));
                    continue;
                };
                let path = channel
                    .pointer("/target/path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                // The type a pointer's value needs: that of the value it names.
                let mut pointed = None;
                let mut boolean = false;
                let target = match path {
                    "pointer" => {
                        let pointer = channel
                            .pointer("/target/extensions/KHR_animation_pointer/pointer")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        match json.pointer(pointer) {
                            None => {
                                problem(format!("{at}'s pointer {pointer} names nothing in the document"))
                            }
                            Some(Value::Number(_)) => pointed = Some("SCALAR"),
                            // KHR_animation_pointer: a boolean's keys are unsigned bytes, with STEP.
                            Some(Value::Bool(_)) => {
                                pointed = Some("SCALAR");
                                boolean = true;
                            }
                            Some(Value::Array(values)) => {
                                pointed = ["", "", "VEC2", "VEC3", "VEC4"].get(values.len()).copied();
                            }
                            Some(_) => problem(format!("{at}'s pointer {pointer} names no number or vector")),
                        }
                        pointer.to_owned()
                    }
                    "translation" | "rotation" | "scale" => {
                        let node = channel.pointer("/target/node").and_then(index);
                        if node.is_none_or(|node| node >= nodes.len()) {
                            problem(format!("{at} targets no node"));
                        }
                        format!("{node:?}/{path}")
                    }
                    _ => {
                        problem(format!("{at} has path {path}"));
                        continue;
                    }
                };
                if !targets.insert(target.clone()) {
                    problem(format!("animation {number} targets {target} twice"));
                }
                let (Some((input, input_accessor)), Some((output, output_accessor))) =
                    (accessor(sampler.get("input")), accessor(sampler.get("output")))
                else {
                    problem(format!("{at}'s sampler has an invalid input or output"));
                    continue;
                };
                if !is(input_accessor, &[FLOAT], "SCALAR")
                    || input_accessor.get("min").is_none()
                    || input_accessor.get("max").is_none()
                {
                    problem(format!("{at}'s input is not a float scalar with min and max"));
                }
                if view_of(input_accessor).is_some_and(|view| view.get("target").is_some())
                    || view_of(output_accessor).is_some_and(|view| view.get("target").is_some())
                {
                    problem(format!("{at}'s keys are in a vertex or index bufferView"));
                }
                let times: Vec<f64> = self.read(input).into_iter().flatten().collect();
                if times.first().is_some_and(|&first| first < 0.0) || times.windows(2).any(|w| w[1] <= w[0]) {
                    problem(format!("{at}'s input times are not increasing from 0"));
                }
                let interpolation = sampler
                    .get("interpolation")
                    .and_then(Value::as_str)
                    .unwrap_or("LINEAR");
                // CUBICSPLINE needs three outputs per key; the export writes LINEAR keys, and STEP ones for flipbooks.
                if !["LINEAR", "STEP"].contains(&interpolation) {
                    problem(format!("{at} is {interpolation}, not LINEAR or STEP"));
                }
                let values = self.read(output);
                if values.len() != times.len() {
                    problem(format!(
                        "{at} has {} outputs for {} times",
                        values.len(),
                        times.len()
                    ));
                }
                let kind = output_accessor.get("type").and_then(Value::as_str).unwrap_or("");
                let expected = match path {
                    "rotation" => "VEC4",
                    "translation" | "scale" => "VEC3",
                    _ => pointed.unwrap_or(kind),
                };
                if kind != expected {
                    problem(format!("{at}'s output is {kind}, not {expected}"));
                }
                if boolean && (!is(output_accessor, &[UNSIGNED_BYTE], "SCALAR") || interpolation != "STEP") {
                    problem(format!("{at} animates a boolean without unsigned-byte STEP keys"));
                }
                if path == "rotation"
                    && values
                        .iter()
                        .any(|q| (q.iter().map(|v| v * v).sum::<f64>().sqrt() - 1.0).abs() > 5e-6)
                {
                    problem(format!("{at} has a rotation that is not a unit quaternion"));
                }
            }
        }
    }
}
