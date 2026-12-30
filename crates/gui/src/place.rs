//! Where a new window appears and how large it is: in the middle, never larger
//! than the screen.

#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// The border around a window. A part of it cannot be seen: on the left, on the
/// right and below, but not above.
#[derive(Clone, Copy)]
struct Frame {
    w: i32,
    h: i32,
    unseen: i32,
}

/// The size inside the border, then the place and the size of what can be seen,
/// all in pixels. `work` is
/// the screen without the taskbar, `over` is what the window has to be in the
/// middle of.
fn fit(size: (i32, i32), frame: Frame, work: Area, over: Area) -> ((i32, i32), Area) {
    let w = (size.0 + frame.w - 2 * frame.unseen).min(work.w);
    let h = (size.1 + frame.h - frame.unseen).min(work.h);
    let x = (over.x + (over.w - w) / 2).clamp(work.x, work.x + work.w - w);
    let y = (over.y + (over.h - h) / 2).clamp(work.y, work.y + work.h - h);
    let inside = (w + 2 * frame.unseen - frame.w, h + frame.unseen - frame.h);
    (inside, Area { x, y, w, h })
}

/// Windows of the same kind must not cover each other completely. `size` is what
/// can be seen of the window. Past the edge of the screen it goes on from the
/// opposite one.
fn aside(mut at: (i32, i32), size: (i32, i32), taken: &[(i32, i32)], step: i32, work: Area) -> (i32, i32) {
    let first = at;
    // On a full screen there is no other place at all.
    for _ in 0..100 {
        if !taken.contains(&at) {
            return at;
        }
        at = (at.0 + step, at.1 + step);
        if at.0 + size.0 > work.x + work.w {
            at.0 = work.x;
        }
        if at.1 + size.1 > work.y + work.h {
            at.1 = work.y;
        }
    }
    first
}

/// Has to be called before the window is shown for the first time. `main` is the
/// window it belongs to; the main window itself goes to the middle of the screen
/// with the mouse.
pub fn place(window: &slint::Window, main: Option<&slint::Window>, size: (u32, u32)) {
    let logical = slint::LogicalSize::new(size.0 as f32, size.1 as f32);
    #[cfg(windows)]
    if let Some(screen) = imp::screen(main) {
        let size = logical.to_physical(screen.scale);
        let size = (size.width as i32, size.height as i32);
        let (inside, seen) = fit(size, screen.frame, screen.work, screen.over);
        let unseen = screen.frame.unseen;
        let taken: Vec<_> = imp::corners().into_iter().map(|(x, y)| (x + unseen, y)).collect();
        let step = (28.0 * screen.scale) as i32;
        let at = aside((seen.x, seen.y), (seen.w, seen.h), &taken, step, screen.work);
        window.set_position(slint::PhysicalPosition::new(at.0 - unseen, at.1));
        // The scale of this screen, the window does not know it yet.
        let inside = slint::PhysicalSize::new(inside.0.max(1) as u32, inside.1.max(1) as u32);
        return window.set_size(inside.to_logical(screen.scale));
    }
    let _ = main;
    window.set_size(logical);
}

#[cfg(windows)]
mod imp {
    use super::{Area, Frame};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GetCursorPos, GetWindowRect, IsIconic, IsWindowVisible, WS_OVERLAPPEDWINDOW,
    };

    pub struct Screen {
        pub work: Area,
        pub over: Area,
        pub scale: f32,
        pub frame: Frame,
    }

    fn area(r: RECT) -> Area {
        Area { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
    }

    pub fn screen(main: Option<&slint::Window>) -> Option<Screen> {
        let main = main.map(|w| crate::platform::handle(w) as HWND).filter(|h| !h.is_null());
        // SAFETY: the handle is alive, all structures are ours and have their sizes set.
        unsafe {
            let monitor = match main {
                Some(h) => MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY),
                None => {
                    let mut at = POINT::default();
                    GetCursorPos(&mut at);
                    MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY)
                }
            };
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
            let work = area(info.rcWork);
            let (mut dpi, mut same) = (96, 96);
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
            let mut border = RECT::default();
            AdjustWindowRectExForDpi(&mut border, WS_OVERLAPPEDWINDOW, 0, 0, dpi);
            let mut over = RECT::default();
            let known = main.is_some_and(|h| IsIconic(h) == 0 && GetWindowRect(h, &mut over) != 0);
            Some(Screen {
                work,
                over: if known { area(over) } else { work },
                scale: dpi as f32 / 96.0,
                frame: Frame {
                    w: border.right - border.left,
                    h: border.bottom - border.top,
                    // One pixel of it is the visible line.
                    unseen: border.bottom - 1,
                },
            })
        }
    }

    unsafe extern "system" fn corner(h: HWND, list: LPARAM) -> i32 {
        let mut r = RECT::default();
        // SAFETY: `list` is the vector of `corners`, which waits for this function.
        unsafe {
            if IsWindowVisible(h) != 0 && GetWindowRect(h, &mut r) != 0 {
                (*(list as *mut Vec<(i32, i32)>)).push((r.left, r.top));
            }
        }
        1
    }

    /// The corners of the windows of this program.
    pub fn corners() -> Vec<(i32, i32)> {
        let mut list = Vec::new();
        // SAFETY: the list outlives the call.
        unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(corner), &raw mut list as LPARAM) };
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Frame = Frame { w: 16, h: 39, unseen: 7 };
    const WORK: Area = Area { x: 0, y: 0, w: 1520, h: 738 };

    #[test]
    fn small_window_in_the_middle() {
        let (size, at) = fit((984, 361), FRAME, WORK, WORK);
        assert_eq!(size, (984, 361));
        // What can be seen is 986 x 393.
        assert_eq!(at, Area { x: (1520 - 986) / 2, y: (738 - 393) / 2, w: 986, h: 393 });
    }

    #[test]
    fn large_window_gets_the_size_of_the_screen() {
        let ((w, h), at) = fit((2000, 780), FRAME, WORK, WORK);
        assert_eq!((w + 16 - 14, h + 39 - 7), (1520, 738));
        assert_eq!(at, WORK);
    }

    #[test]
    fn stays_on_the_screen_of_its_owner() {
        let right = Area { x: 1520, y: -200, w: 1000, h: 800 };
        let over = Area { x: 2300, y: 500, w: 640, h: 400 };
        let (size, at) = fit((700, 500), FRAME, right, over);
        assert_eq!(size, (700, 500));
        assert_eq!((at.x + at.w, at.y + at.h), (2520, 600));
    }

    #[test]
    fn next_one_goes_aside() {
        let size = (900, 700);
        assert_eq!(aside((300, 5), size, &[], 28, WORK), (300, 5));
        assert_eq!(aside((300, 5), size, &[(300, 5), (0, 0)], 28, WORK), (328, 33));
        // Never past the lower or the right edge.
        assert_eq!(aside((300, 5), size, &[(300, 5), (328, 33)], 28, WORK), (356, 0));
        assert_eq!(aside((610, 5), size, &[(610, 5)], 28, WORK), (0, 33));
        assert_eq!(aside((0, 0), (1520, 738), &[(0, 0)], 28, WORK), (0, 0));
    }
}
