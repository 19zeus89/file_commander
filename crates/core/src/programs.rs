//! The programs that can edit a file: the ones that are installed, and the editor
//! that the system itself would take.

use crate::{fsutil, view};
use std::io::{self, Read};
use std::path::Path;

/// The value of the setting that means the editor of the system.
pub const SYSTEM: &str = "system";

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub name: String,
    /// For [`fsutil::run_with_file`].
    pub command: String,
}

#[cfg(windows)]
pub use os::{pick_file, pick_folder};

/// The installed programs by name. It takes a moment.
pub fn installed() -> Vec<Program> {
    let mut all = os::installed();
    all.retain(|p| !p.name.is_empty());
    all.sort_by_cached_key(|p| p.name.to_lowercase());
    // The same program is often in the menu twice.
    let mut seen = std::collections::HashSet::new();
    all.retain(|p| seen.insert(p.command.to_lowercase()));
    all
}

/// The name of the program that opens texts in this system.
pub fn system_name() -> Option<String> {
    os::text_editor_name().filter(|n| !n.is_empty())
}

/// Texts go to the program that the system has for them, whatever their extension
/// is: a script must not be started instead. Everything else goes to the program
/// for its type.
pub fn edit(file: &Path) -> io::Result<()> {
    let mut head = Vec::new();
    std::fs::File::open(file)?.take(64 << 10).read_to_end(&mut head)?;
    if view::is_binary(&head) && !os::can_run(file) && os::edit_by_type(file).is_ok() {
        return Ok(());
    }
    os::edit_text(file)
}

#[cfg(windows)]
pub(crate) use os::{activate, APPS};

#[cfg(windows)]
mod os {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use windows::core::{HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Storage::EnhancedStorage::{
        PKEY_AppUserModel_ID, PKEY_Link_Arguments, PKEY_Link_TargetParsingPath,
    };
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    /// Programs from the store have no file to start, only a name in this folder.
    pub const APPS: &str = r"shell:AppsFolder\";

    /// COM of a thread for as long as this value lives.
    struct Com(bool);

