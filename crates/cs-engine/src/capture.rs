//! Shared capture manifests and TST-010 image comparison.
//!
//! [`model::parse`] reads and validates REF-010 manifests. [`images`] compares
//! rendered and reference frames over every pixel, within the manifest's tolerance (Q-1978).

pub mod front;
pub mod images;
pub mod model;
pub mod world;
