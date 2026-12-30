//! Files that go to other programs and come from them with the mouse, and the
//! context menu that Windows itself has for files.
//!
//! Dragging runs in a thread of its own: Windows does not return from it until
//! the button is released, and the window has to show the target meanwhile. The
//! menu has another one, because programs that add their items to it can be slow.

use commander_core::fs;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::{implement, w, Interface, Ref, Result, PCSTR, PCWSTR, PSTR};
use windows::Win32::Foundation::{
    ERROR_CANCELLED, E_FAIL, HGLOBAL, HWND, LPARAM, LRESULT, POINT, POINTL, WPARAM,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::{
    CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0,
    TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_ESCAPE, VK_LBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, BHID_SFObject, BHID_SFUIObject, CLSID_DragDropHelper, DragQueryFileW, IContextMenu, IContextMenu2,
    IContextMenu3, IDropTargetHelper, ILFree, IShellFolder, IShellItem, SHCreateDataObject,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName,
    CMF_CANRENAME, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO,
    CMINVOKECOMMANDINFOEX, GCS_VERBW, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW, GetMessageW,
    GetWindowThreadProcessId, PostMessageW, PostThreadMessageW, RegisterClassW, SetForegroundWindow, TrackPopupMenuEx,
    TranslateMessage, HMENU, MSG, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_DRAWITEM,
    WM_INITMENUPOPUP, WM_KEYDOWN, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// What happens to the files when the button is released.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    None,
    Copy,
    Move,
}

/// What the keyboard and the other program say.
#[derive(Clone, Copy, Debug, Default)]
pub struct Wish {
    pub ctrl: bool,
    pub shift: bool,
    pub can_copy: bool,
    pub can_move: bool,
}

impl Wish {
    /// The keys are stronger than the settings, what the other program allows is
    /// stronger than both. A copy may replace a move, but nothing is ever moved
    /// that was meant to be copied.
    pub fn action(self, moves: bool) -> Action {
        let moving = if self.ctrl { false } else { self.shift || moves };
        match (moving && self.can_move, self.can_copy) {
            (true, _) => Action::Move,
            (_, true) => Action::Copy,
            _ => Action::None,
        }
    }
}

/// The window that takes the files.
pub trait Taker {
    /// The files hang over this place of the window, in pixels.
    fn over(&self, files: &[PathBuf], wish: Wish, x: i32, y: i32) -> Action;
    fn left(&self);
    fn take(&self, files: Vec<PathBuf>, wish: Wish, x: i32, y: i32) -> Action;
}

// ------------------------------------------------------------ Data

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

fn format(id: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: id,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn named(name: PCWSTR) -> u16 {
    // SAFETY: the name is a constant with a zero at its end.
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

/// Paths of files on other computers; only this program understands them.
fn far_format() -> u16 {
    named(w!("Commander remote files"))
}

fn put(data: &IDataObject, id: u16, bytes: &[u8]) -> Result<()> {
    // SAFETY: the memory is as large as the bytes; the object owns it afterwards.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
        let to = GlobalLock(memory).cast::<u8>();
        if to.is_null() {
            return Err(E_FAIL.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len());
        let _ = GlobalUnlock(memory);
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: memory },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        data.SetData(&format(id), &medium, true)
    }
}

fn get<T>(data: &IDataObject, id: u16, read: impl FnOnce(HGLOBAL) -> T) -> Option<T> {
    // SAFETY: the format asks for global memory, and it is freed only once.
    unsafe {
        let mut medium = data.GetData(&format(id)).ok()?;
        let out = (medium.tymed == TYMED_HGLOBAL.0 as u32).then(|| read(medium.u.hGlobal));
        ReleaseStgMedium(&mut medium);
        out
    }
}

fn bytes(memory: HGLOBAL) -> Vec<u8> {
    // SAFETY: the memory is locked while it is read, its size is known.
    unsafe {
        let from = GlobalLock(memory).cast::<u8>();
        if from.is_null() {
            return Vec::new();
        }
        let out = std::slice::from_raw_parts(from, GlobalSize(memory)).to_vec();
        let _ = GlobalUnlock(memory);
        out
    }
}

fn number(data: &IDataObject, name: PCWSTR) -> Option<u32> {
    let bytes = get(data, named(name), bytes)?;
    Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?))
}

