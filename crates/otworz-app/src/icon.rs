//! The icon of the application (ADR-0023). The pictures are in `icons/`, made from
//! `icons/otworz.png`.
//!
//! Windows takes its icon from the executable, where `build.rs` puts `icons/otworz.ico`.
//! macOS and X11 get it here, at run time.

/// In the Dock and the app switcher. An application bundle would name its icon in its
/// `Info.plist`, but `otworz` runs without one, so it sets the icon when it starts.
pub fn show_in_dock() {
    // Tests run many applications in one process, and need no Dock.
    #[cfg(all(target_os = "macos", not(test)))]
    {
        use objc2::AllocAnyThread;
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSImage};
        use objc2_foundation::NSData;

        /// 512 pixels: the Dock draws icons at most 256 points large, at two pixels a point.
        const DOCK: &[u8] = include_bytes!("../icons/otworz-512.png");
        let Some(main_thread) = MainThreadMarker::new() else {
            return; // only the main thread may change the application
        };
        // Decoded when the Dock draws it, not here.
        let Some(image) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(DOCK)) else {
            return;
        };
        #[allow(unsafe_code)]
        fn set(application: &NSApplication, image: &NSImage) {
            // SAFETY: `application` came with a `MainThreadMarker`, so this runs on the main
            // thread, and the image is not `None`, which AppKit may not allow.
            unsafe { application.setApplicationIconImage(Some(image)) };
        }
        set(&NSApplication::sharedApplication(main_thread), &image);
    }
}

/// For the windows on X11. Wayland takes icons from the desktop file of the `app_id`.
#[cfg(target_os = "linux")]
pub fn for_window() -> Option<std::sync::Arc<image::RgbaImage>> {
    /// 128 by 128 pixels, RGBA, not compressed: nothing to decode at start.
    const WINDOW: &[u8] = include_bytes!("../icons/otworz-128.rgba");
    image::RgbaImage::from_raw(128, 128, WINDOW.to_vec()).map(std::sync::Arc::new)
}

#[cfg(test)]
mod tests {
    // The Dock, the taskbar and X11 cannot be looked at from a test. What can go wrong
    // here is a picture of the wrong kind or size, which these show on every OS.
    // covers: FR-UI-11

    fn be32(bytes: &[u8]) -> u32 {
        u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    #[test]
    fn the_dock_icon_is_a_512_pixel_png() {
        let png: &[u8] = include_bytes!("../icons/otworz-512.png");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!((be32(&png[16..]), be32(&png[20..])), (512, 512));
    }

    #[test]
    fn the_window_icon_is_128_pixels_of_rgba() {
        let rgba: &[u8] = include_bytes!("../icons/otworz-128.rgba");
        assert_eq!(rgba.len(), 128 * 128 * 4);
    }

    #[test]
    fn the_executable_icon_is_an_ico_with_pictures() {
        let ico: &[u8] = include_bytes!("../icons/otworz.ico");
        // ICONDIR: reserved 0, type 1 (icon), then the number of pictures.
        assert_eq!(&ico[..4], [0, 0, 1, 0]);
        assert!(u16::from_le_bytes([ico[4], ico[5]]) > 0);
        let rc = include_str!("../icons/otworz.rc");
        assert!(rc.contains("otworz.ico"), "{rc}");
    }
}
