//! Core modules for Minimal Media.
//!
//! Provides the GTK4 application shell, mixed-media directory library,
//! asynchronous image viewer, optional GStreamer audio/video playback,
//! audio/video trim editor, and non-destructive Cairo/PangoCairo image editor.

pub mod app;
#[cfg(any(feature = "image-edit", feature = "trim"))]
mod atomic_output;
pub mod image;
pub mod library;

#[cfg(feature = "playback")]
pub mod playback;

#[cfg(feature = "trim")]
pub mod trim;
