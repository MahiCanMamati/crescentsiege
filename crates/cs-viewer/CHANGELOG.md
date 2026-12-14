# cs-viewer changelog

Public-interface changes of the `cs-viewer` library (ENG-163). The API is versioned with the engine:
`cs_viewer::API_VERSION` is the engine crate version.

## Unreleased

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
