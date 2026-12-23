# cs-viewer changelog

Public-interface changes of the `cs-viewer` library (ENG-163). The API is versioned with the engine:
`cs_viewer::API_VERSION` is the engine crate version.

## Unreleased

- An exported part or plug drawn with `alpha` blending gets its glTF alpha mode from its base texture's alpha (ENG-166,
  Q-2203), since Blender's importer draws BLEND unsorted: `OPAQUE` when every texel's alpha is 255, `BLEND` when more
  than 10% of its texels have an alpha from 16 to 239, otherwise `MASK` with `alphaCutoff` 0.5. Before, every such
  material was `BLEND`. An alpha test, when the material has one, decides as on an unblended material; glow and
  effect materials and additive parts stay `BLEND`; a part whose texture does not read, or whose diffuse alpha is
  below 1, stays `BLEND`. `cs_blend` and `cs_blend_factors` stay in `extras`, and `doubleSided` still follows the
  material. No signature changes.

- An effect subject's framing counts only what is drawn (ENG-160). A draw adds to the loop bounds only when it
  rasters something: some vertex alpha above 0 (as before; a fade below 1/255 is already alpha 0, FXR-005) and a
  triangle of non-zero area. Left out now: a particle shrunk to size 0 (the runtime holds a shrinking particle's size
  at 0 while it flies on, FXR-035, so a burst of shrinking particles was framed by where their invisible centres
  went), a billboard or ground fan of size 0 on either axis, a mesh part whose placed shape-part bounds are a point or
  a line (scale 0 on two axes, or on one axis of a flat part; scale 0 on one axis of a solid part still draws it
  flat and counts), and a line trail whose two ends meet. A one-sided particle or billboard quad (state bit 1 clear)
  counts only when a triangle faces the camera, as the renderer culls back faces, so a billboard mirrored by a
  negative size is left out unless its part is two-sided. No signature changes.

- Effect previews and captures read effect format 2 (Q-1879): a particle part with its own `thin_near` /
  `thin_far` thins by them when particle thinning is on, each side that is 0 taking the profile's value (Q-1881),
  and keeps its full limit when it is off (`ParticleTuning::without_thinning`). A negative limit is not
  clamped: the part emits nothing new and its live particles draw until they die; only a limit of 0 hides them. No signature changes.

- The dresser runs the package profile's scripted `weapon_visuals` rule (FXR-086, ITM-080). `DressingTables::open`
  now opens the item catalog with `RuntimeProfile::client_items`, so a profile that binds the rule dresses each worn
  hand item with the rule's glow, trail colour and hit effect, and `ChosenVisual` lists those; before, the dresser
  always used the item's own `glow_effect`, `trail_colour` and `hit_effect` columns. A profile without the rule is
  dressed as before. A failing rule falls back to the columns (ARCH-052). No signature changes.

- A hand glow that cannot load (FXR-085, Q-1877). When a glowing hand plug's effect mesh, the glow descriptor or one of
  the glow's bundles is missing, unreadable or empty, a dressed character loads and draws with the plug and without
  the glow, and the hand's trail colour still applies; the warning is logged once per asset. A hand without a glow no
  longer reads its plug's effect mesh. The export skips such a glow and lists it with the reason. Breaking:
  `DressingResult` has a new field `unloadable_glows` (`Vec<UnloadableGlow>`: each hand whose glow cannot load, with
  the glow effect ID, the asset and why), so code that builds `DressingResult` with a struct literal must set it.

- Left-hand effect plugs (ITM-081, Q-1878). The dressing result's effect plugs follow cs-world's outfit: an item worn
  in a slot that is or covers the left hand lists its `effect_plug_left`, when it has one, with that item as origin.

- An effect subject is framed by what it draws (ENG-160). Its load samples one loop of the effect on the loader
  thread (the bundle's life; else its parts' latest end; a part with life 0, live until stopped, adds a fixed 2 s
  window; at most 600 steps) and keeps the world box around everything drawn, grown by 10 %: mesh parts' placed
  shape bounds, particle and billboard quads, ground fans. The camera frames that box after the load and in
  `Viewport::frame_subject`, and `Viewport::bounds` now returns it for an effect (it was `None`); before, every
  effect was framed on a fixed 2 m box at the origin, so a large or off-centre one could fall outside the view. New:
  `Viewport::effect_visibility` (`Option<EffectVisibility>`, `None` for other subjects) and the enums
  `EffectVisibility` (`Visible`, `NothingDrawn(NothingDrawn)`) and `NothingDrawn` (`NoParts`, `NoPartStarts`,
  `EmptyFrames`, `NothingVisible`; `Display` gives a short reason), re-exported at the crate root. An effect that
  draws nothing in its loop still loads (`Ready`), frames the 2 m box and gives the reason there. The effect preview
  no longer thins particles with the camera distance (FXR-032), so a wide frame does not hide them.

