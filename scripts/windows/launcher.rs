//! Start the packaged application without changing the user's environment.
#![windows_subsystem = "windows"]

use std::{env, io, process::Command};

fn main() -> io::Result<()> {
    let exe = env::current_exe()?;
    let root = exe
        .parent()
        .ok_or_else(|| io::Error::other("Missing package directory"))?;
    let bin = root.join("bin");
    let mut paths = vec![bin.clone()];
    if let Some(path) = env::var_os("PATH") {
        paths.extend(env::split_paths(&path));
    }
    let mut app = Command::new(bin.join("mm.exe"));
    app.args(env::args_os().skip(1))
        .env("PATH", env::join_paths(paths).map_err(io::Error::other)?)
        .env("XDG_DATA_DIRS", root.join("share"))
        .env("GSETTINGS_SCHEMA_DIR", root.join("share/glib-2.0/schemas"))
        .env(
            "GDK_PIXBUF_MODULE_FILE",
            root.join("lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"),
        )
        .env("GST_PLUGIN_SYSTEM_PATH_1_0", root.join("lib/gstreamer-1.0"))
        .env(
            "GST_PLUGIN_SCANNER_1_0",
            root.join("libexec/gstreamer-1.0/gst-plugin-scanner.exe"),
        )
        .env("GST_PLUGIN_PATH_1_0", "");
    if let Some(cache) = env::var_os("LOCALAPPDATA") {
        app.env(
            "GST_REGISTRY_1_0",
            std::path::Path::new(&cache).join("MinimalMedia-gst-x64.bin"),
        );
    }
    app.spawn()?;
    Ok(())
}
