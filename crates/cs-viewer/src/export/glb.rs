//! The exporter's glTF 2.0 binary writer (ENG-166): JSON built with `serde_json`, whose objects keep their keys in
//! sorted order, and one BIN buffer laid out in the order data is added, each buffer view on a 4-byte boundary.
//! Nothing in the output depends on time, hashing or the machine: the same calls give the same bytes.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::ExportError;

/// `ARRAY_BUFFER`: a vertex attribute buffer view.
const ARRAY_BUFFER: u32 = 34962;
/// `ELEMENT_ARRAY_BUFFER`: an index buffer view.
const ELEMENT_ARRAY_BUFFER: u32 = 34963;
const FLOAT: u32 = 5126;
const UNSIGNED_BYTE: u32 = 5121;
const UNSIGNED_SHORT: u32 = 5123;
const UNSIGNED_INT: u32 = 5125;

/// `glTF`, little-endian.
pub(super) const MAGIC: u32 = 0x4654_6C67;
/// The `JSON` chunk type.
pub(super) const JSON_CHUNK: u32 = 0x4E4F_534A;
/// The `BIN` chunk type.
pub(super) const BIN_CHUNK: u32 = 0x004E_4942;

/// `asset.generator`.
const GENERATOR: &str = concat!("cs-viewer ", env!("CARGO_PKG_VERSION"));

/// What a buffer view holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    /// Vertex attributes: `ARRAY_BUFFER` with a `byteStride`.
    Vertex,
    /// Indices: `ELEMENT_ARRAY_BUFFER`.
    Index,
    /// Anything else (inverse bind matrices, animation keys, images): no target.
    Other,
}

/// A glTF document being built.
#[derive(Debug, Default)]
pub(super) struct Glb {
    bin: Vec<u8>,
    buffer_views: Vec<Value>,
    accessors: Vec<Value>,
    pub nodes: Vec<Map<String, Value>>,
    pub meshes: Vec<Value>,
    pub materials: Vec<Value>,
    pub textures: Vec<Value>,
    pub images: Vec<Value>,
    pub samplers: Vec<Value>,
    pub skins: Vec<Value>,
    pub animations: Vec<Value>,
    /// The scene's root nodes.
    pub roots: Vec<usize>,
    used: BTreeSet<&'static str>,
}

fn finite(values: &[f32], what: &str) -> Result<(), ExportError> {
    if values.iter().all(|value| value.is_finite()) {
        Ok(())
    } else {
        Err(ExportError::Data(format!(
            "{what} holds a value that is not finite"
        )))
    }
}

/// A JSON number for an `f32`, exactly (`f32` widens to `f64` without loss).
pub(super) fn number(value: f32) -> Value {
    Value::from(f64::from(value))
}

/// A JSON array of `f32` numbers.
pub(super) fn numbers(values: &[f32]) -> Value {
    Value::Array(values.iter().copied().map(number).collect())
}

impl Glb {
    /// Lists `name` in `extensionsUsed` (never in `extensionsRequired`, so a reader without it still loads the file).
    pub fn use_extension(&mut self, name: &'static str) {
        self.used.insert(name);
    }

    /// Adds a buffer view over `bytes`, on a 4-byte boundary.
    fn view(&mut self, bytes: &[u8], kind: View, stride: usize) -> usize {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        let mut view = Map::new();
        view.insert("buffer".into(), json!(0));
        view.insert("byteOffset".into(), json!(self.bin.len()));
        view.insert("byteLength".into(), json!(bytes.len()));
        match kind {
            View::Vertex => {
                view.insert("byteStride".into(), json!(stride));
                view.insert("target".into(), json!(ARRAY_BUFFER));
            }
            View::Index => {
                view.insert("target".into(), json!(ELEMENT_ARRAY_BUFFER));
            }
            View::Other => {}
        }
        self.bin.extend_from_slice(bytes);
        self.buffer_views.push(Value::Object(view));
        self.buffer_views.len() - 1
    }