fn files_of(data: &IDataObject) -> Vec<PathBuf> {
    let list = get(data, CF_HDROP.0, |memory| {
        let drop = HDROP(memory.0);
        // SAFETY: the buffer is as long as the name and its zero.
        unsafe {
            (0..DragQueryFileW(drop, u32::MAX, None))
                .map(|i| {
                    let mut name = vec![0; DragQueryFileW(drop, i, None) as usize + 1];
                    let n = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                    PathBuf::from(std::ffi::OsString::from_wide(&name[..n]))
                })
                .collect::<Vec<_>>()
        }
    });
    list.filter(|l| !l.is_empty()).unwrap_or_else(|| {
        let text = get(data, far_format(), bytes).unwrap_or_default();
        String::from_utf8_lossy(&text).trim_end_matches('\0').lines().filter_map(fs::typed).collect()
    })
}

/// The names of the shell for files.
struct Ids(Vec<*const ITEMIDLIST>);

impl Ids {
    fn of(files: &[PathBuf]) -> Result<Ids> {
        let mut ids = Ids(Vec::new());
        for f in files {
            let mut id = std::ptr::null_mut();
            // SAFETY: the path ends with a zero; the result is freed below.
            unsafe { SHParseDisplayName(PCWSTR(wide(f).as_ptr()), None, &mut id, 0, None)? };
            ids.0.push(id);
        }
        Ok(ids)
    }
}

impl Drop for Ids {
    fn drop(&mut self) {
        for id in &self.0 {
            // SAFETY: made by the shell for us, not used any more.
            unsafe { ILFree(Some(*id)) };
        }
    }
}

fn data_of(files: &[PathBuf]) -> Result<IDataObject> {
    if files.iter().any(|f| fs::is_remote(f)) {
        // SAFETY: an empty object that can be filled.
        let data: IDataObject = unsafe { SHCreateDataObject(None, None, None)? };
        let text: Vec<String> = files.iter().map(|f| fs::show(f)).collect();
        put(&data, far_format(), text.join("\n").as_bytes())?;
        return Ok(data);
    }
    let ids = Ids::of(files)?;
    // SAFETY: the names live until the array has copied them.
    unsafe { SHCreateShellItemArrayFromIDLists(&ids.0)?.BindToHandler(None, &BHID_DataObject) }
}

// ------------------------------------------------------------ Out

/// How a drag has ended.
#[derive(Debug, PartialEq)]
pub enum End {
    /// Nothing has to be done: the one who took the files has done everything.
    Done,
    /// The other program expects the originals to be deleted here. That is not
    /// done: it does not tell which files it has really got.
    Left,
    Failed(String),
}

/// Our own window has taken the files, so nobody waits for anything.
static TAKEN: Mutex<bool> = Mutex::new(false);

/// The thread that is dragging, 0 is none.
static DRAGGING: AtomicU32 = AtomicU32::new(0);

/// Escape: the window has the keyboard, but Windows waits for the key there.
pub fn cancel_drag() {
    let thread = DRAGGING.load(Ordering::SeqCst);
    if thread != 0 {
        // SAFETY: only a message; the thread may be gone already.
        let _ = unsafe { PostThreadMessageW(thread, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(1)) };
    }
}

/// The button is still pressed. `done` is called in another thread.
pub fn drag(window: isize, files: Vec<PathBuf>, done: impl FnOnce(End) + Send + 'static) {
    std::thread::spawn(move || {
        // SAFETY: the thread is ours and ends with this closure.
        let end = unsafe {
            let ours = GetCurrentThreadId();
            let theirs = GetWindowThreadProcessId(HWND(window as _), None);
            // Without it this thread does not know the state of the mouse.
            let _ = AttachThreadInput(ours, theirs, true);
            let end = OleInitialize(None).and_then(|()| {
                let data = data_of(&files)?;
                *TAKEN.lock().unwrap() = false;
                // A quick click is over before the files are ready.
                if GetKeyState(VK_LBUTTON.0 as i32) >= 0 {
                    return Ok(End::Done);
                }
                let allowed = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
                DRAGGING.store(ours, Ordering::SeqCst);
                let effect = SHDoDragDrop(None, &data, None, allowed);
                DRAGGING.store(0, Ordering::SeqCst);
                let effect = effect?;
                let performed = number(&data, w!("Performed DropEffect"));
                let waits = effect == DROPEFFECT_MOVE && performed == Some(DROPEFFECT_MOVE.0);
                let left = waits && !*TAKEN.lock().unwrap() && files.iter().any(|f| f.exists());
                Ok(if left { End::Left } else { End::Done })
            });
            let _ = AttachThreadInput(ours, theirs, false);
            end
        };
        done(end.unwrap_or_else(|e| End::Failed(e.message())));
    });
}

