//! What Windows 11 adds to a window: the Mica backdrop and a dark title bar.

#[cfg(windows)]
mod imp {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
    };
    use windows_sys::Win32::UI::Controls::MARGINS;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus};

    /// First build that has DWMWA_SYSTEMBACKDROP_TYPE (Windows 11 22H2).
    const MICA_BUILD: u32 = 22621;
    const MAIN_WINDOW: u32 = 2;

    fn build() -> u32 {
        #[repr(C)]
        struct Version {
            size: u32,
            major: u32,
            minor: u32,
            build: u32,
            platform: u32,
            text: [u16; 128],
        }
        windows_link::link!("ntdll.dll" "system" fn RtlGetVersion(v: *mut Version) -> i32);
        let mut v = Version {
            size: std::mem::size_of::<Version>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            text: [0; 128],
        };
        // SAFETY: the structure has the documented layout and its size is set.
        unsafe { RtlGetVersion(&mut v) };
        v.build
    }

    pub fn has_mica() -> bool {
        static MICA: OnceLock<bool> = OnceLock::new();
        *MICA.get_or_init(|| {
            build() >= MICA_BUILD && std::env::var_os("COMMANDER_NO_MICA").is_none()
        })
    }

    /// The font of Windows 11 and the one before it.
    pub fn ui_font() -> &'static str {
        if build() >= 22000 { "Segoe UI Variable Text" } else { "Segoe UI" }
    }

    /// Variable Segoe has no italics, the usual one does.
    pub fn italic_font() -> &'static str {
        "Segoe UI"
    }

    pub fn mono_font() -> &'static str {
        "Consolas"
    }

    fn set(hwnd: HWND, attribute: i32, value: u32) -> bool {
        // SAFETY: the handle is alive, the value is a 32-bit number as documented.
        unsafe {
            DwmSetWindowAttribute(hwnd, attribute as u32, (&raw const value).cast(), 4) >= 0
        }
    }

    /// The window for the dialogs of the system, 0 if there is none.
    pub fn handle(window: &slint::Window) -> isize {
        let handle = window.window_handle();
        let raw = handle.window_handle().map(|h| h.as_raw());
        if let Ok(RawWindowHandle::Win32(h)) = raw { h.hwnd.get() } else { 0 }
    }

    /// A window that appears behind another program becomes the active one of ours,
    /// but gets no keyboard focus, not even after a click. Windows sends F4 to such
    /// a window like Alt+F4, and it would be lost. Other programs do not lose their
    /// focus here.
    pub fn take_keys(window: &slint::Window) {
        let hwnd = handle(window) as HWND;
        // SAFETY: the handle is alive or null, which is checked.
        unsafe {
            if !hwnd.is_null() && GetActiveWindow() == hwnd && GetFocus().is_null() {
                SetFocus(hwnd);
            }
        }
    }

    /// `None` when the window does not exist yet, false when it has to draw its
    /// own background.
    pub fn style_window(window: &slint::Window, dark: bool) -> Option<bool> {
        let handle = window.window_handle();
        let RawWindowHandle::Win32(h) = handle.window_handle().ok()?.as_raw() else {
            return Some(false);
        };
        let hwnd = h.hwnd.get() as HWND;
        set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, dark as u32);
        if has_mica() {
            // The backdrop is drawn only behind the frame, so the frame covers
            // the whole window.
            let all = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            // SAFETY: the handle is alive.
            let framed = unsafe { DwmExtendFrameIntoClientArea(hwnd, &all) } >= 0;
            return Some(framed && set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, MAIN_WINDOW));
        }
        Some(false)
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn has_mica() -> bool {
        false
    }

    pub fn ui_font() -> &'static str {
        ""
    }

    pub fn italic_font() -> &'static str {
        ui_font()
    }

    pub fn mono_font() -> &'static str {
        if cfg!(target_os = "macos") { "Menlo" } else { "DejaVu Sans Mono" }
    }

    pub fn handle(_: &slint::Window) -> isize {
        0
    }

    pub fn take_keys(_: &slint::Window) {}

    pub fn style_window(_: &slint::Window, _: bool) -> Option<bool> {
        Some(false)
    }
}

pub use imp::*;