    /// Adds an accessor of `count` elements of `kind` over a new buffer view.
    #[allow(clippy::too_many_arguments)]
    fn accessor(
        &mut self,
        bytes: &[u8],
        view: View,
        stride: usize,
        component: u32,
        kind: &str,
        count: usize,
        bounds: Option<(Vec<Value>, Vec<Value>)>,
    ) -> usize {
        let view = self.view(bytes, view, stride);
        let mut accessor = Map::new();
        accessor.insert("bufferView".into(), json!(view));
        accessor.insert("componentType".into(), json!(component));
        accessor.insert("count".into(), json!(count));
        accessor.insert("type".into(), json!(kind));
        if let Some((min, max)) = bounds {
            accessor.insert("min".into(), Value::Array(min));
            accessor.insert("max".into(), Value::Array(max));
        }
        self.accessors.push(Value::Object(accessor));
        self.accessors.len() - 1
    }

    /// A float accessor of `N`-component elements (`kind` `SCALAR`, `VEC2`, `VEC3`, `VEC4` or `MAT4`), with `min` and
    /// `max` when `bounds` is set.
    pub fn floats<const N: usize>(
        &mut self,
        values: &[[f32; N]],
        kind: &str,
        view: View,
        bounds: bool,
        what: &str,
    ) -> Result<usize, ExportError> {
        finite(values.as_flattened(), what)?;
        let bytes: Vec<u8> = values
            .as_flattened()
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let bounds = bounds.then(|| {
            let mut min = [f32::INFINITY; N];
            let mut max = [f32::NEG_INFINITY; N];
            for element in values {
                for ((low, high), value) in min.iter_mut().zip(&mut max).zip(element) {
                    *low = low.min(*value);
                    *high = high.max(*value);
                }
            }
            (
                min.iter().copied().map(number).collect(),
                max.iter().copied().map(number).collect(),
            )
        });
        Ok(self.accessor(&bytes, view, 4 * N, FLOAT, kind, values.len(), bounds))
    }

    /// A `SCALAR` unsigned-byte accessor of booleans, 0 for false and 1 for true (`KHR_animation_pointer`'s type
    /// for a boolean's keys).
    pub fn booleans(&mut self, values: &[bool]) -> usize {
        let bytes: Vec<u8> = values.iter().map(|&value| u8::from(value)).collect();
        self.accessor(
            &bytes,
            View::Other,
            1,
            UNSIGNED_BYTE,
            "SCALAR",
            values.len(),
            None,
        )
    }

    /// A `VEC4` joint-index vertex accessor: unsigned bytes when every index fits, else unsigned shorts.
    pub fn joints(&mut self, values: &[[u16; 4]]) -> usize {
        let max = values.as_flattened().iter().copied().max().unwrap_or(0);
        if max <= u16::from(u8::MAX) {
            let bytes: Vec<u8> = values.as_flattened().iter().map(|&value| value as u8).collect();
            self.accessor(&bytes, View::Vertex, 4, UNSIGNED_BYTE, "VEC4", values.len(), None)
        } else {
            let bytes: Vec<u8> = values
                .as_flattened()
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            self.accessor(
                &bytes,
                View::Vertex,
                8,
                UNSIGNED_SHORT,
                "VEC4",
                values.len(),
                None,
            )
        }
    }

    /// A `SCALAR` index accessor: unsigned shorts when every index fits, else unsigned ints.
    pub fn indices(&mut self, values: &[u32]) -> usize {
        let max = values.iter().copied().max().unwrap_or(0);
        if max <= u32::from(u16::MAX) {
            let bytes: Vec<u8> = values
                .iter()
                .flat_map(|&value| (value as u16).to_le_bytes())
                .collect();
            self.accessor(
                &bytes,
                View::Index,
                0,
                UNSIGNED_SHORT,
                "SCALAR",
                values.len(),
                None,
            )
        } else {
            let bytes: Vec<u8> = values.iter().flat_map(|value| value.to_le_bytes()).collect();
            self.accessor(&bytes, View::Index, 0, UNSIGNED_INT, "SCALAR", values.len(), None)
        }
    }

    /// Adds an embedded PNG image and returns its index.
    pub fn png(&mut self, bytes: &[u8], name: &str) -> usize {
        let view = self.view(bytes, View::Other, 0);
        self.images.push(json!({
            "bufferView": view,
            "mimeType": "image/png",
            "name": name,
        }));
        self.images.len() - 1
    }

