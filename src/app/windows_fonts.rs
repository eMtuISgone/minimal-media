//! Register portable fonts on the application's Pango map only.
use gtk::{glib::translate::ToGlibPtr, pango, prelude::*};
use std::{env, ffi::CString};

pub(super) fn load() {
    let Ok(exe) = env::current_exe() else { return };
    let Some(root) = exe.parent().and_then(|bin| bin.parent()) else {
        return;
    };
    let fonts = root.join("share/fonts/minimal-media");
    if !fonts.is_dir() {
        return;
    }
    // Pango 1.56+ is provided by UCRT64. The shared Linux build targets older Pango.
    #[link(name = "pango-1.0")]
    unsafe extern "C" {
        fn pango_font_map_add_font_file(
            map: *mut pango::ffi::PangoFontMap,
            path: *const std::ffi::c_char,
            error: *mut *mut gtk::glib::ffi::GError,
        ) -> gtk::glib::ffi::gboolean;
    }
    let map = pangocairo::FontMap::default();
    for weight in ["Regular", "Medium", "SemiBold"] {
        let path = fonts.join(format!("FiraSans-{weight}.ttf"));
        let Some(name) = path.to_str().and_then(|p| CString::new(p).ok()) else {
            continue;
        };
        // SAFETY: the map and NUL-terminated UTF-8 name outlive this synchronous
        // call. Pango accepts a null error destination.
        if unsafe {
            pango_font_map_add_font_file(map.to_glib_none().0, name.as_ptr(), std::ptr::null_mut())
        } == 0
        {
            tracing::warn!(%weight,"Failed to register portable font");
        }
    }
    if map.family("Fira Sans").is_some() {
        tracing::info!("Fira Sans available in portable font map");
    }
}