- Skeletal plugs (CHR-035). A dressed viewport draws a plug that carries a character, on its own clock (ENG-165), and
  the export writes it as its own armature and skin under the plug's node, driven in each clip by the clip its map
  chooses, with `cs_character` and `cs_clip_map` in the plug node's extras and `cs_skeletal_clips` in each
  animation's (ENG-166). Breaking: `ChosenPlug` has a new field `skeletal` (`Option<SkeletalPlug>`: the plug
  character and clip map, `None` for any other plug), so code that builds `ChosenPlug` with a struct literal must set
  it.

- A viewport reports its load warnings to a sink (ENG-164). Breaking: `ViewportConfig` has a new field `sink`
  (`Option<Arc<dyn ProgressSink>>`, `None` from `ViewportConfig::new`), so code that builds `ViewportConfig` with a
  struct literal must set it. With `Some(sink)`, the warnings of the runtime profile the viewport loads on its
  preparation thread (a quest without a step 1, for one) go to `ProgressSink::diagnostic` as `warning: <message>`
  and nothing to standard error; a `Viewport::reload` reads the folder again with `cs_pack::load_folder_with` and
  that sink. `None` prints them to standard error, as before. `ViewportConfig` keeps its `Debug`, now written by
  hand.

- New library crate root with `cs_viewer::API_VERSION` and `cs_viewer::viewport` (ENG-160, ENG-161, ENG-163):
  `Viewport` draws one `Subject` of an `OpenedPackage` (folder or packed release) on the host's `GpuDevice` into a
  rectangle of the host's target view (`Viewport::render`) or into the host's own pass (`Viewport::prepare_frame`).
  Subjects are a layout window, the HUD set, a front-end screen's windows, a model, a character `Look` posed by a
  `Clip`, a zone (`ZoneView`: default, a camera or a fly-through) and a looping effect. The host sets the subject,
  camera (`set_camera`, `orbit`, `pan`, `zoom`, `set_heading`) and resolution at any frame; `update` loads and
  ticks; `state` is `ViewportState` (empty, loading, ready, failed with a `ViewportError`). `Viewport::reload`
  reloads named assets of a folder package without the `dev` feature. Also `ViewportConfig`, `ViewportRect`,
  `ViewportFrame`, `ViewportParts` and
  `package::{OpenedPackage, PackageOrigin, open_folder, open_unsigned, open_verified}`.
- The `cs-viewer` program is now a user of the library; its flags and modes are unchanged.
- `Viewport::update` no longer loads a subject on the caller's thread: it hands the load to the viewport's loader
  thread and returns while it runs (`ViewportState::Loading`, the previous subject still drawn); a later update shows
  it. Hosts that expected `Ready` after one update wait with the new `Viewport::wait_ready(timeout)` or keep calling
  `update` each frame. A subject set while one loads replaces it and the old load's result is discarded.
- Creating a viewport or changing its package no longer reads files or parses tables on the caller's thread
  (ENG-160): `Viewport::new`, `Viewport::replace_package` and `Viewport::reload` return at once and prepare the
  package (runtime profile, zones table, asset caches, renderer) on a thread of the viewport's own. Until an update
  applies it the viewport is `ViewportState::Loading` and draws an empty placeholder (on a package change the
  subject shown before stays drawn); a subject set meanwhile waits for the package. A package that does not prepare
  is `ViewportState::Failed` with the reason (a panic included); a changed package that does not prepare keeps the
  package shown before and the update that finds it returns the error. Breaking: `Viewport::replace_package` and
  `Viewport::reload` no longer apply the change before returning (their errors arrive from `update` or
  `wait_prepared`; `reload` still refuses a packed release at once); `Viewport::assets` returns `Option<&Assets>`
  and `Viewport::parts` returns `Option<ViewportParts>` (`None` until the package is prepared); `Viewport::zones`
  is `None` until then; `Viewport::options` is the default profile's until then. New: `ViewportConfig::zones`
  (`Option<Arc<Zones>>`, a zones table the host already read, used without reading the package's; code that builds
  `ViewportConfig` with a struct literal must set it), `cs_viewer::viewport::Zones` (re-exported),
  `Viewport::wait_prepared(timeout)` and `Viewport::is_preparing`. `Viewport::wait_ready` and
  `Viewport::load_pending` wait for a package being prepared first.
