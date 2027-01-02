//! Letters by their place on the keyboard: commands and lists must work no
//! matter which layout is switched on.

/// The Latin letter on the key that types `c` (in lower case); `c` itself if
/// there is none.
pub fn latin(c: char) -> char {
    // Russian and Ukrainian, on every system.
    const CYR: &str = "йцукенгшщзхъфывапролджэячсмитьбюїієґ";
    const LAT: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.]s'\\";
    if c.is_ascii() {
        return c;
    }
    match CYR.chars().position(|x| x == c) {
        Some(i) => LAT.chars().nth(i).unwrap_or(c),
        None => system(c).unwrap_or(c),
    }
}

/// Whether `c` comes from the key under Esc, which is called "~" in all layouts: it
/// types "`" in the English one, "ё" in the Russian and an apostrophe in the
/// Ukrainian one.
pub fn is_tilde(c: char) -> bool {
    matches!(c, '`' | '~' | 'ё' | 'Ё') || under_esc(c)
}

/// Asks the layout that is switched on now where the key is.
#[cfg(windows)]
fn under_esc(c: char) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MapVirtualKeyExW, VkKeyScanExW, MAPVK_VK_TO_VSC,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    const PLACE: u32 = 0x29;
    let mut unit = [0u16; 2];
    if c.is_ascii_alphanumeric() || c.encode_utf16(&mut unit).len() != 1 {
        return false;
    }
    // SAFETY: only numbers are asked for. In a console the window belongs to another
    // process, and its layout counts.
    unsafe {
        let layout = GetKeyboardLayout(GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut()));
        let key = VkKeyScanExW(unit[0], layout);
        // With AltGr the key means something else.
        key != -1 && (key >> 8) & 0xff <= 1 && MapVirtualKeyExW(key as u32 & 0xff, MAPVK_VK_TO_VSC, layout) == PLACE
    }
}

/// Nobody tells the layout here. The apostrophe is under Esc in the Ukrainian one; in
/// the others it has nothing to do together with Ctrl.
#[cfg(not(windows))]
fn under_esc(c: char) -> bool {
    matches!(c, '\'' | '\u{2bc}' | '\u{2019}')
}

/// Whether the key that types `typed` stands for the first letter of `title`.
pub fn starts_with(title: &str, typed: char) -> bool {
    let low = |c: char| c.to_lowercase().next().unwrap_or(c);
    let typed = low(typed);
    let Some(first) = title.chars().find(|c| c.is_alphanumeric()).map(low) else { return false };
    first == typed || latin(first) == latin(typed)
}

/// Any other layout: Windows knows the key of a character for each of the
/// layouts the user has.
#[cfg(windows)]
fn system(c: char) -> Option<char> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, GetKeyboardLayoutList, VkKeyScanExW, HKL,
    };
    let mut unit = [0u16; 2];
    if c.encode_utf16(&mut unit).len() != 1 {
        return None;
    }
    let mut layouts: [HKL; 33] = [std::ptr::null_mut(); 33];
    // SAFETY: the buffer is as long as the call is told.
    let count = unsafe {
        // In a console the layout belongs to another process, hence the list.
        layouts[0] = GetKeyboardLayout(0);
        GetKeyboardLayoutList(32, layouts[1..].as_mut_ptr())
    };
    layouts[..=count.clamp(0, 32) as usize].iter().find_map(|&layout| {
        // SAFETY: the handle comes from the system.
        let key = unsafe { VkKeyScanExW(unit[0], layout) };
        let (shift, code) = ((key >> 8) & 0xff, (key & 0xff) as u8);
        // With AltGr the key means something else.
        (key != -1 && shift <= 1 && code.is_ascii_uppercase())
            .then(|| code.to_ascii_lowercase() as char)
    })
}

#[cfg(not(windows))]
fn system(c: char) -> Option<char> {
    // The usual layouts of other alphabets.
    const LAYOUTS: [(&str, &str); 3] = [
        ("ςερτυθιοπασδφγηξκλζχψωβνμ", "wertyuiopasdfghjklzxcvbnm"),
        ("קראטוןםפשדגכעיחלזסבהנמצת", "ertyuiopasdfghjklzxcvbnm,"),
        ("ўэ", "o'"),
    ];
    LAYOUTS.iter().find_map(|(from, to)| {
        from.chars().position(|x| x == c).and_then(|i| to.chars().nth(i))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_under_esc() {
        assert!(['`', '~', 'ё', 'Ё'].into_iter().all(is_tilde));
        assert!(!['1', 'q', 'й', '\\', '+', '-'].into_iter().any(is_tilde));
    }

    #[test]
    fn letters_of_other_layouts() {
        for (typed, key) in [('у', 'e'), ('с', 'c'), ('в', 'd'), ('і', 's'), ('e', 'e'), ('7', '7')] {
            assert_eq!(latin(typed), key, "{typed}");
        }
        assert!(starts_with("E:  Soft", 'у'));
        assert!(starts_with("E:  Soft", 'У'));
        assert!(starts_with("E:  Soft", 'E'));
        assert!(starts_with("Диски", 'д'));
        assert!(starts_with("Диски", 'l'));
        assert!(!starts_with("E:  Soft", 'е'));
        assert!(!starts_with("", 'у'));
    }
}
