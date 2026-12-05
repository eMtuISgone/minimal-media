//! Core modules for Minimal Media.
//!
//! The GTK application, mixed-media library, image viewer and GStreamer
//! playback spike are implemented. Trimming and image editing remain behind
//! their Cargo feature gates until their corresponding milestones.

pub mod app;
pub mod image;
pub mod library;

#[cfg(feature = "playback")]
pub mod playback;

#[cfg(feature = "trim")]
pub mod trim;
