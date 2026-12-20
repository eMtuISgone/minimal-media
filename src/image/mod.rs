//! Image viewing, caching, and optional annotation editing.

#[cfg(feature = "image-edit")]
pub mod edit_model;
#[cfg(feature = "image-edit")]
pub mod edit_render;
#[cfg(feature = "image-edit")]
pub mod edit_view;
mod pixels;
#[cfg(feature = "image-edit")]
pub(crate) mod privacy;
mod viewer;

#[cfg(feature = "image-edit")]
pub use edit_view::ImageEditor;
pub use viewer::ImageViewer;
