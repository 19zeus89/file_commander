//! The own title bar of the main window: the search for commands is in it. On
//! Windows the part of the frame above the window is given to the program, and the
//! system is told where the bar, its buttons and the upper edge are. So moving,
//! the menu of the window and the layouts of Windows 11 work as everywhere.
//! On Linux the window has no frame, and the library asks the system to move it.
//! On macOS the window goes up to its upper edge, under a title bar that cannot be
//! seen, and only the three buttons of the system are left there.

/// What is at a place of the title bar.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum Spot {
    /// The program itself: the field, or everything below.
    Inside,
    Edge(Side),
    Icon,
    Bar,
    /// 1: minimize, 2: maximize, 3: close
    Button(i32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum Side {
    Left,
    Middle,
    Right,
}

/// In pixels of the screen.
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Bar {
    width: i32,
    height: i32,
    /// How thick the edge is that changes the size; 0 for a maximized window.
    edge: i32,
    button: i32,
    icon: i32,
    field: (i32, i32),
    /// The list of commands is open. A click beside it has to close it.
    covered: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Bar {
    fn spot(&self, x: i32, y: i32) -> Spot {
        if y < self.edge {
            return Spot::Edge(match x {
                x if x < 2 * self.edge => Side::Left,
                x if x >= self.width - 2 * self.edge => Side::Right,
                _ => Side::Middle,
            });
        }
        if y >= self.height {
            return Spot::Inside;
        }
        let from_right = (self.width - 1 - x).max(0) / self.button.max(1);
        match from_right {
            0..=2 => Spot::Button(3 - from_right),
            _ if self.covered || (self.field.0..self.field.1).contains(&x) => Spot::Inside,
            _ if x < self.icon => Spot::Icon,
            _ => Spot::Bar,
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Bar, Side, Spot};
    use crate::app::{later, post, App};
    use slint::ComponentHandle;
    use std::cell::{Cell, RefCell};
    use std::ptr::{null, null_mut};
    use std::rc::Rc;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
    };
    use windows_sys::Win32::UI::Shell::{
        DefSubclassProc, SHAppBarMessage, SetWindowSubclass, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP,
        ABM_GETAUTOHIDEBAREX, APPBARDATA,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// As wide as in the markup.
    const BUTTON: f32 = 46.0;
    const ICON: f32 = 34.0;

    /// What the system may ask about at any moment. It is only read then: the
    /// window library may be busy.
    #[derive(Default)]
    struct State {
        on: Cell<bool>,
        ready: Cell<bool>,
        /// The height of the bar and the field in it, not scaled.
        height: Cell<f32>,
        field: Cell<(f32, f32)>,
        covered: Cell<bool>,
        over: Cell<i32>,
        down: Cell<i32>,
        zoomed: Cell<bool>,
    }

    thread_local! {
        static STATE: State = State::default();
        static WINDOW: RefCell<isize> = const { RefCell::new(0) };
    }

    fn state<T>(f: impl FnOnce(&State) -> T) -> T {
        STATE.with(f)
    }

    /// Gives the window its own title bar or takes it away.
    pub fn apply(app: &Rc<App>, on: bool) {
        app.win.set_title_symbols(crate::platform::symbol_font().into());
        app.win.set_own_title(on && !app.win.window().is_fullscreen());
        moved(app);
        install(app, on, 100);
    }

    /// The window appears some time after `show`.
    fn install(app: &Rc<App>, on: bool, tries: u32) {
        let window = crate::platform::handle(app.win.window()) as HWND;
        if window.is_null() {
            let app = Rc::downgrade(app);
            if tries > 0 {
                slint::Timer::single_shot(Duration::from_millis(10), move || {
                    // Another choice may have been made meanwhile.
                    if let Some(app) = app.upgrade().filter(|a| a.win.get_own_title() == on) {
                        install(&app, on, tries - 1);
                    }
                });
            }
            return;
        }
        if state(|s| s.on.replace(on)) == on {
            return;
        }
        // SAFETY: the window is alive and belongs to this thread, the function lives
        // as long as the program.
        unsafe {
            if !state(|s| s.ready.get()) {
                if SetWindowSubclass(window, Some(frame), 1, 0) == 0 {
                    state(|s| s.on.set(false));
                    return app.win.set_own_title(false);
                }
                state(|s| s.ready.set(true));
            }
            WINDOW.with(|w| *w.borrow_mut() = window as isize);
            // It is made at the first call, and only as long as the style below is set.
            GetSystemMenu(window, 0);
            // With the menu of the window the system would draw its own buttons under
            // ours.
            let style = GetWindowLongPtrW(window, GWL_STYLE);
            let menu = WS_SYSMENU as isize;
            SetWindowLongPtrW(window, GWL_STYLE, if on { style & !menu } else { style | menu });
            const SAME: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            SetWindowPos(window, null_mut(), 0, 0, 0, 0, SAME | SWP_FRAMECHANGED);
            let (zoomed, active) = (IsZoomed(window) != 0, GetForegroundWindow() == window);
            state(|s| s.zoomed.set(zoomed));
            app.win.set_title_maximized(zoomed);
            app.win.set_title_active(active);
        }
    }

    /// The field is at another place, or the list of commands is open.
    pub fn moved(app: &App) {
        let from = app.win.get_title_field_x();
        state(|s| {
            s.height.set(app.win.get_title_height());
            s.field.set((from, from + app.win.get_title_field_width()));
            s.covered.set(app.win.get_palette_open());
        });
    }

    /// How much higher the inside of the window is than with the usual title bar,
    /// in pixels of the screen.
    pub fn extra(_: &App) -> u32 {
        let window = WINDOW.with(|w| *w.borrow()) as HWND;
        if !state(|s| s.on.get()) {
            return 0;
        }
        let mut border = RECT::default();
        // SAFETY: the structure is ours.
        unsafe { AdjustWindowRectExForDpi(&mut border, WS_OVERLAPPEDWINDOW, 0, 0, GetDpiForWindow(window)) };
        -border.top as u32
    }

    /// The size of the window is that of its inside, without the bar.
    pub fn height(_: bool) -> u32 {
        0
    }

    /// One of the buttons, pressed by the mouse or by a program for the blind.
    pub fn button(which: i32) {
        let window = WINDOW.with(|w| *w.borrow()) as HWND;
        // SAFETY: it is allowed for any window.
        unsafe {
            let what = match which {
                1 => SC_MINIMIZE,
                2 if IsZoomed(window) != 0 => SC_RESTORE,
                2 => SC_MAXIMIZE,
                _ => SC_CLOSE,
            };
            PostMessageW(window, WM_SYSCOMMAND, what as WPARAM, 0);
        }
    }

    fn show(cell: fn(&State) -> &Cell<i32>, which: i32, tell: fn(&App, i32)) {
        if state(|s| cell(s).replace(which)) != which {
            post(move |app| tell(app, which));
        }
    }

    fn over(which: i32) {
        show(|s| &s.over, which, |app, n| app.win.set_title_over(n));
    }

    fn press(which: i32) {
        show(|s| &s.down, which, |app, n| app.win.set_title_down(n));
    }

    fn button_of(hit: WPARAM) -> i32 {
        match hit as u32 {
            HTMINBUTTON => 1,
            HTMAXBUTTON => 2,
            HTCLOSE => 3,
            _ => 0,
        }
    }

    unsafe fn edge(window: HWND) -> i32 {
        // SAFETY: only numbers are asked for.
        unsafe {
            let dpi = GetDpiForWindow(window);
            GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        }
    }

    unsafe fn hit(window: HWND, l: LPARAM) -> u32 {
        let mut at = POINT { x: l as i16 as i32, y: (l >> 16) as i16 as i32 };
        let mut inside = RECT::default();
        // SAFETY: the window is alive, the structures are ours.
        let (scale, edge) = unsafe {
            ScreenToClient(window, &mut at);
            GetClientRect(window, &mut inside);
            let edge = if IsZoomed(window) != 0 { 0 } else { edge(window) };
            (GetDpiForWindow(window) as f32 / 96.0, edge)
        };
        let scaled = |n: f32| (n * scale).round() as i32;
        let bar = state(|s| Bar {
            width: inside.right,
            height: scaled(s.height.get()),
            edge,
            button: scaled(BUTTON),
            icon: scaled(ICON),
            field: (scaled(s.field.get().0), scaled(s.field.get().1)),
            covered: s.covered.get(),
        });
        match bar.spot(at.x, at.y) {
            Spot::Inside => HTCLIENT,
            Spot::Edge(Side::Left) => HTTOPLEFT,
            Spot::Edge(Side::Middle) => HTTOP,
            Spot::Edge(Side::Right) => HTTOPRIGHT,
            Spot::Icon => HTSYSMENU,
            Spot::Bar => HTCAPTION,
            Spot::Button(1) => HTMINBUTTON,
            Spot::Button(2) => HTMAXBUTTON,
            Spot::Button(_) => HTCLOSE,
        }
    }

    /// A taskbar that hides itself comes back only if the edge of the screen is
    /// not covered completely.
    unsafe fn leave_edges(window: HWND, inside: &mut RECT) {
        // SAFETY: the structures are ours and have their sizes set.
        unsafe {
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut info) == 0 {
                return;
            }
            let hides = |edge: u32| {
                let mut bar = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, uEdge: edge, rc: info.rcMonitor, ..Default::default() };
                SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) != 0
            };
            const LEFT: i32 = 2;
            inside.left += if hides(ABE_LEFT) { LEFT } else { 0 };
            inside.top += if hides(ABE_TOP) { LEFT } else { 0 };
            inside.right -= if hides(ABE_RIGHT) { LEFT } else { 0 };
            inside.bottom -= if hides(ABE_BOTTOM) { LEFT } else { 0 };
        }
    }

    /// The menu of the window.
    unsafe fn menu(window: HWND, x: i32, y: i32) {
        // SAFETY: the window and its menu are alive.
        unsafe {
            let menu = GetSystemMenu(window, 0);
            let zoomed = IsZoomed(window) != 0;
            let allow = |what: u32, on: bool| {
                EnableMenuItem(menu, what, MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED });
            };
            allow(SC_RESTORE, zoomed);
            allow(SC_MOVE, !zoomed);
            allow(SC_SIZE, !zoomed);
            allow(SC_MAXIMIZE, !zoomed);
            allow(SC_MINIMIZE, true);
            allow(SC_CLOSE, true);
            SetMenuDefaultItem(menu, SC_CLOSE, 0);
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD, x, y, 0, window, null());
            if chosen != 0 {
                PostMessageW(window, WM_SYSCOMMAND, chosen as WPARAM, 0);
            }
        }
    }

    /// Under the icon.
    unsafe fn menu_below(window: HWND) {
        let mut at = RECT::default();
        // SAFETY: the window is alive.
        unsafe {
            GetClientRect(window, &mut at);
            let mut corner = POINT { x: 0, y: (state(|s| s.height.get()) * GetDpiForWindow(window) as f32 / 96.0) as i32 };
            windows_sys::Win32::Graphics::Gdi::ClientToScreen(window, &mut corner);
            menu(window, corner.x, corner.y);
        }
    }

    /// In full screen the window has no frame at all.
    unsafe fn framed(window: HWND) -> bool {
        // SAFETY: only a number is asked for.
        unsafe { GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION }
    }

    unsafe extern "system" fn frame(window: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
        // SAFETY: the arguments go on as they have come.
        let usual = || unsafe { DefSubclassProc(window, msg, w, l) };
        if !state(|s| s.on.get()) {
            return usual();
        }
        // SAFETY: the system passes the structures that belong to the messages.
        unsafe {
            match msg {
                WM_NCCALCSIZE if w != 0 && framed(window) => {
                    let inside = &mut (*(l as *mut NCCALCSIZE_PARAMS)).rgrc[0] as *mut RECT;
                    let top = (*inside).top;
                    let res = usual();
                    if res != 0 {
                        return res;
                    }
                    // A maximized window is a little larger than the screen.
                    (*inside).top = top;
                    if IsZoomed(window) != 0 {
                        (*inside).top += edge(window);
                        leave_edges(window, &mut *inside);
                    }
                    0
                }
                WM_STYLECHANGING if w as i32 == GWL_STYLE => {
                    (*(l as *mut STYLESTRUCT)).styleNew &= !WS_SYSMENU;
                    usual()
                }
                WM_NCHITTEST if framed(window) => match usual() {
                    r if r == HTCLIENT as LRESULT => hit(window, l) as LRESULT,
                    r => r,
                },
                WM_NCMOUSEMOVE => {
                    let which = button_of(w);
                    over(which);
                    if which != 0 {
                        let mut track = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE | TME_NONCLIENT,
                            hwndTrack: window,
                            dwHoverTime: 0,
                        };
                        TrackMouseEvent(&mut track);
                    }
                    usual()
                }
                WM_NCMOUSELEAVE => {
                    over(0);
                    press(0);
                    usual()
                }
                // The system would draw its old buttons.
                WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if button_of(w) != 0 => {
                    press(button_of(w));
                    0
                }
                WM_NCLBUTTONUP => {
                    let which = state(|s| s.down.get());
                    press(0);
                    if which == 0 {
                        return usual();
                    }
                    if which == button_of(w) {
                        over(0);
                        button(which);
                    }
                    0
                }
                WM_NCLBUTTONDOWN if w as u32 == HTSYSMENU => {
                    menu_below(window);
                    0
                }
                WM_NCLBUTTONDBLCLK if w as u32 == HTSYSMENU => {
                    button(3);
                    0
                }
                WM_NCRBUTTONUP if matches!(w as u32, HTCAPTION | HTSYSMENU) => {
                    menu(window, l as i16 as i32, (l >> 16) as i16 as i32);
                    0
                }
                // Alt+Space
                WM_SYSCOMMAND if w as u32 & 0xfff0 == SC_KEYMENU && l == b' ' as LPARAM => {
                    menu_below(window);
                    0
                }
                WM_ACTIVATE => {
                    let active = w & 0xffff != 0;
                    post(move |app| app.win.set_title_active(active));
                    usual()
                }
                WM_SIZE => {
                    let zoomed = w as u32 == SIZE_MAXIMIZED;
                    if w as u32 != SIZE_MINIMIZED && state(|s| s.zoomed.replace(zoomed)) != zoomed {
                        post(move |app| app.win.set_title_maximized(zoomed));
                    }
                    usual()
                }
                // The window library would add the height of the title bar again.
                WM_DPICHANGED => {
                    let r = *(l as *const RECT);
                    let res = usual();
                    if IsZoomed(window) == 0 {
                        let (width, height) = (r.right - r.left, r.bottom - r.top);
                        SetWindowPos(window, null_mut(), r.left, r.top, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                    res
                }
                _ => usual(),
            }
        }
    }

    pub fn connect(app: &Rc<App>) {
        let a = Rc::downgrade(app);
        app.win.on_title_changed(move || {
            if let Some(app) = a.upgrade() {
                later(&app, |app| moved(app));
            }
        });
        app.win.on_title_button(button);
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use crate::app::App;
    use crate::modifiers::Modifiers;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::winit::{dpi::PhysicalPosition, event::WindowEvent, window::Window};
    use slint::winit_030::WinitWindowAccessor;
    use slint::ComponentHandle;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    /// As in the markup.
    const HEIGHT: u32 = 36;

    thread_local! {
        static WAS_FULL: Cell<bool> = const { Cell::new(false) };
        /// Where the window is when it is neither maximized nor in full screen,
        /// and its size without the bar.
        static PLACE: Cell<Option<PhysicalPosition<i32>>> = const { Cell::new(None) };
        static SIZE: Cell<Option<(u32, u32)>> = const { Cell::new(None) };
    }

    pub fn apply(app: &Rc<App>, on: bool) {
        let window = app.win.window();
        let full = window.is_fullscreen();
        let on = on && !full;
        let left = WAS_FULL.replace(full) && !full;
        app.win.set_title_drawn(true);
        if app.win.get_own_title() == on && !left {
            return;
        }
        app.win.set_own_title(on);
        let now = window.with_winit_window(|w| (is_x11(w), w.has_focus(), w.is_maximized()));
        let Some((x11, focused, maximized)) = now else { return };
        // The frame of the system comes or goes, and the size is counted wrong with it.
        // X11: the window loses the keyboard by that, too, and lands in the corner.
        let free = !full && !maximized && !window.is_maximized();
        let (place, size) = (PLACE.get().filter(|_| free && x11), SIZE.get().filter(|_| free));
        for ms in [100, 400] {
            let app = Rc::downgrade(app);
            slint::Timer::single_shot(Duration::from_millis(ms), move || {
                let Some(app) = app.upgrade() else { return };
                let window = app.win.window();
                if let Some((width, height)) = size.filter(|_| is_free(window)) {
                    let size = slint::PhysicalSize::new(width, height + extra(&app));
                    if window.size() != size {
                        window.set_size(size);
                    }
                }
                window.with_winit_window(|w| {
                    if let Some(place) = place.filter(|p| w.outer_position().is_ok_and(|now| now != *p)) {
                        w.set_outer_position(place);
                    }
                });
                if x11 {
                    // The settings keep the keyboard, but they are not above it any more.
                    let child = app.windows.borrow().last().cloned().filter(|_| !focused);
                    child.as_ref().map_or(window, |c| c.window()).with_winit_window(|w| {
                        if child.is_some() || !w.has_focus() {
                            w.focus_window();
                        }
                    });
                }
            });
        }
    }

    /// Neither maximized nor in full screen, as the desktop sees it.
    fn is_free(window: &slint::Window) -> bool {
        window.with_winit_window(|w| !w.is_maximized() && w.fullscreen().is_none()) == Some(true)
    }

    fn is_x11(window: &Window) -> bool {
        matches!(window.window_handle().map(|h| h.as_raw()), Ok(RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)))
    }

    pub fn extra(app: &App) -> u32 {
        if app.win.get_own_title() { (HEIGHT as f32 * app.win.window().scale_factor()) as u32 } else { 0 }
    }

    /// What a new window needs for the bar.
    pub fn height(on: bool) -> u32 {
        if on { HEIGHT } else { 0 }
    }

    pub fn connect(app: &Rc<App>) {
        let a = Rc::downgrade(app);
        app.win.on_title_button(move |which| {
            let Some(app) = a.upgrade() else { return };
            let window = app.win.window();
            match which {
                1 => window.set_minimized(true),
                2 => window.set_maximized(!window.is_maximized()),
                _ => app.command("Exit"),
            }
        });
        // The system tells it only in this way.
        let a = Rc::downgrade(app);
        let modifiers = Modifiers::default();
        app.win.window().on_winit_window_event(move |window, event| {
            if let Some(app) = a.upgrade() {
                let free = is_free(window);
                match event {
                    WindowEvent::Focused(on) => app.win.set_title_active(*on),
                    WindowEvent::Resized(size) => {
                        app.win.set_title_maximized(window.with_winit_window(|w| w.is_maximized()) == Some(true));
                        if free {
                            SIZE.set(Some((size.width, size.height.saturating_sub(extra(&app)))));
                        }
                    }
                    WindowEvent::Moved(to) if free => PLACE.set(Some(*to)),
                    _ => {}
                }
            }
            modifiers.filter(window, event)
        });
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use crate::app::{later, App};
    use objc2_app_kit::{NSView, NSWindowStyleMask, NSWindowTitleVisibility};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::winit::{event::WindowEvent, window::Window};
    use slint::winit_030::{EventResult, WinitWindowAccessor};
    use slint::ComponentHandle;
    use std::cell::Cell;
    use std::rc::Rc;

    /// The usual title bar of the system; its real height is asked for.
    const HEIGHT: f64 = 28.0;

    thread_local! {
        /// What the window of the system has been told.
        static DONE: Cell<Option<bool>> = const { Cell::new(None) };
    }

    /// Gives the place of the title bar to the program or takes it back. Returns the
    /// height of the bar. The size of the whole window does not change by that.
    fn dress(window: &Window, on: bool) -> Option<f64> {
        let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else { return None };
        // SAFETY: the view is there as long as its window, and this is the main thread.
        let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
        let own = view.window()?;
        let (now, whole) = (own.styleMask(), NSWindowStyleMask::FullSizeContentView);
        if now.contains(whole) != on {
            own.setTitlebarAppearsTransparent(on);
            own.setTitleVisibility(if on { NSWindowTitleVisibility::NSWindowTitleHidden } else { NSWindowTitleVisibility::NSWindowTitleVisible });
            own.setStyleMask(if on { now | whole } else { now & !whole });
            // Otherwise the keys would not come any more.
            own.makeFirstResponder(Some(view));
        }
        // In full screen there is no title bar.
        let free = unsafe { own.contentLayoutRect() }.size.height;
        Some((own.frame().size.height - free).clamp(HEIGHT, 52.0))
    }

    pub fn apply(app: &Rc<App>, on: bool) {
        app.win.set_title_native(true);
        // The window may not be there yet, then this is done with its first event.
        let height = app.win.window().with_winit_window(|w| dress(w, on)).flatten();
        DONE.set(height.map(|_| on));
        app.win.set_title_size(height.unwrap_or(HEIGHT) as f32);
        app.win.set_own_title(on);
    }

    pub fn extra(app: &App) -> u32 {
        (app.win.get_title_height() * app.win.window().scale_factor()) as u32
    }

    /// A new window has the title bar of the system, and the program gets its place later.
    pub fn height(_: bool) -> u32 {
        0
    }

    pub fn connect(app: &Rc<App>) {
        let a = Rc::downgrade(app);
        // The system looks after its buttons, so this is a double click.
        app.win.on_title_button(move |_| {
            if let Some(app) = a.upgrade() {
                let window = app.win.window();
                window.set_maximized(!window.is_maximized());
            }
        });
        let a = Rc::downgrade(app);
        app.win.window().on_winit_window_event(move |window, event| {
            let Some(app) = a.upgrade() else { return EventResult::Propagate };
            match event {
                WindowEvent::Focused(on) => app.win.set_title_active(*on),
                WindowEvent::Resized(_) => {
                    let full = window.with_winit_window(|w| w.fullscreen().is_some());
                    app.win.set_title_full(full == Some(true));
                }
                _ => {}
            }
            if DONE.get() != Some(app.win.get_own_title()) {
                // Once for every try, and not in the middle of an event.
                DONE.set(Some(app.win.get_own_title()));
                later(&app, |app| app.sync_title());
            }
            EventResult::Propagate
        });
    }
}

pub use imp::{apply, connect, extra, height};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_in_the_bar() {
        let bar = Bar { width: 1000, height: 36, edge: 8, button: 46, icon: 34, field: (300, 700), covered: false };
        assert_eq!(bar.spot(3, 3), Spot::Edge(Side::Left));
        assert_eq!(bar.spot(500, 7), Spot::Edge(Side::Middle));
        assert_eq!(bar.spot(999, 0), Spot::Edge(Side::Right));
        assert_eq!(bar.spot(20, 20), Spot::Icon);
        assert_eq!(bar.spot(200, 20), Spot::Bar);
        assert_eq!((bar.spot(300, 20), bar.spot(700, 20)), (Spot::Inside, Spot::Bar));
        assert_eq!((bar.spot(861, 20), bar.spot(862, 20)), (Spot::Bar, Spot::Button(1)));
        assert_eq!((bar.spot(908, 20), bar.spot(954, 20)), (Spot::Button(2), Spot::Button(3)));
        assert_eq!(bar.spot(20, 36), Spot::Inside);
        // The corner of the screen closes a maximized window.
        let large = Bar { edge: 0, ..bar };
        assert_eq!((large.spot(999, 0), large.spot(500, 0)), (Spot::Button(3), Spot::Inside));
        // Under the list of commands only the buttons are left.
        let covered = Bar { covered: true, ..bar };
        assert_eq!((covered.spot(200, 20), covered.spot(999, 20)), (Spot::Inside, Spot::Button(3)));
    }
}
