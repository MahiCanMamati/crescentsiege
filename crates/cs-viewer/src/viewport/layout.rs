//! Layout subjects (ENG-160): registry windows laid out and drawn with the engine's UI system, as the layout
//! previews draw them, with no game state: every control shows its layout defaults.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use cs_engine::assets::read_kind;
use cs_formats::layout::registry::{self, WindowRegistry};
use cs_formats::layout::{Layout, WindowStyle};
use cs_pack_core::{AssetId, AssetIdError, AssetKind, Resolver};
use cs_platform::window::PixelSize;
use cs_profile::Profile;
use cs_profile::engine::hud::WindowRole;
use cs_profile::engine::items_ui::{HotkeyLayout, Rows, WindowBindings};
use cs_profile::engine::skills_ui::{self, hotkey_bar};
use cs_profile::engine::ui_bindings;
use cs_render::ui::{PreparedUi, UiRenderer};
use cs_render::{GpuDevice, RenderOptions, RenderSettings, TextureCache};
use cs_ui::NodeId;
use cs_ui::controls::Controls;
use cs_ui::draw::UiDrawList;
use cs_ui::placement::UiScale;
use cs_ui::tree::UiTree;
use cs_ui::windows::WindowManager;

use super::progress::{LoadStep, Progress};
use super::{ViewportError, load_error};
use crate::layouts;

/// What a layout subject reads its package and draws with.
pub(super) struct Context<'a> {
    pub gpu: &'a GpuDevice,
    pub options: RenderOptions,
    pub settings: &'a RenderSettings,
    pub resolver: &'a Arc<Resolver>,
    pub profile: &'a Profile,
    pub size: PixelSize,
    /// Where the load reports the assets it reads and the textures it waits for (Q-1855).
    pub progress: Option<&'a Progress>,
}

impl Context<'_> {
    fn report(&self, asset: &AssetId) {
        if let Some(progress) = self.progress {
            progress.report(LoadStep::Subject { asset: asset.clone() });
        }
    }
}

/// The window registry's asset ID: the first asset a layout subject reads.
pub(super) fn registry_id() -> Result<AssetId, AssetIdError> {
    registry::ASSET_ID.parse()
}

/// The registry windows a layout subject draws.
pub(super) enum Windows<'a> {
    One(&'a str),
    /// The HUD windows (HUD-001) the registry names, but templates, which only run-time copies are made from: with
    /// `all`, every one, the `hides_others` windows first; otherwise the world-entry set `cs-client` shows with no
    /// input (ENG-160, Q-2220, Q-2226).
    Hud {
        all: bool,
    },
    /// The windows a front-end screen shows (GST-010) that the registry names, by the screen's ID (GST-001).
    Screen(&'a str),
}

/// The HUD roles a HUD subject draws: every role with `all`; otherwise the client's own world-entry set, taken from
/// the code its world entry uses so the two can't drift (ENG-160, Q-2220). The preview has no zone, so it draws the
/// minimap as an entry into a zone with a map would (HUD-150).
pub(super) fn hud_roles(all: bool, profile: &Profile) -> Vec<WindowRole> {
    if all {
        WindowRole::ALL.to_vec()
    } else {
        WindowRole::entry_set(profile, true)
    }
}

/// `windows` in draw order for the `all_windows` HUD picture: the windows with the `hides_others` style (the world
/// map, help) first, behind the rest, so they cover none of them; the order is otherwise kept (ENG-160, Q-2226). The
/// style is read as `cs-client` reads it, the layout `manager` picks for `set` adding its own root styles to the
/// registry entry's (Q-2227).
// Q-2226, Q-2227
pub(super) fn hiding_windows_first(manager: &WindowManager, set: u32, windows: &[String]) -> Vec<String> {
    let (mut first, rest): (Vec<String>, Vec<String>) = windows
        .iter()
        .cloned()
        .partition(|name| manager.preview_has_style(name, set, WindowStyle::HidesOthers));
    first.extend(rest);
    first
}

/// What world entry gives a HUD window that needs no game data (ENG-160, Q-2226): the hot-key bar shows only the
/// group of its start layout (SKC-036), chosen and hidden by the code `cs-client` runs the bar with.
struct EntryState {
    bindings: WindowBindings,
    layouts: Vec<HotkeyLayout>,
    start: u8,
}

impl EntryState {
    fn new(profile: &Profile) -> Self {
        let layouts = Rows::from_profile(profile).hotkey_layouts;
        Self {
            bindings: hotkey_bar::bindings(profile),
            start: hotkey_bar::start_layout(profile, &layouts),
            layouts,
        }
    }

    /// Sets window `name`'s tree, placed by `manager`, to its world-entry state: the hot-key bar's start group
    /// shown, the others hidden, and an anchored bar placed on the shown group as world entry places it (Q-2227).
    // Q-2226, Q-2227
    fn apply(&self, manager: &WindowManager, name: &str, tree: &mut UiTree) {
        if name != skills_ui::Window::Hotkeys.name() {
            return;
        }
        let groups = hotkey_bar::layout_groups(&BindingTree(tree), &self.bindings, &self.layouts, self.start);
        for group in &groups {
            tree.set_hidden(group.node, group.hidden);
        }
        if let Some(shown) = groups
            .iter()
            .find(|group| group.layout == usize::from(self.start))
        {
            manager.anchor_preview_group(name, tree, shown.node);
        }
    }
}

/// A window tree as the profile's control lookups read it.
struct BindingTree<'a>(&'a UiTree);

