#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod memory;

fn main() -> gtk::glib::ExitCode {
    memory::configure();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    minimal_media::app::run()
}