    /// Adds a node named `name` and returns its index.
    pub fn node(&mut self, name: &str) -> usize {
        let mut node = Map::new();
        node.insert("name".into(), json!(name));
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    /// Sets `key` of node `node`.
    pub fn set(&mut self, node: usize, key: &str, value: Value) {
        if let Some(node) = self.nodes.get_mut(node) {
            node.insert(key.to_owned(), value);
        }
    }

    /// Makes `child` a child of `parent`.
    pub fn child(&mut self, parent: usize, child: usize) {
        if let Some(node) = self.nodes.get_mut(parent) {
            let children = node.entry("children").or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(children) = children {
                children.push(json!(child));
            }
        }
    }

    /// Sets a node's translation, rotation and scale, leaving out the components at their defaults.
    pub fn transform(
        &mut self,
        node: usize,
        translation: [f32; 3],
        rotation: [f32; 4],
        scale: [f32; 3],
    ) -> Result<(), ExportError> {
        finite(&translation, "a node translation")?;
        finite(&rotation, "a node rotation")?;
        finite(&scale, "a node scale")?;
        if translation != [0.0; 3] {
            self.set(node, "translation", numbers(&translation));
        }
        if rotation != [0.0, 0.0, 0.0, 1.0] {
            self.set(node, "rotation", numbers(&rotation));
        }
        if scale != [1.0; 3] {
            self.set(node, "scale", numbers(&scale));
        }
        Ok(())
    }

    /// The finished glb: the JSON chunk padded with spaces and the BIN chunk padded with zeros, each to 4 bytes.
    ///
    /// # Errors
    /// [`ExportError::Data`] when the file would not fit glTF's 32-bit lengths.
    pub fn finish(self, extras: Value) -> Result<Vec<u8>, ExportError> {
        let mut root = Map::new();
        root.insert(
            "asset".into(),
            json!({ "version": "2.0", "generator": GENERATOR }),
        );
        root.insert("scene".into(), json!(0));
        root.insert(
            "scenes".into(),
            json!([{ "name": "character", "nodes": self.roots }]),
        );
        let lists = [
            ("nodes", self.nodes.into_iter().map(Value::Object).collect()),
            ("meshes", self.meshes),
            ("materials", self.materials),
            ("textures", self.textures),
            ("images", self.images),
            ("samplers", self.samplers),
            ("skins", self.skins),
            ("animations", self.animations),
            ("accessors", self.accessors),
            ("bufferViews", self.buffer_views),
        ];
        for (key, list) in lists {
            if !list.is_empty() {
                root.insert(key.into(), Value::Array(list));
            }
        }
        let mut bin = self.bin;
        if !bin.is_empty() {
            root.insert("buffers".into(), json!([{ "byteLength": bin.len() }]));
        }
        if !self.used.is_empty() {
            root.insert("extensionsUsed".into(), json!(self.used));
        }
        root.insert("extras".into(), extras);
        let mut text = serde_json::to_vec(&Value::Object(root))
            .map_err(|error| ExportError::Data(format!("the glTF JSON: {error}")))?;
        text.resize(text.len().next_multiple_of(4), b' ');
        bin.resize(bin.len().next_multiple_of(4), 0);
        let chunk = |bytes: &[u8]| u32::try_from(bytes.len()).ok();
        let total = 12 + 8 + text.len() + if bin.is_empty() { 0 } else { 8 + bin.len() };
        let (Some(json_length), Some(bin_length), Some(total)) =
            (chunk(&text), chunk(&bin), u32::try_from(total).ok())
        else {
            return Err(ExportError::Data(
                "the file would be larger than glTF's 4 GiB limit".to_owned(),
            ));
        };
        let mut out = Vec::with_capacity(total as usize);
        for word in [MAGIC, 2, total, json_length, JSON_CHUNK] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(&text);
        if !bin.is_empty() {
            out.extend_from_slice(&bin_length.to_le_bytes());
            out.extend_from_slice(&BIN_CHUNK.to_le_bytes());
            out.extend_from_slice(&bin);
        }
        Ok(out)
    }
}