// ------------------------------------------------------------ In

#[implement(IDropTarget)]
struct Target {
    window: HWND,
    taker: Box<dyn Taker>,
    files: RefCell<Vec<PathBuf>>,
    /// Draws the picture of the files under the mouse.
    helper: Option<IDropTargetHelper>,
}

impl Target {
    fn wish(keys: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT) -> Wish {
        Wish {
            ctrl: keys.contains(MK_CONTROL),
            shift: keys.contains(MK_SHIFT),
            can_copy: allowed.contains(DROPEFFECT_COPY),
            can_move: allowed.contains(DROPEFFECT_MOVE),
        }
    }

    fn inside(&self, at: &POINTL) -> POINT {
        let mut p = POINT { x: at.x, y: at.y };
        // SAFETY: the window is alive as long as it is registered.
        let _ = unsafe { ScreenToClient(self.window, &mut p) };
        p
    }

    fn over(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, allowed: DROPEFFECT) -> DROPEFFECT {
        let p = self.inside(at);
        let files = self.files.borrow();
        let action = match files.is_empty() {
            true => Action::None,
            false => self.taker.over(&files, Self::wish(keys, allowed), p.x, p.y),
        };
        match action {
            Action::None => DROPEFFECT_NONE,
            Action::Copy => DROPEFFECT_COPY,
            Action::Move => DROPEFFECT_MOVE,
        }
    }
}