    impl Com {
        fn new() -> Com {
            Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() }
            }
        }
    }

    fn take(s: PWSTR) -> String {
        let text = unsafe { s.to_string() }.unwrap_or_default();
        unsafe { CoTaskMemFree(Some(s.0 as _)) };
        text
    }

    fn error(e: windows::core::Error) -> io::Error {
        // The codes of Windows inside of HRESULT have known texts.
        match e.code().0 as u32 {
            c if c >> 16 == 0x8007 => io::Error::from_raw_os_error((c & 0xffff) as i32),
            _ => io::Error::other(e.message()),
        }
    }

    /// The dialog of the system; blocks until it is closed.
    pub fn pick_folder(owner: isize, start: &Path) -> Option<PathBuf> {
        use windows::Win32::Foundation::HWND;
        let _com = Com::new();
        let ask = || -> windows::core::Result<PathBuf> {
            unsafe {
                let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
                dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
                let start = HSTRING::from(start.as_os_str());
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&start, None) {
                    let _ = dialog.SetFolder(&item);
                }
                dialog.Show(Some(HWND(owner as _)))?;
                Ok(PathBuf::from(take(dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?)))
            }
        };
        ask().ok()
    }

    /// The same for a file, also for one that is still to be written.
    pub fn pick_file(owner: isize, start: &Path, save: bool, extension: &str) -> Option<PathBuf> {
        use windows::Win32::Foundation::HWND;
        let _com = Com::new();
        let ask = || -> windows::core::Result<PathBuf> {
            unsafe {
                let kind = if save { &FileSaveDialog } else { &FileOpenDialog };
                let dialog: IFileDialog = CoCreateInstance(kind, None, CLSCTX_ALL)?;
                dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR)?;
                // Without an extension all files are shown.
                let any = if extension.is_empty() { "*" } else { extension };
                let (name, mask) = (HSTRING::from(extension), HSTRING::from(format!("*.{any}")));
                let kinds = [Common::COMDLG_FILTERSPEC { pszName: PCWSTR(mask.as_ptr()), pszSpec: PCWSTR(mask.as_ptr()) }];
                dialog.SetFileTypes(&kinds)?;
                if !extension.is_empty() {
                    dialog.SetDefaultExtension(&name)?;
                }
                if let Some(file) = start.file_name() {
                    dialog.SetFileName(&HSTRING::from(file))?;
                }
                let folder = HSTRING::from(start.parent().unwrap_or(start).as_os_str());
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&folder, None) {
                    let _ = dialog.SetFolder(&item);
                }
                dialog.Show(Some(HWND(owner as _)))?;
                Ok(PathBuf::from(take(dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?)))
            }
        };
        ask().ok()
    }

    pub fn installed() -> Vec<Program> {
        let _com = Com::new();
        // Of the programs from the store only those are of use that take texts.
        let takes_text = store_editors().unwrap_or_default();
        let mut out = menu(&takes_text).unwrap_or_default();
        let notepad = notepad();
        if !out.iter().any(|p| p.command.to_lowercase().contains("notepad.exe") || p.command.contains("WindowsNotepad")) {
            out.push(Program { name: "Notepad".into(), command: quote(&notepad) });
        }
        out
    }

    fn notepad() -> String {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{root}\notepad.exe")
    }

    fn quote(path: &str) -> String {
        format!("\"{path}\"")
    }

    fn store_editors() -> windows::core::Result<Vec<String>> {
        let mut out = Vec::new();
        unsafe {
            let all = SHAssocEnumHandlers(&HSTRING::from(".txt"), ASSOC_FILTER_NONE)?;
            loop {
                let mut one = [None];
                let mut n = 0;
                if all.Next(&mut one, Some(&mut n)).is_err() || n == 0 {
                    break;
                }
                let Some(h) = one[0].take() else { break };
                out.push(take(h.GetUIName()?));
            }
        }
        Ok(out)
    }

    /// What the start menu shows.
    fn menu(takes_text: &[String]) -> windows::core::Result<Vec<Program>> {
        let mut out = Vec::new();
        unsafe {
            let apps: IShellItem = SHCreateItemFromParsingName(&HSTRING::from("shell:AppsFolder"), None)?;
            let all: IEnumShellItems = apps.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut one = [None];
                let mut n = 0;
                if all.Next(&mut one, Some(&mut n)).is_err() || n == 0 {
                    break;
                }
                let Some(item) = one[0].take() else { break };
                let Ok(item) = windows::core::Interface::cast::<IShellItem2>(&item) else { continue };
                let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).map(take).unwrap_or_default();
                let text = |key| item.GetString(key).map(take).unwrap_or_default();
                let target = text(&PKEY_Link_TargetParsingPath);
                let command = if target.is_empty() {
                    let id = text(&PKEY_AppUserModel_ID);
                    if !id.contains('!') || !takes_text.contains(&name) {
                        continue;
                    }
                    quote(&format!("{APPS}{id}"))
                } else {
                    // With arguments it is a page or a tool of some program.
                    let file = target.rsplit('\\').next().unwrap_or_default().to_lowercase();
                    if !file.ends_with(".exe")
                        || file.contains("unins")
                        || !text(&PKEY_Link_Arguments).is_empty()
                        || !Path::new(&target).is_file()
                    {
                        continue;
                    }
                    quote(&target)
                };
                out.push(Program { name, command });
            }
        }
        Ok(out)
    }

    /// Opens a file with a program from the store.
    pub fn activate(id: &str, file: &Path) -> io::Result<()> {
        let _com = Com::new();
        let run = || -> windows::core::Result<()> {
            unsafe {
                let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file), None)?;
                let items: IShellItemArray = SHCreateShellItemArrayFromShellItem(&item)?;
                let m: IApplicationActivationManager =
                    CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
                // Otherwise its window could stay behind this one.
                let _ = CoAllowSetForegroundWindow(&m, None);
                m.ActivateForFile(&HSTRING::from(id), &items, &HSTRING::from("open")).map(|_| ())
            }
        };
        run().map_err(error)
    }

    fn for_texts(what: ASSOCSTR) -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ext = HSTRING::from(".txt");
        let r = unsafe {
            AssocQueryStringW(ASSOCF_NOTRUNCATE, what, &ext, PCWSTR::null(), Some(PWSTR(buf.as_mut_ptr())), &mut len)
        };
        let text = String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1).min(buf.len())]);
        (r.is_ok() && !text.is_empty()).then_some(text)
    }

    /// The program for ".txt"; Notepad if the user has never chosen one.
    fn text_editor() -> String {
        if let Some(id) = for_texts(ASSOCSTR_APPID).filter(|id| id.contains('!')) {
            return quote(&format!("{APPS}{id}"));
        }
        match for_texts(ASSOCSTR_EXECUTABLE) {
            Some(exe) if !exe.to_lowercase().ends_with("openwith.exe") && Path::new(&exe).is_file() => quote(&exe),
            _ => quote(&notepad()),
        }
    }

    pub fn text_editor_name() -> Option<String> {
        for_texts(ASSOCSTR_FRIENDLYAPPNAME)
    }

    pub fn edit_text(file: &Path) -> io::Result<()> {
        // The chosen program may have been removed.
        fsutil::run_with_file(&text_editor(), file).or_else(|_| fsutil::run_with_file(&quote(&notepad()), file))
    }

    /// Files that would be started and not opened.
    pub fn can_run(file: &Path) -> bool {
        let Some(ext) = file.extension().and_then(OsStr::to_str) else { return false };
        let ext = format!(".{}", ext.to_lowercase());
        let list = std::env::var("PATHEXT").unwrap_or_default().to_lowercase();
        list.split(';').any(|e| e == ext)
            || matches!(&*ext, ".lnk" | ".jar" | ".pyc" | ".pyw" | ".pyz" | ".scr" | ".msix" | ".appx")
            || unsafe { AssocIsDangerous(&HSTRING::from(ext)) }.as_bool()
    }

    pub fn edit_by_type(file: &Path) -> io::Result<()> {
        let _com = Com::new();
        let wide = |s: &OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let path = wide(file.as_os_str());
        let dir = wide(file.parent().unwrap_or(file).as_os_str());
        let run = |verb: PCWSTR| {
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
                lpVerb: verb,
                lpFile: PCWSTR(path.as_ptr()),
                lpDirectory: PCWSTR(dir.as_ptr()),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            unsafe { ShellExecuteExW(&mut info) }.map_err(error)
        };
        run(windows::core::w!("edit")).or_else(|_| run(PCWSTR::null()))
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;
    use std::process::Command;

    pub use super::unix::can_run;

    pub fn installed() -> Vec<Program> {
        let mut out = Vec::new();
        for dir in ["/Applications", "/System/Applications"].map(Into::into) {
            find(dir, 0, &mut out);
        }
        if let Some(home) = dirs::home_dir() {
            find(home.join("Applications"), 0, &mut out);
        }
        out
    }

    fn find(dir: std::path::PathBuf, depth: usize, out: &mut Vec<Program>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if path.extension().is_some_and(|x| x == "app") {
                let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                out.push(Program { name, command: format!("open -a \"{}\"", path.display()) });
            } else if depth < 1 && path.is_dir() {
                find(path, depth + 1, out);
            }
        }
    }

    pub fn text_editor_name() -> Option<String> {
        None
    }

    pub fn edit_text(file: &Path) -> io::Result<()> {
        fsutil::run_with_file("open -t", file)
    }

    pub fn edit_by_type(file: &Path) -> io::Result<()> {
        // It tells whether there was a program for the file.
        match Command::new("open").arg(file).status()?.success() {
            true => Ok(()),
            false => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod os {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    pub use super::unix::can_run;

    fn folders() -> Vec<PathBuf> {
        let system = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty());
        let system = system.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let mut all: Vec<PathBuf> = dirs::data_dir().into_iter().collect();
        all.extend(std::env::split_paths(&system));
        all.iter().map(|d| d.join("applications")).collect()
    }

    pub fn installed() -> Vec<Program> {
        let language = crate::i18n::system_language();
        let files = folders().into_iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten();
        files
            .filter(|e| e.path().extension().is_some_and(|x| x == "desktop"))
            .filter_map(|e| super::desktop_entry(&std::fs::read_to_string(e.path()).ok()?, &language))
            .collect()
    }

    fn text_editor() -> Option<Program> {
        let out = Command::new("xdg-mime").args(["query", "default", "text/plain"]).output().ok()?;
        let name = String::from_utf8(out.stdout).ok()?;
        let name = name.trim();
        let file = folders().into_iter().map(|d| d.join(name)).find(|f| !name.is_empty() && f.is_file())?;
        super::desktop_entry(&std::fs::read_to_string(file).ok()?, &crate::i18n::system_language())
    }

    pub fn text_editor_name() -> Option<String> {
        text_editor().map(|p| p.name)
    }

    pub fn edit_text(file: &Path) -> io::Result<()> {
        match text_editor() {
            Some(p) => fsutil::run_with_file(&p.command, file),
            None if can_run(file) => Err(io::ErrorKind::Unsupported.into()),
            None => fsutil::open_default(file),
        }
    }

    pub fn edit_by_type(file: &Path) -> io::Result<()> {
        fsutil::open_default(file)
    }
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::PermissionsExt;

    pub fn can_run(file: &std::path::Path) -> bool {
        std::fs::metadata(file).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
}

/// A program from the text of a ".desktop" file, if it is one that opens files in
/// a window of its own.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn desktop_entry(text: &str, language: &str) -> Option<Program> {
    let main = text.lines().skip_while(|l| l.trim() != "[Desktop Entry]").skip(1);
    let main: Vec<(&str, &str)> = main
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();
    let get = |key: &str| main.iter().find(|l| l.0 == key).map(|l| l.1);
    let on = |key| get(key) == Some("true");
    if get("Type") != Some("Application") || on("NoDisplay") || on("Hidden") || on("Terminal") {
        return None;
    }
    let exec = get("Exec")?;
    if !["%f", "%F", "%u", "%U"].iter().any(|c| exec.contains(c)) {
        return None;
    }
    // "@@" is a mark of Flatpak around the files.
    let words = exec.split_whitespace().filter(|w| !w.starts_with("@@") && !(w.len() == 2 && w.starts_with('%')));
    let command = words.collect::<Vec<_>>().join(" ").replace("%%", "%");
    let name = get(&format!("Name[{language}]")).or_else(|| get("Name"))?;
    Some(Program { name: name.into(), command })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_of_linux() {
        let text = "# x\n[Desktop Entry]\nType=Application\nName=Text Editor\nName[ru]=Редактор\n\
            Exec=\"/opt/my editor/run\" --new %U\n[Desktop Action w]\nName=New window\nExec=other %f\n";
        let p = desktop_entry(text, "ru").unwrap();
        assert_eq!((&*p.name, &*p.command), ("Редактор", "\"/opt/my editor/run\" --new"));
        assert_eq!(desktop_entry(text, "de").unwrap().name, "Text Editor");
        assert_eq!(desktop_entry(&text.replace("%U", ""), "ru"), None);
        assert_eq!(desktop_entry(&text.replace("Type=", "NoDisplay=true\nType="), "ru"), None);
        let flatpak = "[Desktop Entry]\nType=Application\nName=G\nExec=flatpak run --file-forwarding org.g @@u %U @@\n";
        assert_eq!(desktop_entry(flatpak, "ru").unwrap().command, "flatpak run --file-forwarding org.g");
    }

    #[cfg(windows)]
    #[test]
    fn programs_of_windows() {
        let all = installed();
        assert!(all.iter().any(|p| p.command.to_lowercase().contains("notepad")));
        assert!(all.iter().all(|p| p.command.starts_with('"') && p.command.ends_with('"')));
        for (name, run) in [("a.BAT", true), ("a.lnk", true), ("a.py", false), ("a.docx", false), ("a.png", false)] {
            // Python adds itself to the list of what can be started.
            assert!(os::can_run(Path::new(name)) == run || name == "a.py", "{name}");
        }
        let file = std::env::current_exe().unwrap();
        assert!(fsutil::run_with_file("\"shell:AppsFolder\\No.Such.Program_0000000000000!App\"", &file).is_err());
    }
}
