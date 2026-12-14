# cs-tool-shell changelog

Public-interface changes of the `cs-tool-shell` library (ENG-163). The API is versioned with the engine:
`cs_tool_shell::API_VERSION` is the engine crate version.

## Unreleased

- New library crate `cs-tool-shell` with `cs_tool_shell::API_VERSION` (ENG-162, ENG-163): a small windowed app frame
  for tools on `cs-platform`, `cs-render` and `cs-ui`, with no other UI toolkit. A tool implements `ToolApp` and calls
  `run(ShellConfig, &mut impl ToolApp)`; `ShellError` says why the shell stopped. Each frame the tool lays out
  `PaneTree` panes (`PaneId`, `Axis`, `PaneLayout`; split, with draggable dividers) and shows widgets through a `Ui`:
  `Button`, `TextField`, `CheckBox`, `Tabs`, `List`, `Table` (`Column`, `SortOrder`, a virtual `RowSource` such as
  `VecRows`), `Tree` (`TreeNode`), `ProgressBar` and `StatusLine` (`StatusLevel`). Everything draws with a neutral
  built-in `Theme` that needs no content package. The shell has no file picker; a host may supply a `Picker`
  (`PickRequest`, `PickKind`, `FileFilter`, `PickButton`). `Context`, `FrameOutput` and `HeadlessPlatform` run frames
  without a window; `Rect` and `WidgetId` are the shared geometry and widget identity.
- Viewport panes (ENG-162): a `ViewportPane` (`resize`, `input` with `ViewportInput` and `PointerButton`, `render`
  into a `ViewportTarget`) draws into its own texture, sized to the pane, which the shell shows. `ViewportTarget`
  carries the window's `cs_render::GpuDevice` (`gpu`) with its `device` and `queue`, the frame's encoder, the pane's
  view, format and size. `Viewports` holds the panes (`add`, `pane_mut`, and `get`/`get_mut` to reach a pane by its
  type); `Viewports::render` takes the `GpuDevice`. Pane textures can be copied from (`COPY_SRC`).
  `SolidColourPane` is the smallest pane.
- `ViewerPane` (ENG-160 in the shell): a viewport pane around the `cs-viewer` library's
  `cs_viewer::viewport::Viewport`. `ViewerPane::new(ViewportConfig)` creates the viewport on the window's device for
  the pane texture's format on its first frame (`ViewerPane::with_viewport` takes one the host made); `set_subject`,
  `viewport`, `viewport_mut` (for the camera, the resolution and `reload`), `state`, `error` and `frames` serve the
  host. Each frame the pane loads, advances and draws its subject at the pane's size. Input moves the camera as the
  `cs-viewer` program does, through `CameraDrag` and `CameraMove`: a left or right drag orbits
  (`ORBIT_RADIANS_PER_PIXEL`), a middle drag pans, the wheel zooms.
- The shell never blocks its frame on the host's picker (ENG-162): `PickButton` and `Ui::pick` ask the host's
  `Picker` on a thread of their own (`picker::PICK_THREAD`) and the chosen path arrives in a later frame. Breaking:
  `Ui::pick` returns `Option<PendingPick>` (poll it with `PendingPick::take`; `None` without a picker or while a
  pick is open) instead of the path; `Context::set_picker` and `ShellConfig::picker` take
  `Box<dyn Picker + Send>`. `PickButton::show` returns the path in the frame that finds the answer; while a pick is
  open the button is disabled, its label ends in `PickButton::WAITING`, and a second press asks nothing
  (`PickButton::is_waiting`). New: `PendingPick` (`take`, `is_waiting`), `Ui::picking`.
- Frame timer (ENG-162): the shell times each frame by part (`FrameTimes`: `total`, `layout`, `host`, `viewports`,
  `drawing`) and logs a warning for a frame longer than a threshold, `DEFAULT_FRAME_THRESHOLD` (100 ms) unless the
  host sets `ShellConfig::frame_threshold`, `Context::set_frame_threshold` or `Ui::set_frame_threshold`. The host
  reads `Context::frame_threshold`, `Context::last_frame_times`, `Context::slow_frames`, `Context::last_slow_frame`
  and `Ui::last_frame_times`; a host running frames itself ends each with `Context::end_frame` (or the next frame
  does). Code that builds `ShellConfig` with a struct literal must set `frame_threshold`.
