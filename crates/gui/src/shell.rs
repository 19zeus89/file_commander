//! Icons that Windows has for files, the same as in the Explorer. They may take
//! long: the program that made the file is asked, too.

use std::ptr::null_mut;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::Controls::{ImageList_GetIcon, HIMAGELIST, ILD_TRANSPARENT};
use windows_sys::Win32::UI::Shell::{
    SHGetFileInfoW, SHGetImageList, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_LINKOVERLAY, SHGFI_SMALLICON,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

/// A square picture, four bytes for every pixel: red, green, blue, opacity.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub side: usize,
    pub rgba: Vec<u8>,
}

/// Whose icon is wanted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Whose<'a> {
    /// Any file with the extension. The disk is not touched.
    Type(&'a str),
    Folder,
    /// This very file or folder.
    Path(&'a str),
}

/// Every thread that asks the system has to begin with this.
pub fn begin_thread() {
    // SAFETY: the thread is ours and lives as long as the program.
    unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
}

/// What the system shows for a file instead of an icon, `None` if it has nothing. It
/// keeps these pictures, so the next time is quick.
pub fn thumbnail(path: &std::path::Path, side: u32) -> Option<crate::thumbs::Small> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY};
    let size = SIZE { cx: side as i32, cy: side as i32 };
    // SAFETY: plain calls; the picture is ours and is released by `Bitmap`.
    let bitmap = unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        Bitmap(item.GetImage(size, SIIGBF_THUMBNAILONLY).ok()?.0)
    };
    let (width, height) = bitmap.size()?;
    let mut rgba = bitmap.pixels(width, height)?;
    // Pictures that are not transparent often have nothing where the opacity would be.
    let opaque = rgba.iter().skip(3).step_by(4).all(|a| *a == 0);
    for p in rgba.chunks_exact_mut(4) {
        p.swap(0, 2);
        if opaque {
            p[3] = 255;
        }
    }
    Some(crate::thumbs::Small { width: width as u32, height: height as u32, rgba })
}

/// Asks the system; belongs to one thread.
pub struct Shell {
    /// The number of the blank page that unknown files get.
    unknown: i32,
}

impl Shell {
    pub fn new() -> Shell {
        begin_thread();
        let mut shell = Shell { unknown: -1 };
        if let Some((icon, index)) = shell.ask(Whose::Type("no-such-type-of-files"), 0) {
            drop(icon);
            shell.unknown = index;
        }
        shell
    }

    fn ask(&self, whose: Whose, flags: u32) -> Option<(Icon, i32)> {
        let (path, attributes, by_name) = match whose {
            Whose::Type(ext) => (format!("x.{ext}"), FILE_ATTRIBUTE_NORMAL, SHGFI_USEFILEATTRIBUTES),
            Whose::Folder => ("x".into(), FILE_ATTRIBUTE_DIRECTORY, SHGFI_USEFILEATTRIBUTES),
            Whose::Path(path) => (path.to_string(), 0, 0),
        };
        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: plain data, zeros are valid.
        let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<SHFILEINFOW>() as u32;
        let flags = SHGFI_ICON | SHGFI_SYSICONINDEX | by_name | flags;
        // SAFETY: the path ends with a zero, the structure is as large as it is said.
        let done = unsafe { SHGetFileInfoW(path.as_ptr(), attributes, &mut info, size, flags) };
        if info.hIcon.is_null() {
            return None;
        }
        let icon = Icon(info.hIcon);
        (done != 0).then_some((icon, info.iIcon & 0xff_ffff))
    }

    /// The icon with the given side in pixels, `None` if the system has only
    /// the blank page.
    pub fn icon(&self, whose: Whose, link: bool, side: usize) -> Option<Picture> {
        let flags = if link { SHGFI_LINKOVERLAY } else { 0 };
        let (small, index) = self.ask(whose, flags | SHGFI_SMALLICON)?;
        if index == self.unknown {
            return None;
        }
        // The small icon is drawn for its size, so it is not made larger.
        let mut picture = small.picture()?;
        if picture.side < side {
            let large = self.ask(whose, flags | SHGFI_LARGEICON).and_then(|i| i.0.picture());
            picture = large.unwrap_or(picture);
        }
        // There are no larger ones with the arrow of a link.
        if picture.side < side && !link {
            let sizes = [EXTRA_LARGE, JUMBO].iter().filter_map(|list| from_list(*list, index));
            for larger in sizes.take_while(|p| !is_small(p)) {
                if picture.side < side {
                    picture = larger;
                }
            }
        }
        Some(shrink(picture, side))
    }
}

/// 48 and 256 pixels.
const EXTRA_LARGE: i32 = 2;
const JUMBO: i32 = 4;

/// An icon out of the lists with larger ones that the system has.
fn from_list(list: i32, index: i32) -> Option<Picture> {
    const IMAGE_LIST: windows_sys::core::GUID =
        windows_sys::core::GUID::from_u128(0x46eb5926_582e_4017_9fdf_e8998daa0950);
    let mut found = null_mut();
    // SAFETY: the list belongs to the system and is never released; it can be used
    // as a handle of the older functions as well.
    let icon = unsafe {
        if SHGetImageList(list, &IMAGE_LIST, &mut found) < 0 || found.is_null() {
            return None;
        }
        ImageList_GetIcon(found as HIMAGELIST, index, ILD_TRANSPARENT)
    };
    if icon.is_null() { None } else { Icon(icon).picture() }
}

/// An icon that has no large picture lies in the corner of an empty one.
fn is_small(p: &Picture) -> bool {
    let corner = 48;
    let seen = |(i, a): (usize, &[u8])| a[3] != 0 && (i % p.side >= corner || i / p.side >= corner);
    p.side > corner && !p.rgba.chunks_exact(4).enumerate().any(seen)
}

