//! The engine's embeddable viewer (ENG-160 to ENG-163) and the `cs-viewer` program built on it.
//!
//! A host opens a package ([`package::open_folder`], [`package::open_verified`] or [`package::open_unsigned`]),
//! creates a [`viewport::Viewport`] on its own GPU device and draws one subject of the package into a rectangle of
//! its own target each frame, with the engine's renderer, UI system, animation and effects code. The `cs-viewer`
//! program is one such host. A dressed character exports to a glTF binary ([`export`], ENG-166).

/// The version of the viewport API (ENG-163): the engine crate version. The API is versioned with the engine: a tool
/// pins an engine tag, and breaking changes are named in `CHANGELOG.md` under the release.
pub const API_VERSION: &str = env!("CARGO_PKG_VERSION");

mod app;
mod args;
mod bench;
mod browser;
mod capture;
#[doc(hidden)]
pub mod cli;
mod config;
mod controller;
pub mod dressing;
pub mod export;
#[cfg(test)]
mod fixtures;
mod fly_through;
mod headless;
mod layouts;
pub mod package;
mod reload;
mod renderer;
mod shots;
mod stage;
mod stats;
mod ui;
pub mod viewport;

pub use dressing::{Dressing, dress};
pub use export::{ExportError, ExportJob, ExportPackage, ExportRequest, export_glb, spawn_export};
pub use viewport::{
    ClipStatus, EffectVisibility, LoadStep, Look, NothingDrawn, Subject, Viewport, ViewportConfig,
    ViewportError, ViewportRect, ViewportState, ZoneView,
};

#[cfg(test)]
mod tests {
    // ENG-163: the viewport API's version is the engine crate version, a semantic version a tool can pin.
    #[test]
    fn eng_163_the_api_version_is_the_engine_crate_version() {
        assert_eq!(super::API_VERSION, env!("CARGO_PKG_VERSION"));
        semver::Version::parse(super::API_VERSION).unwrap();
    }
}
