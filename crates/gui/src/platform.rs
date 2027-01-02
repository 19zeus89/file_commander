//! What Windows 11 adds to a window: the Mica backdrop and a dark title bar.

#[cfg(windows)]
mod imp {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::OnceLock;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
    };
    use windows_sys::Win32::UI::Controls::MARGINS;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, GetForegroundWindow, GetWindowLongPtrW, GetWindowPlacement, SetWindowPlacement, GWL_STYLE,
        SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WM_NCACTIVATE, WM_NCDESTROY, WM_SETTINGCHANGE, WS_CAPTION, WS_SYSMENU,
    };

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

    /// Has the signs of the buttons in a title bar.
    pub fn symbol_font() -> &'static str {
        if build() >= 22000 { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" }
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

    thread_local! {
        static BEFORE: Cell<Option<WINDOWPLACEMENT>> = const { Cell::new(None) };
    }

    /// The window library loses the usual size of a maximized window when it fills
    /// the screen: afterwards the window could not be made smaller again.
    pub fn full_screen(window: &slint::Window, on: bool) {
        if on {
            let mut place = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            // SAFETY: the structure is ours and has its size set.
            let known = unsafe { GetWindowPlacement(handle(window) as HWND, &mut place) } != 0;
            BEFORE.set(Some(place).filter(|p| known && p.showCmd == SW_SHOWMAXIMIZED as u32));
        }
        window.set_fullscreen(on);
        if let Some(place) = if on { None } else { BEFORE.take() } {
            put_back(handle(window), place, 100);
        }
    }

    /// As soon as the window has its frame again.
    fn put_back(window: isize, place: WINDOWPLACEMENT, tries: u32) {
        slint::Timer::single_shot(Duration::from_millis(10), move || {
            // SAFETY: a window that is gone only makes the functions fail.
            unsafe {
                if GetWindowLongPtrW(window as HWND, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION {
                    SetWindowPlacement(window as HWND, &place);
                } else if tries > 0 {
                    put_back(window, place, tries - 1);
                }
            }
        });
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

    /// Brings the window back when the console of a command has gone. Nothing
    /// happens if the user has gone to another program meanwhile.
    pub fn return_after(mut child: std::process::Child, window: &slint::Window) {
        use std::time::{Duration, Instant};
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, SetForegroundWindow};
        let ours = handle(window);
        if ours == 0 {
            return;
        }
        std::thread::spawn(move || {
            let start = Instant::now();
            // The console may belong to the terminal of Windows 11 and not to the
            // child, so it is the window that has come right after the start.
            let (mut console, mut last) = (0, ours);
            let mut now = || {
                // SAFETY: it has no conditions.
                let at = unsafe { GetForegroundWindow() } as isize;
                if at != 0 {
                    last = at;
                    if console == 0 && at != ours && start.elapsed() < Duration::from_secs(3) {
                        console = at;
                    }
                }
                (console, last)
            };
            while matches!(child.try_wait(), Ok(None)) {
                now();
                std::thread::sleep(Duration::from_millis(60));
            }
            let (console, last) = now();
            // The window goes a little later than the process.
            for _ in 0..20 {
                // SAFETY: handles that may be gone already are what is asked for.
                let gone = unsafe { IsWindow(console as HWND) } == 0;
                if console == 0 || last != console {
                    return;
                }
                if gone {
                    // SAFETY: the same.
                    unsafe {
                        if IsIconic(ours as HWND) == 0 {
                            SetForegroundWindow(ours as HWND);
                        }
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }

    /// Before Windows 11 only the background of the title bar changes at once. The
    /// name and the buttons keep their colour until the window becomes active or
    /// not: white ones cannot be seen on white.
    fn colour_title(hwnd: HWND, dark: bool) {
        /// The number before Windows 10 2004.
        const OLDER: i32 = 19;
        if !set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, dark as u32) {
            set(hwnd, OLDER, dark as u32);
        }
        // SAFETY: a window that is gone only makes the functions fail.
        unsafe {
            // The own title bar of the main window has no menu.
            if !has_mica() && GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_SYSMENU != 0 {
                let active = GetForegroundWindow() == hwnd;
                // Not sent to the window: it would believe that it has lost the focus.
                for on in [!active, active] {
                    DefWindowProcW(hwnd, WM_NCACTIVATE, on as WPARAM, 0);
                }
            }
        }
    }

    type IsDark = Rc<dyn Fn() -> Option<bool>>;

    thread_local! {
        static TITLES: RefCell<HashMap<isize, IsDark>> = RefCell::default();
    }

    /// The window library gives the title bar the colour of the system at every
    /// message about the settings of it, whatever has been chosen in the program.
    pub fn keep_title(window: &slint::Window, dark: impl Fn() -> Option<bool> + 'static) {
        let window = handle(window);
        TITLES.with(|t| t.borrow_mut().insert(window, Rc::new(dark)));
        // SAFETY: the window belongs to this thread, the function lives as long as the
        // program. It is installed once, however often this is called.
        unsafe { SetWindowSubclass(window as HWND, Some(settings), 2, 0) };
    }

    unsafe extern "system" fn settings(window: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
        let number = window as isize;
        match msg {
            WM_SETTINGCHANGE => {
                // Another theme of the system is known to the window only then.
                let _ = slint::invoke_from_event_loop(move || {
                    let dark = TITLES.with(|t| t.borrow().get(&number).cloned());
                    if let Some(dark) = dark.and_then(|d| d()) {
                        colour_title(number as HWND, dark);
                    }
                });
            }
            WM_NCDESTROY => {
                let _ = TITLES.try_with(|t| t.borrow_mut().remove(&number));
            }
            _ => {}
        }
        // SAFETY: the arguments go on as they have come.
        unsafe { DefSubclassProc(window, msg, w, l) }
    }

    /// `None` when the window does not exist yet, false when it has to draw its
    /// own background.
    pub fn style_window(window: &slint::Window, dark: bool) -> Option<bool> {
        let handle = window.window_handle();
        let RawWindowHandle::Win32(h) = handle.window_handle().ok()?.as_raw() else {
            return Some(false);
        };
        let hwnd = h.hwnd.get() as HWND;
        colour_title(hwnd, dark);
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

    pub fn keep_title(_: &slint::Window, _: impl Fn() -> Option<bool> + 'static) {}

    pub fn full_screen(window: &slint::Window, on: bool) {
        window.set_fullscreen(on);
    }

    pub fn return_after(_: std::process::Child, _: &slint::Window) {}

    pub fn style_window(_: &slint::Window, _: bool) -> Option<bool> {
        Some(false)
    }
}

pub use imp::*;
