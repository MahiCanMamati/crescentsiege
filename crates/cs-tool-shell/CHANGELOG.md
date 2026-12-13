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