impl ui_bindings::Tree for BindingTree<'_> {
    type Id = NodeId;

    fn root(&self) -> Option<NodeId> {
        self.0.root()
    }

    fn node(&self, id: NodeId) -> Option<ui_bindings::Node<'_, NodeId>> {
        let node = self.0.node(id)?;
        Some(ui_bindings::Node {
            control_id: &node.control_id,
            kind: &node.kind,
            children: node.children(),
        })
    }
}

/// The front-end screens (GST-001) and the windows each shows when it starts (GST-010). Overlays a screen opens on a
/// player's action, entries made per world from a server's list and message boxes are left out; the loading screen
/// also shows the windows `profile/front/loading.toml`'s variants name.
const SCREEN_WINDOWS: [(&str, &[&str]); 5] = [
    ("splash", &["splash"]),
    ("login", &["login"]),
    ("nation_select", &["nation_select"]),
    ("character_select", &["character_select"]),
    ("loading", &["loading"]),
];

/// The windows front-end screen `screen` shows, by registry name; `None` for an unknown screen.
fn screen_windows(screen: &str, profile: &Profile) -> Option<Vec<String>> {
    let (_, windows) = SCREEN_WINDOWS.iter().find(|(name, _)| *name == screen)?;
    let mut windows: Vec<String> = windows.iter().map(|name| (*name).to_owned()).collect();
    if screen == "loading" {
        let variants = profile
            .structured_file(cs_profile::engine::front::LOADING_FILE)
            .and_then(|doc| doc.get("variants"))
            .and_then(toml::Value::as_array);
        for window in variants
            .into_iter()
            .flatten()
            .filter_map(|variant| variant.get("window").and_then(toml::Value::as_str))
        {
            if !windows.iter().any(|name| name == window) {
                windows.push(window.to_owned());
            }
        }
    }
    Some(windows)
}

pub(super) struct LayoutScene {
    registry: WindowRegistry,
    /// The windows the subject draws, in the order it lists them.
    windows: Vec<String>,
    /// `windows` in the order last drawn: for the whole HUD set, the `hides_others` windows first (Q-2226).
    drawn: Vec<String>,
    /// Whether the `hides_others` windows are drawn first (the whole HUD set).
    hiding_first: bool,
    set: u32,
    scale: UiScale,
    layouts: BTreeMap<String, Layout>,
    /// The HUD subject's world-entry window state; `None` for other subjects, whose controls show their layout
    /// defaults.
    entry: Option<EntryState>,
    controls: Controls,
    ui: UiRenderer,
    textures: TextureCache,
    /// The size the draw list was laid out at.
    size: PixelSize,
    list: UiDrawList,
    views: HashMap<String, wgpu::TextureView>,
}