struct Icon(HICON);

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: the icon was made for us and is not used any more.
        unsafe { DestroyIcon(self.0) };
    }
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: as above; a missing bitmap is refused.
        unsafe { DeleteObject(self.0) };
    }
}

impl Bitmap {
    fn size(&self) -> Option<(usize, usize)> {
        // SAFETY: plain data, filled by the call.
        let mut b: BITMAP = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<BITMAP>() as i32;
        // SAFETY: the size is that of the structure.
        let done = unsafe { GetObjectW(self.0, size, (&raw mut b).cast()) };
        (done != 0 && b.bmWidth > 0 && b.bmHeight > 0)
            .then_some((b.bmWidth as usize, b.bmHeight as usize))
    }

    /// Blue, green, red, opacity.
    fn pixels(&self, width: usize, height: usize) -> Option<Vec<u8>> {
        // SAFETY: plain data, zeros are valid.
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // From the top to the bottom.
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..info.bmiHeader
        };
        let mut out = vec![0; width * height * 4];
        // SAFETY: there is room for all the rows that are asked for.
        let rows = unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let rows = GetDIBits(
                dc,
                self.0,
                0,
                height as u32,
                out.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            );
            DeleteDC(dc);
            rows
        };
        (rows as usize == height).then_some(out)
    }
}

impl Icon {
    fn picture(&self) -> Option<Picture> {
        // SAFETY: plain data, filled by the call; the bitmaps are ours then.
        let mut info: ICONINFO = unsafe { std::mem::zeroed() };
        if unsafe { GetIconInfo(self.0, &mut info) } == 0 {
            return None;
        }
        let (mask, colour) = (Bitmap(info.hbmMask), Bitmap(info.hbmColor));
        let (width, height) = colour.size()?;
        if width != height {
            return None;
        }
        let mut rgba = colour.pixels(width, height)?;
        // Old icons have no opacity but a mask, black where they are drawn.
        if rgba.iter().skip(3).step_by(4).all(|a| *a == 0) {
            let mask = mask.pixels(width, height)?;
            for (p, m) in rgba.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                p[3] = if m[0] == 0 { 255 } else { 0 };
            }
        }
        rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        Some(Picture { side: width, rgba })
    }
}

/// Makes a picture smaller; every pixel is the average of what it covers.
fn shrink(p: Picture, side: usize) -> Picture {
    if side >= p.side || side == 0 {
        return p;
    }
    let step = p.side as f32 / side as f32;
    // The pixels under a new one and how much of each is covered.
    let covered = |i: usize| {
        let (from, to) = (i as f32 * step, ((i + 1) as f32 * step).min(p.side as f32));
        (from as usize..(to.ceil() as usize).min(p.side))
            .map(move |k| (k, to.min(k as f32 + 1.0) - from.max(k as f32)))
    };
    let mut rgba = Vec::with_capacity(side * side * 4);
    for y in 0..side {
        for x in 0..side {
            let (mut sum, mut opacity, mut area) = ([0.0; 3], 0.0, 0.0);
            for (sy, h) in covered(y) {
                for (sx, w) in covered(x) {
                    let at = (sy * p.side + sx) * 4;
                    let a = p.rgba[at + 3] as f32 * w * h;
                    (0..3).for_each(|c| sum[c] += p.rgba[at + c] as f32 * a);
                    opacity += a;
                    area += w * h;
                }
            }
            rgba.extend(sum.map(|c| (c / opacity.max(1e-6)).round() as u8));
            rgba.push((opacity / area).round() as u8);
        }
    }
    Picture { side, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smaller() {
        // The transparent half does not make the other one darker.
        let row = [200, 100, 0, 255, 0, 0, 0, 0];
        let p = Picture { side: 2, rgba: [row, row].concat() };
        assert_eq!(shrink(p.clone(), 1), Picture { side: 1, rgba: vec![200, 100, 0, 128] });
        assert_eq!(shrink(p.clone(), 2), p);
        assert_eq!(shrink(p.clone(), 16), p);
        let plain = Picture { side: 32, rgba: [10, 20, 30, 255].repeat(32 * 32) };
        let small = shrink(plain, 20);
        assert_eq!(small.rgba, [10, 20, 30, 255].repeat(20 * 20));
    }

    #[test]
    fn icons_of_the_system() {
        let shell = Shell::new();
        assert_eq!(shell.icon(Whose::Type("no-such-type-either"), false, 16), None);
        for side in [16, 20, 32] {
            let folder = shell.icon(Whose::Folder, false, side).unwrap();
            assert_eq!((folder.side, folder.rgba.len()), (side, side * side * 4));
            assert!(folder.rgba.iter().skip(3).step_by(4).any(|a| *a == 255));
            assert_ne!(shell.icon(Whose::Folder, true, side).unwrap(), folder);
        }
        for side in [48, 64, 96] {
            assert_eq!(shell.icon(Whose::Folder, false, side).unwrap().side, side);
        }
        let mut corner = Picture { side: 256, rgba: vec![0; 256 * 256 * 4] };
        corner.rgba[3] = 255;
        assert!(is_small(&corner));
        corner.rgba[4 * 100 + 3] = 255;
        assert!(!is_small(&corner));
        let explorer = format!("{}\\explorer.exe", std::env::var("windir").unwrap());
        let own = shell.icon(Whose::Path(&explorer), false, 16).unwrap();
        assert_ne!(Some(own), shell.icon(Whose::Type("exe"), false, 16));
        assert_eq!(shell.icon(Whose::Path("C:\\no\\such.exe"), false, 16), None);
    }
}
