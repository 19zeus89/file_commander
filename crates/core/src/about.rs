//! What is written about a program, a song, a film or a photo in the file itself.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// A name to be translated, and the value.
pub type Fact = (&'static str, String);

const PROGRAMS: &str = " exe dll sys ocx cpl scr drv efi mui ax ";
const MEDIA: &str = " mp3 flac ogg oga opus m4a m4b aac wma wav aif aiff ape mka mp4 m4v mkv webm avi mov wmv mpg mpeg ts m2ts mts 3gp flv vob ";

fn is_in(list: &str, path: &Path) -> bool {
    path.extension().is_some_and(|e| list.contains(&format!(" {} ", e.to_string_lossy().to_lowercase())))
}

/// Whether something may be known about a file that has nothing else to show.
pub fn is_known(path: &Path) -> bool {
    is_in(PROGRAMS, path) || is_in(MEDIA, path)
}

/// This may take a moment, as the system looks into the file. `typed`: the same with the
/// extension that fits to the contents.
pub fn read(path: &Path, typed: &Path) -> Vec<Fact> {
    let mut facts = if is_in(PROGRAMS, typed) { machine(path).into_iter().collect() } else { Vec::new() };
    facts.extend(system::read(path, typed));
    facts
}

/// The kind of processor that a program is made for.
fn machine(path: &Path) -> Option<Fact> {
    let mut f = crate::fs::open_local(path).ok()?;
    let mut head = [0; 64];
    f.read_exact(&mut head).ok()?;
    if &head[..2] != b"MZ" {
        return None;
    }
    f.seek(SeekFrom::Start(u32::from_le_bytes(head[60..].try_into().ok()?) as u64)).ok()?;
    let mut pe = [0; 6];
    f.read_exact(&mut pe).ok()?;
    let name = match (&pe[..4], u16::from_le_bytes([pe[4], pe[5]])) {
        (b"PE\0\0", 0x8664) => "x64",
        (b"PE\0\0", 0x014c) => "x86",
        (b"PE\0\0", 0xaa64) => "ARM64",
        (b"PE\0\0", 0x01c0 | 0x01c4) => "ARM",
        _ => return None,
    };
    Some(("Processor", name.into()))
}

/// A page about a file for the viewer, in Markdown.
pub fn page(name: &str, facts: &[Fact]) -> String {
    let plain = |text: &str| -> String {
        let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        one_line.chars().flat_map(|c| c.is_ascii_punctuation().then_some('\\').into_iter().chain([c])).collect()
    };
    let mut text = format!("# {}\n\n", plain(name));
    for (name, value) in facts {
        // Two spaces at the end begin a new line.
        text += &format!("**{}:** {}  \n", plain(&crate::tr(name)), plain(value));
    }
    text
}

/// "3:25" or "1:02:03"
fn duration(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// 44100 as "44.1", 48000 as "48"
fn short(n: f64) -> String {
    let text = format!("{n:.2}");
    text.trim_end_matches('0').trim_end_matches('.').into()
}

#[cfg(windows)]
mod system {
    use super::*;
    use windows::core::HSTRING;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::StructuredStorage::*;
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CLSIDFromString, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
        STGM_SHARE_DENY_NONE,
    };
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    use windows::Win32::UI::Shell::PropertiesSystem::*;
    use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;

    struct Store(IPropertyStore);

    impl Store {
        fn value(&self, name: &str) -> Option<PROPVARIANT> {
            let mut key = PROPERTYKEY::default();
            unsafe { PSGetPropertyKeyFromName(&HSTRING::from(name), &mut key) }.ok()?;
            unsafe { self.0.GetValue(&key) }.ok().filter(|v| !v.is_empty())
        }

        fn text(&self, name: &str) -> Option<String> {
            let text = unsafe { PropVariantToStringAlloc(&self.value(name)?) }.ok()?;
            let s = unsafe { text.to_string() }.ok();
            unsafe { CoTaskMemFree(Some(text.0 as _)) };
            s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        }

        fn number(&self, name: &str) -> Option<f64> {
            unsafe { PropVariantToDouble(&self.value(name)?) }.ok().filter(|n| *n > 0.0)
        }
    }

    /// The system goes by the name of a file only. So the part of it that knows the real
    /// type is asked.
    fn of_type(path: &HSTRING, ext: &str) -> windows::core::Result<IPropertyStore> {
        let key = HSTRING::from(format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\PropertySystem\PropertyHandlers\.{ext}"));
        let mut id = [0u16; 64];
        let mut size = std::mem::size_of_val(&id) as u32;
        unsafe {
            RegGetValueW(HKEY_LOCAL_MACHINE, &key, None, RRF_RT_REG_SZ, None, Some(id.as_mut_ptr().cast()), Some(&mut size)).ok()?;
            let store: IPropertyStore = CoCreateInstance(&CLSIDFromString(PCWSTR(id.as_ptr()))?, None, CLSCTX_INPROC_SERVER)?;
            match store.cast::<IInitializeWithStream>() {
                Ok(new) => new.Initialize(&SHCreateStreamOnFileEx(path, (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None)?, STGM_READ.0)?,
                Err(_) => store.cast::<IInitializeWithFile>()?.Initialize(path, STGM_READ.0)?,
            }
            Ok(store)
        }
    }

    pub fn read(path: &Path, typed: &Path) -> Vec<Fact> {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        // The system wants its own kind of slashes.
        let name = HSTRING::from(path.to_string_lossy().replace('/', "\\"));
        let ext = |p: &Path| p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let store = match ext(typed) {
            e if e != ext(path) => of_type(&name, &e),
            _ => unsafe { SHGetPropertyStoreFromParsingName(&name, None, GPS_BESTEFFORT) },
        };
        // It has to be closed before the end of COM.
        let facts = store.map(|s| facts(&Store(s))).unwrap_or_default();
        if com {
            unsafe { CoUninitialize() };
        }
        facts
    }

    fn facts(s: &Store) -> Vec<Fact> {
        let mut out: Vec<Fact> = Vec::new();
        let mut add = |name, value: Option<String>| out.extend(value.map(|v| (name, v)));
        let size = |w: &str, h: &str| Some(format!("{} × {}", s.number(w)?, s.number(h)?));
        add("Description", s.text("System.FileDescription"));
        add("Product", s.text("System.Software.ProductName"));
        add("File version", s.text("System.FileVersion"));
        add("Product version", s.text("System.Software.ProductVersion"));
        add("Company", s.text("System.Company"));
        add("Original name", s.text("System.OriginalFileName"));
        add("Title", s.text("System.Title"));
        add("Artist", s.text("System.Music.Artist"));
        add("Album", s.text("System.Music.AlbumTitle"));
        add("Year", s.text("System.Media.Year").filter(|y| y != "0"));
        add("Genre", s.text("System.Music.Genre"));
        add("Duration", s.number("System.Media.Duration").map(|t| duration((t / 1e7).round() as u64)));
        add("Frame size", size("System.Video.FrameWidth", "System.Video.FrameHeight"));
        add("Frames per second", s.number("System.Video.FrameRate").map(|n| short(n / 1000.0)));
        add("Bit rate of the video, kbit/s", s.number("System.Video.EncodingBitrate").map(|n| format!("{:.0}", n / 1000.0)));
        add("Bit rate of the sound, kbit/s", s.number("System.Audio.EncodingBitrate").map(|n| format!("{:.0}", n / 1000.0)));
        add("Sample rate, kHz", s.number("System.Audio.SampleRate").map(|n| short(n / 1000.0)));
        add("Channels", s.number("System.Audio.ChannelCount").map(|n| n.to_string()));
        add("Copyright", s.text("System.Copyright"));
        out
    }

    /// Said about a photo in one line.
    pub fn photo(path: &Path) -> Vec<String> {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let name = HSTRING::from(path.to_string_lossy().replace('/', "\\"));
        let store = unsafe { SHGetPropertyStoreFromParsingName(&name, None, GPS_BESTEFFORT) };
        let mut out: Vec<Option<String>> = Vec::new();
        if let Ok(s) = store.map(Store) {
            out.push(s.text("System.Photo.CameraModel"));
            out.push(s.number("System.Photo.ExposureTime").map(|t| match t < 0.4 {
                true => format!("1/{:.0} s", 1.0 / t),
                false => format!("{} s", short(t)),
            }));
            out.push(s.number("System.Photo.FNumber").map(|n| format!("f/{}", short(n))));
            out.push(s.number("System.Photo.ISOSpeed").map(|n| format!("ISO {n}")));
            out.push(s.number("System.Photo.FocalLength").map(|n| format!("{} mm", short(n))));
        }
        if com {
            unsafe { CoUninitialize() };
        }
        out.into_iter().flatten().collect()
    }
}

#[cfg(not(windows))]
mod system {
    use super::*;

    /// Only Windows tells what is written in such files.
    pub fn read(_: &Path, _: &Path) -> Vec<Fact> {
        Vec::new()
    }

    pub fn photo(_: &Path) -> Vec<String> {
        Vec::new()
    }
}

pub use system::photo;

/// How the camera was held: a number from 1 to 8 as in EXIF, 1 means upright.
pub fn orientation(path: &Path) -> u8 {
    let mut head = Vec::new();
    if crate::fs::open_local(path).and_then(|f| f.take(1 << 17).read_to_end(&mut head)).is_err() {
        return 1;
    }
    exif(&head).unwrap_or(1)
}

fn exif(jpeg: &[u8]) -> Option<u8> {
    if jpeg.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = 2;
    loop {
        let (mark, size) = (jpeg.get(at..at + 2)?, jpeg.get(at + 2..at + 4)?);
        let size = u16::from_be_bytes([size[0], size[1]]) as usize;
        // The picture itself begins.
        if mark[0] != 0xFF || mark[1] == 0xDA {
            return None;
        }
        if mark[1] == 0xE1 {
            if let Some(tiff) = jpeg.get(at + 4..(at + 2 + size).min(jpeg.len()))?.strip_prefix(b"Exif\0\0") {
                return tiff_orientation(tiff);
            }
        }
        at += 2 + size;
    }
}

fn tiff_orientation(tiff: &[u8]) -> Option<u8> {
    let big = tiff.get(..2)? == b"MM";
    let two = |at: usize| tiff.get(at..at + 2).map(|b| if big { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) });
    let (a, b) = (two(4)? as usize, two(6)? as usize);
    let table = if big { a << 16 | b } else { b << 16 | a };
    let tag = (0..two(table)? as usize).map(|i| table + 2 + i * 12).find(|t| two(*t) == Some(0x0112))?;
    two(tag + 8).map(|v| v as u8).filter(|v| (1..=8).contains(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_the_camera_was_held() {
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2, 0xFF, 0xE1, 0, 34];
        jpeg.extend(b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0");
        assert_eq!(exif(&jpeg), Some(6));
        assert_eq!(exif(&jpeg[..20]), None);
        assert_eq!(exif(b"GIF89a"), None);
        for n in 0..jpeg.len() {
            exif(&jpeg[..n]);
        }
    }

    #[test]
    fn times_and_pages() {
        assert_eq!((duration(205).as_str(), duration(3723).as_str()), ("3:25", "1:02:03"));
        assert_eq!((short(44.1), short(48.0), short(23.976)), ("44.1".into(), "48".into(), "23.98".into()));
        let page = page("a_b.mp3", &[("Title", "*One*\n two".into())]);
        assert_eq!(page, "# a\\_b\\.mp3\n\n**Title:** \\*One\\* two  \n");
        assert!(is_known(Path::new("a.MP3")) && is_known(Path::new("b.dll")) && !is_known(Path::new("c.txt")));
    }

    #[cfg(windows)]
    #[test]
    fn a_program_of_the_system() {
        let file = Path::new(r"C:\Windows\explorer.exe");
        let facts = read(file, file);
        let value = |name: &str| facts.iter().find(|f| f.0 == name).map(|f| f.1.clone()).unwrap_or_default();
        assert!(["x64", "ARM64"].contains(&value("Processor").as_str()), "{facts:?}");
        assert!(value("File version").contains('.') && value("Company").contains("Microsoft"), "{facts:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_sound() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.wav");
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + 176_400u32).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xAC\0\0\x10\xB1\x02\0\x04\0\x10\0data");
        wav.extend(176_400u32.to_le_bytes());
        wav.resize(wav.len() + 176_400, 0);
        std::fs::write(&file, wav).unwrap();
        let facts = read(&file, &file);
        println!("{facts:?}");
        assert!(facts.contains(&("Duration", "0:01".into())));
        // The same under a name that says something else.
        for name in ["a.log", "b.bak", "c"] {
            let wrong = dir.path().join(name);
            std::fs::copy(&file, &wrong).unwrap();
            let typed = crate::view::FileView::open(&wrong).unwrap().typed();
            assert_eq!(read(&wrong, &typed), facts, "{name}");
        }
        assert!(facts.contains(&("Channels", "2".into())) && facts.contains(&("Sample rate, kHz", "44.1".into())));
    }
}
