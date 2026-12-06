//! GStreamer audio and video playback engine and player UI.

mod session;
mod view;

pub(crate) use session::initialize_gstreamer;
pub use view::PlayerView;
