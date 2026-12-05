fn main() -> gtk::glib::ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    minimal_media::app::run()
}
