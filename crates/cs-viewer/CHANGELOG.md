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