impl LayoutScene {
    pub(super) fn load(
        context: Context<'_>,
        windows: Windows<'_>,
        set: Option<u32>,
        ui_scale: Option<f64>,
    ) -> Result<Self, ViewportError> {
        let registry_id = registry_id().map_err(|error| ViewportError::Load(error.to_string()))?;
        context.report(&registry_id);
        if context.resolver.get(&registry_id).is_none() {
            return Err(ViewportError::Missing(format!(
                "{} is not in the package",
                registry::ASSET_ID
            )));
        }
        let bytes = read_kind(context.resolver, &registry_id, AssetKind::Profile).map_err(load_error)?;
        let registry = registry::read(&bytes).map_err(|error| ViewportError::Load(error.to_string()))?;
        let entry = matches!(windows, Windows::Hud { .. }).then(|| EntryState::new(context.profile));
        let mut hiding_first = false;
        let windows: Vec<String> = match windows {
            Windows::One(name) => {
                if !registry.contains_key(name) {
                    return Err(ViewportError::Missing(format!(
                        "window {name} is not in the window registry"
                    )));
                }
                vec![name.to_owned()]
            }
            Windows::Hud { all } => {
                let windows = hud_roles(all, context.profile)
                    .into_iter()
                    .map(|role| role.name())
                    .filter(|name| registry.get(*name).is_some_and(|window| !window.template))
                    .map(str::to_owned)
                    .collect();
                if all {
                    hiding_first = true;
                }
                windows
            }
            Windows::Screen(screen) => {
                let windows = screen_windows(screen, context.profile)
                    .ok_or_else(|| ViewportError::Missing(format!("unknown front-end screen {screen}")))?;
                let windows: Vec<String> = windows
                    .into_iter()
                    .filter(|name| registry.get(name).is_some_and(|window| !window.template))
                    .collect();
                if windows.is_empty() {
                    return Err(ViewportError::Missing(format!(
                        "the window registry names no window of front-end screen {screen}"
                    )));
                }
                windows
            }
        };
        if windows.is_empty() {
            return Err(ViewportError::Missing(
                "the window registry names no HUD window".to_owned(),
            ));
        }
        let mut layouts = BTreeMap::new();
        for name in &windows {
            let Some(window) = registry.get(name) else {
                continue;
            };
            for id in layouts::layout_ids(window) {
                let parsed = id
                    .parse()
                    .map_err(|error: cs_pack_core::AssetIdError| ViewportError::Load(error.to_string()))?;
                if context.resolver.get(&parsed).is_none() {
                    return Err(ViewportError::Missing(format!("{id} is not in the package")));
                }
                context.report(&parsed);
                let layout = layouts::load_layout(context.resolver, id)
                    .map_err(|error| ViewportError::Load(format!("{id}: {error}")))?;
                layouts.insert(id.to_owned(), layout);
            }
        }
        let controls = layouts::layout_controls(context.resolver, context.profile).map_err(load_error)?;
        let ui = UiRenderer::new(context.gpu, context.options)
            .map_err(|error| ViewportError::Render(error.to_string()))?;
        let mut textures = layouts::ui_texture_cache(
            context.gpu,
            context.options,
            context.settings,
            Arc::clone(context.resolver),
        )
        .map_err(load_error)?;
        if let Some(progress) = context.progress {
            progress.observe(&mut textures);
        }
        let mut scene = Self {
            registry,
            drawn: windows.clone(),
            windows,
            hiding_first,
            set: set.unwrap_or_else(|| layouts::default_set(context.profile)),
            scale: layouts::ui_scale(context.profile, ui_scale),
            layouts,
            entry,
            controls,
            ui,
            textures,
            size: context.size,
            list: UiDrawList::default(),
            views: HashMap::new(),
        };
        scene.lay_out(context.size)?;
        // A later lay-out (a new size) runs on the host's thread, where nothing reads this load's step.
        Progress::unobserve(&mut scene.textures);
        Ok(scene)
    }

    /// A window manager for a target of `size` holding the subject's layouts.
    fn manager(&self, size: PixelSize) -> Result<WindowManager, ViewportError> {
        let mut manager = WindowManager::new(self.registry.clone(), [size.width, size.height], self.scale)
            .map_err(|error| ViewportError::Load(error.to_string()))?;
        for (id, layout) in &self.layouts {
            manager.insert_layout(id.clone(), layout.clone());
        }
        Ok(manager)
    }

    /// Window `name`'s tree as the subject draws it, placed by `manager`; `None` with no layout for the set.
    fn window_tree(&self, manager: &WindowManager, name: &str) -> Option<UiTree> {
        let (_, mut tree) = manager.preview_tree(name, self.set)?;
        if let Some(entry) = &self.entry {
            entry.apply(manager, name, &mut tree);
        }
        Some(tree)
    }

    /// Window `name`'s tree as last drawn, for tests to read its nodes.
    #[cfg(all(test, feature = "gpu"))]
    pub(super) fn drawn_tree(&self, name: &str) -> Option<UiTree> {
        let manager = self.manager(self.size).ok()?;
        self.window_tree(&manager, name)
    }

    /// Places the windows for a target of `size` and records their draw list, with their textures loaded.
    fn lay_out(&mut self, size: PixelSize) -> Result<(), ViewportError> {
        let manager = self.manager(size)?;
        let order = if self.hiding_first {
            hiding_windows_first(&manager, self.set, &self.windows)
        } else {
            self.windows.clone()
        };
        let mut list = UiDrawList::default();
        let mut drawn = 0;
        for name in &order {
            let Some(tree) = self.window_tree(&manager, name) else {
                continue;
            };
            self.controls
                .draw_layout(&tree, &mut list)
                .map_err(|error| ViewportError::Load(format!("window {name}: {error}")))?;
            drawn += 1;
        }
        if drawn == 0 {
            return Err(ViewportError::Missing(format!(
                "no window of the subject has a layout for set {}",
                self.set
            )));
        }
        let views = layouts::ui_texture_views(&mut self.textures, &list)
            .map_err(load_error)?
            .into_iter()
            .map(|(id, view)| (id.to_owned(), view))
            .collect();
        self.views = views;
        self.list = list;
        self.size = size;
        self.drawn = order;
        Ok(())
    }

    /// The window registry the subject reads, for tests.
    #[cfg(all(test, feature = "gpu"))]
    pub(super) fn registry(&self) -> &WindowRegistry {
        &self.registry
    }

    /// The registry windows this subject draws, by name in draw order.
    pub(super) fn window_names(&self) -> &[String] {
        &self.drawn
    }

    /// The windows' UI draw for a target of `size`, laid out again when the size changed.
    pub(super) fn prepare(&mut self, size: PixelSize) -> Result<PreparedUi, ViewportError> {
        if size != self.size {
            self.lay_out(size)?;
        }
        let views = &self.views;
        self.ui
            .prepare(size, &self.list, |id| views.get(id).cloned())
            .map_err(|error| ViewportError::Render(error.to_string()))
    }
}