// SAFETY (all of them): the pointers are those that OLE promises to be valid.
impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let data = data.ok()?;
        self.files.replace(files_of(data));
        unsafe {
            *effect = self.over(keys, at, *effect);
            if let Some(h) = &self.helper {
                let _ = h.DragEnter(self.window, data, &POINT { x: at.x, y: at.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            *effect = self.over(keys, at, *effect);
            if let Some(h) = &self.helper {
                let _ = h.DragOver(&POINT { x: at.x, y: at.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.files.take();
        self.taker.left();
        if let Some(h) = &self.helper {
            let _ = unsafe { h.DragLeave() };
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let data = data.ok()?;
        let allowed = unsafe { *effect };
        // Archivers unpack the files only now, and give other names than before.
        let mut files = files_of(data);
        if files.is_empty() {
            files = self.files.take();
        }
        self.files.take();
        let p = self.inside(at);
        let action = match files.is_empty() {
            true => Action::None,
            false => self.taker.take(files, Target::wish(keys, allowed), p.x, p.y),
        };
        self.taker.left();
        let done = match action {
            Action::None => DROPEFFECT_NONE,
            Action::Copy => DROPEFFECT_COPY,
            Action::Move => {
                // This program moves the files by itself, later and with all the
                // questions. The other one must not delete anything, so it is told
                // that nothing is left for it to do.
                *TAKEN.lock().unwrap() = true;
                let _ = put(data, named(w!("Performed DropEffect")), &DROPEFFECT_NONE.0.to_le_bytes());
                let _ = put(data, named(w!("Logical Performed DropEffect")), &DROPEFFECT_MOVE.0.to_le_bytes());
                DROPEFFECT_NONE
            }
        };
        unsafe {
            if let Some(h) = &self.helper {
                let _ = h.Drop(data, &POINT { x: at.x, y: at.y }, done);
            }
            *effect = done;
            if action != Action::None {
                let _ = SetForegroundWindow(self.window);
            }
        }
        Ok(())
    }
}

/// Lets the window take files instead of what winit does with them.
pub fn accept(window: isize, taker: Box<dyn Taker>) -> bool {
    let window = HWND(window as _);
    // SAFETY: called in the thread of the window; winit has started OLE there.
    unsafe {
        let helper = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
        let target: IDropTarget = Target { window, taker, files: Default::default(), helper }.into();
        let _ = RevokeDragDrop(window);
        RegisterDragDrop(window, &target).is_ok()
    }
}

// ------------------------------------------------------------ The menu of Windows

pub enum About {
    /// All of them in one folder.
    Files(Vec<PathBuf>),
    /// The empty place of a folder.
    Folder(PathBuf),
}

#[derive(Debug, PartialEq)]
pub enum Chosen {
    Nothing,
    /// Something has been done, the panels may be outdated.
    Done,
    /// The program itself has to do this one.
    Rename,
    Failed(String),
}

struct Request {
    window: isize,
    about: About,
    /// In the window, in pixels.
    at: (i32, i32),
    done: Box<dyn FnOnce(Chosen) + Send>,
}

static REQUESTS: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());

thread_local! {
    /// The menu that is open: some of its parts are drawn by those who added them.
    static OPEN: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

pub fn show_menu(window: isize, about: About, at: (i32, i32), done: impl FnOnce(Chosen) + Send + 'static) {
    static WINDOW: OnceLock<isize> = OnceLock::new();
    let ours = *WINDOW.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || menu_thread(tx));
        rx.recv().unwrap_or(0)
    });
    if ours == 0 {
        return done(Chosen::Failed(String::new()));
    }
    REQUESTS.lock().unwrap().push_back(Request { window, about, at, done: Box::new(done) });
    // SAFETY: the window lives as long as the program.
    let _ = unsafe { PostMessageW(Some(HWND(ours as _)), WM_APP, WPARAM(0), LPARAM(0)) };
}

/// It never ends: commands of the menu may still have windows there.
fn menu_thread(ready: std::sync::mpsc::Sender<isize>) {
    // SAFETY: a usual window procedure and message loop.
    unsafe {
        let _ = OleInitialize(None);
        let class = w!("CommanderMenu");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(menu_window), lpszClassName: class, ..Default::default() });
        let window =
            CreateWindowExW(WS_EX_TOOLWINDOW, class, None, WS_POPUP, 0, 0, 0, 0, None, None, None, None);
        let _ = ready.send(window.map_or(0, |w| w.0 as isize));
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

unsafe extern "system" fn menu_window(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_APP => {
            // One menu at a time.
            if !BUSY.replace(true) {
                while let Some(r) = next_request() {
                    let chosen = unsafe { run_menu(window, &r) };
                    (r.done)(chosen.unwrap_or_else(|e| match e.code() == ERROR_CANCELLED.to_hresult() {
                        true => Chosen::Nothing,
                        false => Chosen::Failed(e.message()),
                    }));
                }
                BUSY.set(false);
            }
            LRESULT(0)
        }
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
            let menu = OPEN.with_borrow(|m| m.clone());
            if let Some(m) = menu.as_ref().and_then(|m| m.cast::<IContextMenu3>().ok()) {
                let mut out = LRESULT(0);
                if unsafe { m.HandleMenuMsg2(message, w, l, Some(&mut out)) }.is_ok() {
                    return out;
                }
            } else if let Some(m) = menu.and_then(|m| m.cast::<IContextMenu2>().ok()) {
                if unsafe { m.HandleMenuMsg(message, w, l) }.is_ok() {
                    return LRESULT((message != WM_INITMENUPOPUP) as isize);
                }
            }
            unsafe { DefWindowProcW(window, message, w, l) }
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

fn next_request() -> Option<Request> {
    REQUESTS.lock().unwrap().pop_front()
}

unsafe fn menu_of(window: HWND, about: &About) -> Result<IContextMenu> {
    match about {
        About::Files(files) => {
            let ids = Ids::of(files)?;
            unsafe { SHCreateShellItemArrayFromIDLists(&ids.0)?.BindToHandler(None, &BHID_SFUIObject) }
        }
        About::Folder(path) => unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide(path).as_ptr()), None)?;
            let folder: IShellFolder = item.BindToHandler(None, &BHID_SFObject)?;
            folder.CreateViewObject(window)
        },
    }
}

struct Popup(HMENU);

impl Drop for Popup {
    fn drop(&mut self) {
        OPEN.take();
        // SAFETY: ours, not shown any more.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

unsafe fn run_menu(ours: HWND, r: &Request) -> Result<Chosen> {
    const FIRST: u32 = 1;
    // The metadata of Windows do not have it.
    const CMIC_MASK_UNICODE: u32 = 0x4000;
    let main = HWND(r.window as _);
    unsafe {
        let menu = menu_of(main, &r.about)?;
        let popup = Popup(CreatePopupMenu()?);
        let one = matches!(&r.about, About::Files(f) if f.len() == 1);
        let flags = if one { CMF_NORMAL | CMF_CANRENAME } else { CMF_NORMAL };
        menu.QueryContextMenu(popup.0, 0, FIRST, 0x7fff, flags).ok()?;
        OPEN.set(Some(menu.clone()));
        let mut at = POINT { x: r.at.0, y: r.at.1 };
        let _ = ClientToScreen(main, &mut at);
        // Otherwise a click beside the menu would not close it.
        let _ = SetForegroundWindow(ours);
        let id = TrackPopupMenuEx(popup.0, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.x, at.y, ours, None).0;
        let _ = PostMessageW(Some(ours), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = SetForegroundWindow(main);
        if id <= 0 {
            return Ok(Chosen::Nothing);
        }
        let id = (id as u32 - FIRST) as usize;
        let mut verb = [0u16; 80];
        let known = menu.GetCommandString(id, GCS_VERBW, None, PSTR(verb.as_mut_ptr().cast()), 79).is_ok();
        let end = verb.iter().position(|c| *c == 0).unwrap_or(0);
        if known && String::from_utf16_lossy(&verb[..end]) == "rename" {
            return Ok(Chosen::Rename);
        }
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
            hwnd: main,
            // Numbers are passed in place of the names.
            lpVerb: PCSTR(id as *const u8),
            lpVerbW: PCWSTR(id as *const u16),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: at,
            ..Default::default()
        };
        menu.InvokeCommand((&raw const info).cast::<CMINVOKECOMMANDINFO>())?;
        Ok(Chosen::Done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_drop_does() {
        let any = Wish { can_copy: true, can_move: true, ..Default::default() };
        let (ctrl, shift) = (Wish { ctrl: true, ..any }, Wish { shift: true, ..any });
        assert_eq!([false, true].map(|m| any.action(m)), [Action::Copy, Action::Move]);
        assert_eq!([false, true].map(|m| ctrl.action(m)), [Action::Copy; 2]);
        assert_eq!([false, true].map(|m| shift.action(m)), [Action::Move; 2]);
        // The other program does not give its files away.
        assert_eq!(Wish { can_move: false, ..shift }.action(true), Action::Copy);
        // It wants to get rid of them, but nobody has asked for that.
        assert_eq!(Wish { can_copy: false, ..any }.action(false), Action::None);
        assert_eq!(Wish { can_copy: false, ..shift }.action(false), Action::Move);
        assert_eq!(Wish::default().action(true), Action::None);
    }

    #[test]
    fn files_in_and_out() {
        let t = tempfile::tempdir().unwrap();
        let files = ["Бета log.txt", "a & b", "папка", "папка\\внутри.txt"].map(|n| t.path().join(n));
        std::fs::write(&files[0], "1").unwrap();
        std::fs::write(&files[1], "2").unwrap();
        std::fs::create_dir(&files[2]).unwrap();
        std::fs::write(&files[3], "3").unwrap();
        // SAFETY: the thread of the test.
        unsafe { OleInitialize(None).unwrap() };
        let data = data_of(&files).unwrap();
        let mut got = files_of(&data);
        got.sort();
        let mut wanted = files.to_vec();
        wanted.sort();
        assert_eq!(got, wanted);
        put(&data, named(w!("Performed DropEffect")), &2u32.to_le_bytes()).unwrap();
        assert_eq!(number(&data, w!("Performed DropEffect")), Some(2));
        assert!(data_of(&[t.path().join("none")]).is_err());
    }

    #[test]
    fn menus_of_windows() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("sub")).unwrap();
        let files = ["a.txt", "b.txt", "sub/c.txt"].map(|n| t.path().join(n.replace('/', "\\")));
        files.iter().for_each(|f| std::fs::write(f, "1").unwrap());
        // SAFETY: the thread of the test; the menu is not shown.
        unsafe {
            OleInitialize(None).unwrap();
            for (i, about) in [
                About::Files(files[..1].to_vec()),
                About::Files(files[..2].to_vec()),
                About::Files(vec![t.path().join("sub")]),
                About::Folder(t.path().to_path_buf()),
            ]
            .iter()
            .enumerate()
            {
                let menu = menu_of(HWND::default(), about).unwrap_or_else(|e| panic!("{i}: {e}"));
                let popup = Popup(CreatePopupMenu().unwrap());
                let count = menu.QueryContextMenu(popup.0, 0, 1, 0x7fff, CMF_NORMAL);
                assert!(count.is_ok() && count.0 & 0xffff > 0);
            }
            // Windows has none for files from different folders, as in the results
            // of a search. The desktop must not be asked instead: it takes them for
            // "This PC".
            assert!(menu_of(HWND::default(), &About::Files(files.to_vec())).is_err());
        }
    }
}