- A dressed character subject (ENG-165). Breaking: `Subject` has a new variant `Subject::Dressed(Dressing)`, so an
  exhaustive `match` on `Subject` needs an arm for it. `Dressing` names a looks row, a face, a hair, the equipment
  (`(slot, item number)` pairs, a variant included) and an optional clip slot; the character is dressed as the game
  dresses it, with its parts, plugs, cloaks, weapon trails, effect plugs and weapon glows. New clip controls on
  `Viewport`, cheap enough to call every frame: `clip_slots`, `select_clip(Option<&str>)` (`None` shows the rest
  pose), `set_playing`, `seek(seconds)` (poses at once), `set_speed` (clamped to 0.1 to 4), `set_looping` and
  `clip_status` (`ClipStatus`: the slot, the clip's length and time, playing, speed and looping); a paused clip does
  not advance in `update`. `Viewport::dressing` returns the `DressingResult`: each part, plug, effect plug and hand
  visual with its slot, asset and the item it came from, and each slot left empty with the reason (an unknown item
  number included). New: `cs_viewer::dress` (the dressing without a viewport), `cs_viewer::Dressing` and the
  `cs_viewer::dressing` module (`DressingTables`, `Dressed`, `DressingResult` and its parts, `ClipSlot`,
  `clip_slots`). `Viewport::waiting_on` names a dressed character's character asset, then each part and plug, while
  it loads.
- glTF export of a dressed character (ENG-166). New: `cs_viewer::export_glb(resolver, profile, tables, &request)`
  returns the `.glb` bytes of an `ExportRequest` (a `Dressing` and the clip slots to export) or an `ExportError`
  value (dressing failure, unknown clip slot, unreadable asset, cancelled); `cs_viewer::spawn_export` and
  `Viewport::export` run it on a thread and return an `ExportJob` (`poll`, `wait`, `cancel`, `is_finished`);
  `ExportPackage` is the package a job reads. The file holds the armature with its inverse bind matrices, the skinned
  parts, the plugs and cloaks on their joints, metallic-roughness materials with embedded PNG base colours (every
  texture payload decoded: native, BC1 to BC7, ETC1S and UASTC), the glows as emissive meshes, effect parts as
  `fx:<effect>:<part>` nodes (an effect mesh with its shape, root motion and UV scroll) and one animation per clip
  slot. It uses the `KHR_materials_emissive_strength`, `KHR_texture_transform` and `KHR_animation_pointer`
  extensions where needed and is byte-identical for the same inputs. `png` and `bcdec_rs` are now dependencies of
  the library. Per the spec's readings (Q-1860): an alpha test `greater` than r is `MASK` with the cut-off
  (r + 0.5) ÷ 255, so an 8-bit alpha passes in the file exactly when it passes in the engine, and any other alpha
  test (`greater_equal` included) is `OPAQUE` with `cs_alpha_test` in `extras`; a channel whose first key is after
  the clip's start holds its rest value until 1 ms before that key; textures are written in sRGB, a texture the
  package marks linear converted (`cs_colour_space` still records the package's value); a glow or effect mesh
  flipbook of up to 32 frames is one mesh per frame on `…:frame:<k>` nodes, shown in turn by `STEP` scale keys at
  the effect part's frame rate (a glow layer adding its frame offset), and a longer one shows its first frame.
  Per the follow-up readings (Q-1861): an alpha test `greater_equal` r is `MASK` with the cut-off (r − 0.5) ÷ 255
  (plain `OPAQUE` for r = 0, which every alpha passes); plug and cloak materials that flip inline frames (at their
  `texture_fps`, looping) or draw a texture sequence (at its frame rate, `loop`, `once` holding the last frame or
  `ping-pong`) follow the same 32-frame rule, a texture sequence's frames, rate and loop mode also in the material's
  `extras` (`cs_texture_sequence`), the frames children of the plug's node shown by `STEP` scale keys. Per Q-1865, a
  skinned part's flipbook (whose node's transform glTF ignores) is the part's one node and mesh drawing its first
  frame, with the frame list and its timing in the material's `extras`: `cs_texture_frames` (`frames`, `fps`) for
  inline frames, `cs_texture_sequence` (`frames`, `frame_rate`, `loop_mode`) for a texture sequence; the file no
  longer writes per-frame part nodes or `KHR_node_visibility`;
  every glow and effect mesh material is `BLEND` with `cs_blend` in `extras`: `"add"` when the effect part blends
  with destination factor one, `"alpha"` for other factors (both with `cs_blend_factors`) and `"none"` when the
  engine draws it unblended. Other materials carry `cs_blend` (`"add"` or `"alpha"`, and the factors) only when they
  blend. The skin may have one joint beyond the skeleton's, `cs:static`: a child of the character's root node with
  the identity inverse bind matrix, added only when some part has a vertex with no weight on a joint of the
  skeleton, which it carries so that the vertex stays in the character's model space, as in the engine.
