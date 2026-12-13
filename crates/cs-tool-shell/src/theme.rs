//! The neutral built-in theme (ENG-162): colours, sizes and a font, all defined in code, so the shell
//! needs no content package.

use std::{collections::BTreeMap, sync::Arc};

use cs_formats::{
    font::roles::{DEFAULT_ROLE, Face, FontRole, FontRoles, Mode, Shaping, SizeBasis},
    layout::Font,
};
use cs_ui::text::{TextEngine, TextError};

/// The built-in user interface font: Noto Sans, under the SIL Open Font License 1.1. The same file
/// ships with the launcher; its licence and source are in `crates/cs-launcher/fonts`.
pub static BUILT_IN_FONT: &[u8] = include_bytes!("../../cs-launcher/fonts/NotoSans.ttf");

/// The asset ID the shell gives its font inside the text engine. It names no package file.
pub const FONT_ASSET: &str = "tool-shell/ui.ttf";

/// Packed ARGB colours of the theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colours {
    /// The window behind every pane.
    pub background: u32,
    /// A pane's own background.
    pub panel: u32,
    /// Every other row of lists and tables.
    pub panel_alt: u32,
    /// Outlines of controls.
    pub border: u32,
    pub text: u32,
    /// Placeholders and secondary text.
    pub text_dim: u32,
    pub text_disabled: u32,
    /// Focus outlines, check marks and progress fill.
    pub accent: u32,
    /// Buttons and other clickable surfaces.
    pub control: u32,
    pub control_hover: u32,
    pub control_pressed: u32,
    /// Text field backgrounds.
    pub field: u32,
    /// Selected rows and selected text.
    pub selection: u32,
    /// Pane dividers.
    pub divider: u32,
    pub divider_active: u32,
    /// Progress and scroll tracks.
    pub track: u32,
    /// Table headers and the tab strip.
    pub header: u32,
    /// The status line.
    pub status: u32,
}

/// Sizes in logical pixels; the shell multiplies them by the UI scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// Height of buttons, fields, list rows and table rows.
    pub row_height: f32,
    /// Space between a control's edge and its text.
    pub padding: f32,
    /// Thickness of pane dividers.
    pub divider: f32,
    /// Side of a check box.
    pub check_size: f32,
    /// Width of a scroll bar.
    pub scrollbar: f32,
    /// Indent of one tree level.
    pub indent: f32,
    /// Smallest size of a pane along a split.
    pub min_pane: f32,
}

/// Colours, sizes and the font the shell draws with.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub colours: Colours,
    pub metrics: Metrics,
    /// The font every widget uses: the `ui` role, with its size in points (STR-025 turns points
    /// into pixels at the UI scale).
    pub font: Font,
}

impl Default for Theme {
    fn default() -> Self {
        Self::neutral()
    }
}

impl Theme {
    /// A neutral dark grey theme with a blue accent.
    #[must_use]
    pub fn neutral() -> Self {
        let metrics = Metrics {
            row_height: 22.0,
            padding: 6.0,
            divider: 4.0,
            check_size: 14.0,
            scrollbar: 10.0,
            indent: 16.0,
            min_pane: 40.0,
        };
        Self {
            colours: Colours {
                background: 0xff1e_1e1e,
                panel: 0xff25_2526,
                panel_alt: 0xff2a_2a2b,
                border: 0xff45_4545,
                text: 0xffdc_dcdc,
                text_dim: 0xff96_9696,
                text_disabled: 0xff6a_6a6a,
                accent: 0xff3c_8ce6,
                control: 0xff3a_3a3c,
                control_hover: 0xff46_4649,
                control_pressed: 0xff2c_2c2e,
                field: 0xff1a_1a1a,
                selection: 0xff26_4f78,
                divider: 0xff33_3333,
                divider_active: 0xff3c_8ce6,
                track: 0xff33_3335,
                header: 0xff30_3032,
                status: 0xff00_5a9e,
            },
            font: Font {
                role: DEFAULT_ROLE.to_owned(),
                size: 10.0,
                bold: false,
                italic: false,
            },
            metrics,
        }
    }

    /// The font roles of the shell: one `ui` role on [`FONT_ASSET`].
    #[must_use]
    pub fn font_roles() -> FontRoles {
        let role = FontRole {
            regular: Face {
                asset: FONT_ASSET.to_owned(),
                index: 0,
            },
            bold: None,
            italic: None,
            bold_italic: None,
            fallback: Vec::new(),
            size: 10.0,
            size_basis: SizeBasis::Em,
            shaping: Shaping::Full,
            clip_to_cell: false,
            mode: Mode::Smooth,
            outline: None,
            shadow: None,
        };
        FontRoles {
            roles: BTreeMap::from([(DEFAULT_ROLE.to_owned(), role)]),
        }
    }

    /// A text engine on the built-in font.
    pub fn text_engine() -> Result<TextEngine, TextError> {
        Self::text_engine_with(Arc::from(BUILT_IN_FONT))
    }

    /// A text engine on a font the host supplies (TrueType or OpenType bytes).
    pub fn text_engine_with(font: Arc<[u8]>) -> Result<TextEngine, TextError> {
        TextEngine::new(Self::font_roles(), |asset| {
            (asset == FONT_ASSET).then(|| font.clone())
        })
    }
}
