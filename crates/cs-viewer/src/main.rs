//! Asset and zone viewer for Crescent Siege developers and artists.
//!
//! Opens a verified or development (`--unsigned`) content release through `cs-pack-core`,
//! provides an `egui` asset browser with kind grouping and search, orbit and free-fly cameras
//! in ARCH-111 coordinates with TOML save/load, and renders meshes, shapes and characters.
//! The program is one user of the `cs_viewer` library, whose viewport draws each subject.

fn main() -> std::process::ExitCode {
    cs_viewer::cli::main()
}
