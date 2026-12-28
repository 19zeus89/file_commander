//! The storage of phones, tablets and cameras that are connected by a cable. They
//! have no drive letter; Windows speaks with them in MTP and shows their files as
//! objects with numbers instead of paths.
//!
//! A path here is `/storage/folder/file`; the first part is one of the storages of
//! the device. [`crate::fs`] makes usual paths of them.

use commander_ssh::{Item, Mode, Stat};
use std::io::{self, SeekFrom};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// The names of the devices that are connected now.
pub fn list() -> Vec<String> {
    os::list()
}

/// The phones that show folders but send nothing until the cable is connected
/// again. Windows remembers the folders, so nobody would notice it.
static LOST: Mutex<Vec<String>> = Mutex::new(Vec::new());
type Listener = Box<dyn Fn() + Send + Sync>;
static LISTENER: OnceLock<Listener> = OnceLock::new();

pub fn is_lost(phone: &str) -> bool {
    LOST.lock().unwrap().iter().any(|p| p == phone)
}

/// What to do about a phone that is lost.
pub fn lost_text() -> String {
    crate::tr("The device has stopped sending files. Disconnect the cable and connect it again")
}

/// Called from any thread when a phone has been lost or found.
pub fn listen(f: impl Fn() + Send + Sync + 'static) {
    let _ = LISTENER.set(Box::new(f));
}

#[cfg_attr(not(windows), allow(dead_code))]
fn set_lost(phone: &str, lost: bool) {
    let mut all = LOST.lock().unwrap();
    if all.iter().any(|p| p == phone) == lost {
        return;
    }
    if lost {
        all.push(phone.into());
    } else {
        all.retain(|p| p != phone);
    }
    drop(all);
    if let Some(f) = LISTENER.get() {
        f();
    }
}

pub fn stat(phone: &str, path: &[u8]) -> io::Result<Stat> {
    os::stat(phone, path)
}

/// Always asks the device. The other functions may use what it has said shortly
/// before.
pub fn read_dir(phone: &str, path: &[u8]) -> io::Result<Vec<Item>> {
    os::read_dir(phone, path)
}

pub fn create_dir(phone: &str, path: &[u8]) -> io::Result<()> {
    os::create_dir(phone, path)
}

/// A file or an empty folder.
pub fn remove(phone: &str, path: &[u8]) -> io::Result<()> {
    os::remove(phone, path)
}

/// Only another name in the same folder; the caller has to copy otherwise.
pub fn rename(phone: &str, from: &[u8], to: &[u8]) -> io::Result<()> {
    os::rename(phone, from, to)
}

/// Free and total bytes of the storage.
pub fn space(phone: &str, path: &[u8]) -> io::Result<Option<(u64, u64)>> {
    os::space(phone, path)
}

pub use os::File;

#[cfg_attr(not(windows), allow(dead_code))]
fn split(path: &[u8]) -> (&[u8], &[u8]) {
    let i = path.iter().rposition(|b| *b == b'/').unwrap_or(0);
    (if i == 0 { b"/" } else { &path[..i] }, path.get(i + 1..).unwrap_or_default())
}

#[cfg(windows)]
mod os {
    use super::*;
    use crate::tr;
    use commander_ssh::FileKind;
    use std::collections::HashMap;
    use std::sync::{Arc, Condvar};
    use std::time::{Duration, Instant};
    use windows::core::{Interface, Result as Win, HSTRING, PWSTR};
    use windows::Win32::Devices::PortableDevices::*;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Variant::{VT_DATE, VT_LPWSTR, VT_UI4};
    use windows::Win32::UI::Shell::SHStrDupW;

    /// The object that has the storages.
    const DEVICE: &str = "DEVICE";
    /// It is busy with another file.
    const BUSY: u32 = 0x8007_00aa;
    /// The answer of MTP that all is well.
    const OK: u32 = 0x2001;
    /// GetPartialObject64 of Android and GetPartialObject of MTP.
    const PARTS: [u32; 2] = [0x95c1, 0x101b];
    /// So long a listing is good for the questions about single files.
    const FRESH: Duration = Duration::from_secs(30);

    /// The objects of WPD may be used by every thread that has no apartment of its
    /// own, and only such threads come to them, see [`outside`].
    struct Free<T>(T);
    unsafe impl<T> Send for Free<T> {}
    unsafe impl<T> Sync for Free<T> {}

    /// Runs it in a thread that has no apartment; the one of the windows has.
    fn outside<T: Send>(f: impl FnOnce() -> T + Send) -> T {
        static MTA: OnceLock<bool> = OnceLock::new();
        MTA.get_or_init(|| unsafe { CoIncrementMTAUsage() }.is_ok());
        let (mut kind, mut more) = (APTTYPE_MTA, APTTYPEQUALIFIER_NONE);
        let _ = unsafe { CoGetApartmentType(&mut kind, &mut more) };
        if kind == APTTYPE_MTA {
            return f();
        }
        std::thread::scope(|s| s.spawn(f).join()).unwrap_or_else(|p| std::panic::resume_unwind(p))
    }

    struct Object {
        name: String,
        id: String,
        stat: Stat,
    }

    struct Device {
        content: Free<IPortableDeviceContent>,
        properties: Free<IPortableDeviceProperties>,
        device: Free<IPortableDevice>,
        /// The commands for a part of a file that are left to try. One part at a time.
        parts: Mutex<&'static [u32]>,
        line: Arc<Line>,
        folders: Mutex<HashMap<Vec<u8>, (Instant, Vec<Object>)>>,
    }

    /// The requests to a device go one after another; it gets stuck if they mix. A
    /// file that is written is one request.
    #[derive(Default)]
    struct Line {
        taken: Mutex<bool>,
        free: Condvar,
    }

    struct Turn(Arc<Line>);

    impl Drop for Turn {
        fn drop(&mut self) {
            *self.0.taken.lock().unwrap() = false;
            self.0.free.notify_one();
        }
    }

    static OPEN: Mutex<Option<HashMap<String, Arc<Device>>>> = Mutex::new(None);

    fn take(s: PWSTR) -> String {
        if s.is_null() {
            return String::new();
        }
        let text = unsafe { s.to_string() }.unwrap_or_default();
        unsafe { CoTaskMemFree(Some(s.0 as _)) };
        text
    }

    fn not_there() -> io::Error {
        io::Error::new(io::ErrorKind::NotFound, tr("There is no such file or folder"))
    }

    fn unsupported() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, tr("The device cannot do this"))
    }

    fn gone() -> io::Error {
        io::Error::new(io::ErrorKind::NotConnected, tr("The device is not connected"))
    }

    /// The error for people. A device that does not answer is opened again the
    /// next time.
    fn explain(phone: &str, e: windows::core::Error) -> io::Error {
        let code = e.code().0 as u32;
        match code {
            // Not open, not ready, does not function, not connected, no device.
            0x802a_0002 | 0x8007_0015 | 0x8007_001f | 0x8007_048f | 0x8007_0037 | 0x8007_01b1 | 0x8007_0016 => {
                forget(phone);
                gone()
            }
            0x8007_0002 | 0x8007_0003 | 0x8007_0490 => not_there(),
            0x8007_0005 => io::Error::new(io::ErrorKind::PermissionDenied, tr("Access is denied")),
            // Timeout or unreachable: it still shows folders, but sends no files.
            0x8007_0079 | 0x8007_0141 | 0x8007_05b4 => {
                forget(phone);
                set_lost(phone, true);
                io::Error::new(io::ErrorKind::TimedOut, lost_text())
            }
            BUSY => io::Error::new(io::ErrorKind::ResourceBusy, tr("The device is busy with another file")),
            0x8007_0032 | 0x8000_4001 => unsupported(),
            c if c >> 16 == 0x8007 => io::Error::from_raw_os_error((c & 0xffff) as i32),
            _ => io::Error::other(e.message()),
        }
    }

    fn forget(phone: &str) {
        if let Some(all) = OPEN.lock().unwrap().as_mut() {
            all.remove(phone);
        }
    }

    // ------------------------------------------------------------ Devices

    /// The names and what Windows calls them.
    fn devices() -> Win<Vec<(String, String)>> {
        let mut out: Vec<(String, String)> = Vec::new();
        unsafe {
            let m: IPortableDeviceManager = CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER)?;
            let _ = m.RefreshDeviceList();
            let mut n = 0;
            m.GetDevices(std::ptr::null_mut(), &mut n)?;
            let mut ids = vec![PWSTR::null(); n as usize];
            if n > 0 {
                m.GetDevices(ids.as_mut_ptr(), &mut n)?;
            }
            for id in ids.into_iter().take(n as usize).map(take) {
                // Flash drives are here, too, but they have a letter.
                if id.to_lowercase().contains("wpdbusenum") {
                    continue;
                }
                let text = |friendly: bool| {
                    let mut buf = [0u16; 256];
                    let mut len = buf.len() as u32;
                    let (id, to) = (HSTRING::from(&id), PWSTR(buf.as_mut_ptr()));
                    let r = match friendly {
                        true => m.GetDeviceFriendlyName(&id, to, &mut len),
                        false => m.GetDeviceDescription(&id, to, &mut len),
                    };
                    let end = buf.iter().position(|c| *c == 0).unwrap_or(0);
                    Some(String::from_utf16_lossy(&buf[..end])).filter(|t| r.is_ok() && !t.trim().is_empty())
                };
                let name = text(true).or_else(|| text(false)).unwrap_or_else(|| "MTP".into());
                let good = |c: char| if c < ' ' || r#"\/:*?"<>|"#.contains(c) { '_' } else { c };
                let name: String = name.trim().trim_end_matches('.').chars().map(good).collect();
                let taken = |n: &str| out.iter().any(|d| d.0 == n);
                let name = match taken(&name) {
                    true => (2..).map(|i| format!("{name} ({i})")).find(|n| !taken(n)).unwrap_or_default(),
                    false => name,
                };
                out.push((name, id));
            }
        }
        Ok(out)
    }

    pub fn list() -> Vec<String> {
        outside(|| {
            let names: Vec<String> = devices().unwrap_or_default().into_iter().map(|d| d.0).collect();
            let lost = LOST.lock().unwrap().clone();
            // It has to be taken away to be found again.
            lost.iter().filter(|p| !names.contains(p)).for_each(|p| set_lost(p, false));
            // The connection to one that is gone would not work after its return.
            if let Some(all) = OPEN.lock().unwrap().as_mut() {
                all.retain(|name, _| names.contains(name));
            }
            names
        })
    }

    fn values() -> Win<IPortableDeviceValues> {
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
    }

    fn open(id: &str) -> Win<Device> {
        unsafe {
            let info = values()?;
            info.SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("Commander"))?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, SECURITY_IMPERSONATION)?;
            let device: IPortableDevice = CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER)?;
            let id = HSTRING::from(id);
            if device.Open(&id, &info).is_err() {
                // Some allow only to be read.
                info.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, GENERIC_READ)?;
                device.Open(&id, &info)?;
            }
            let content = device.Content()?;
            let properties = content.Properties()?;
            Ok(Device {
                content: Free(content),
                properties: Free(properties),
                device: Free(device),
                parts: Mutex::new(&PARTS),
                line: Default::default(),
                folders: Default::default(),
            })
        }
    }

    const SECURITY_IMPERSONATION: u32 = 2 << 16;
    const GENERIC_READ: u32 = 0x8000_0000;

    fn device(phone: &str) -> io::Result<Arc<Device>> {
        // Two threads must not open it at once.
        let mut all = OPEN.lock().unwrap();
        let all = all.get_or_insert_default();
        if let Some(d) = all.get(phone) {
            return Ok(d.clone());
        }
        let id = devices().ok().and_then(|l| l.into_iter().find(|d| d.0 == phone)).ok_or_else(gone)?.1;
        let d = Arc::new(open(&id).map_err(|e| match e.code().0 as u32 {
            0x8007_0005 => io::Error::new(io::ErrorKind::PermissionDenied, tr("Access is denied")),
            _ => gone(),
        })?);
        all.insert(phone.to_string(), d.clone());
        Ok(d)
    }

    // ------------------------------------------------------------ Objects

    /// Days since the end of 1899, by the clock of this place.
    fn from_date(date: f64) -> Option<SystemTime> {
        use chrono::{Duration, Local, NaiveDate, TimeZone};
        let zero = NaiveDate::from_ymd_opt(1899, 12, 30)?.and_hms_opt(0, 0, 0)?;
        let t = zero.checked_add_signed(Duration::try_milliseconds((date * 86_400_000.0).round() as i64)?)?;
        Local.from_local_datetime(&t).earliest().map(SystemTime::from)
    }

    fn to_date(time: SystemTime) -> f64 {
        let zero = chrono::NaiveDate::from_ymd_opt(1899, 12, 30).and_then(|d| d.and_hms_opt(0, 0, 0));
        let t = chrono::DateTime::<chrono::Local>::from(time).naive_local();
        zero.map_or(0.0, |z| (t - z).num_milliseconds() as f64 / 86_400_000.0)
    }

    impl Device {
        fn turn(&self, wait: Duration) -> Win<Turn> {
            let taken = self.line.taken.lock().unwrap();
            let (mut taken, _) = self.line.free.wait_timeout_while(taken, wait, |t| *t).unwrap();
            if std::mem::replace(&mut *taken, true) {
                return Err(windows::Win32::Foundation::ERROR_BUSY.into());
            }
            Ok(Turn(self.line.clone()))
        }

        fn object(v: &IPortableDeviceValues, id: String) -> Object {
            unsafe {
                let text = |key| v.GetStringValue(key).map(take).ok().filter(|t| !t.is_empty());
                let kind = v.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE).unwrap_or_default();
                let dir = kind == WPD_CONTENT_TYPE_FOLDER || kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT;
                let file_name = text(&WPD_OBJECT_ORIGINAL_FILE_NAME);
                let modified = v.GetValue(&WPD_OBJECT_DATE_MODIFIED).ok().and_then(|d| {
                    let d = &d.Anonymous.Anonymous;
                    (d.vt == VT_DATE).then(|| from_date(d.Anonymous.date)).flatten()
                });
                Object {
                    // A name with a separator would be another path.
                    name: file_name.or_else(|| text(&WPD_OBJECT_NAME)).unwrap_or_else(|| id.clone()).replace('/', "_"),
                    id,
                    stat: Stat {
                        kind: if dir { FileKind::Dir } else { FileKind::File },
                        size: v.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE).unwrap_or(0),
                        mode: 0,
                        modified,
                    },
                }
            }
        }

        fn children(&self, id: &str) -> Win<Vec<Object>> {
            let _turn = self.turn(SHORT)?;
            let mut out = Vec::new();
            unsafe {
                let keys: IPortableDeviceKeyCollection =
                    CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)?;
                for key in [
                    WPD_OBJECT_ID,
                    WPD_OBJECT_NAME,
                    WPD_OBJECT_ORIGINAL_FILE_NAME,
                    WPD_OBJECT_CONTENT_TYPE,
                    WPD_OBJECT_SIZE,
                    WPD_OBJECT_DATE_MODIFIED,
                ] {
                    keys.Add(&key)?;
                }
                let mut found = Vec::new();
                let all = self.content.0.EnumObjects(0, &HSTRING::from(id), None)?;
                loop {
                    let mut ids = [PWSTR::null(); 64];
                    let mut n = 0;
                    let r = all.Next(&mut ids, &mut n);
                    r.ok()?;
                    found.extend(ids.into_iter().take(n as usize).map(take));
                    if n < 64 {
                        break;
                    }
                }
                if found.len() > 1 {
                    if id != DEVICE {
                        // One request for the whole folder. Its answer comes in many
                        // parts; it is enough that Windows remembers them.
                        let _ = self.bulk(|b, back| {
                            b.QueueGetValuesByObjectFormat(&WPD_OBJECT_FORMAT_ALL, &HSTRING::from(id), 1, &keys, back)
                        });
                    }
                    let list = id_list(&found)?;
                    out = self.bulk(|b, back| b.QueueGetValuesByObjectList(&list, &keys, back)).unwrap_or_default();
                }
                if out.len() != found.len() {
                    // The device cannot do that, or something has been deleted.
                    let value = |id: &String| self.properties.0.GetValues(&HSTRING::from(id), &keys).ok();
                    out = found.into_iter().filter_map(|id| Some(Self::object(&value(&id)?, id))).collect();
                }
            }
            Ok(out)
        }

        fn bulk(
            &self,
            ask: impl FnOnce(&IPortableDevicePropertiesBulk, &IPortableDevicePropertiesBulkCallback) -> Win<windows::core::GUID>,
        ) -> Win<Vec<Object>> {
            let b: IPortableDevicePropertiesBulk = self.properties.0.cast()?;
            let (send, answers) = std::sync::mpsc::channel();
            let back: IPortableDevicePropertiesBulkCallback = Bulk(send).into();
            let context = ask(&b, &back)?;
            unsafe { b.Start(&context)? };
            let mut out = Vec::new();
            loop {
                match answers.recv_timeout(Duration::from_secs(20)) {
                    Ok(Answer::Part(all)) => out.extend(all),
                    Ok(Answer::End(code)) => return code.ok().map(|()| out),
                    Err(_) => {
                        let _ = unsafe { b.Cancel(&context) };
                        return Err(windows::Win32::Foundation::ERROR_TIMEOUT.into());
                    }
                }
            }
        }

        /// Looks at the objects of a folder.
        fn with<T>(&self, phone: &str, path: &[u8], again: bool, f: impl FnOnce(&[Object]) -> T) -> io::Result<T> {
            if !again {
                let folders = self.folders.lock().unwrap();
                if let Some((_, all)) = folders.get(path).filter(|l| l.0.elapsed() < FRESH) {
                    return Ok(f(all));
                }
            }
            let id = self.id(phone, path)?;
            let all = match self.children(&id) {
                Ok(all) => all,
                Err(e) => {
                    // It takes a large file now; what was there before is better
                    // than nothing.
                    let folders = self.folders.lock().unwrap();
                    return match folders.get(path).filter(|_| e.code().0 as u32 == BUSY) {
                        Some((_, all)) => Ok(f(all)),
                        None => Err(explain(phone, e)),
                    };
                }
            };
            let out = f(&all);
            self.folders.lock().unwrap().insert(path.to_vec(), (Instant::now(), all));
            Ok(out)
        }

        fn find<T>(&self, phone: &str, path: &[u8], f: impl Fn(&Object) -> T) -> io::Result<T> {
            let (dir, name) = split(path);
            let name = String::from_utf8_lossy(name);
            self.with(phone, dir, false, |all| {
                let same = |o: &&Object| o.name == name;
                // The storages of Android do not mind the case of letters.
                let alike = |o: &&Object| o.name.to_lowercase() == name.to_lowercase();
                all.iter().find(same).or_else(|| all.iter().find(alike)).map(f)
            })?
            .ok_or_else(not_there)
        }

        fn id(&self, phone: &str, path: &[u8]) -> io::Result<String> {
            match path {
                b"/" => Ok(DEVICE.into()),
                p => self.find(phone, p, |o| o.id.clone()),
            }
        }

        fn change(&self, dir: &[u8], f: impl FnOnce(&mut Vec<Object>)) {
            if let Some((_, all)) = self.folders.lock().unwrap().get_mut(dir) {
                f(all);
            }
        }

        /// What is known about a folder that has another name now or is gone.
        fn forget(&self, path: &[u8]) {
            let inside = [path, b"/"].concat();
            self.folders.lock().unwrap().retain(|p, _| p != path && !p.starts_with(&inside));
        }

        fn command(&self, what: &PROPERTYKEY, fill: impl FnOnce(&IPortableDeviceValues) -> Win<()>) -> Win<IPortableDeviceValues> {
            unsafe {
                let ask = values()?;
                ask.SetGuidValue(&WPD_PROPERTY_COMMON_COMMAND_CATEGORY, &what.fmtid)?;
                ask.SetUnsignedIntegerValue(&WPD_PROPERTY_COMMON_COMMAND_ID, what.pid)?;
                fill(&ask)?;
                let answer = self.device.0.SendCommand(0, &ask)?;
                answer.GetErrorValue(&WPD_PROPERTY_COMMON_HRESULT)?.ok()?;
                Ok(answer)
            }
        }

        /// One command of MTP that brings data, from the beginning to the end. The
        /// number tells whether the device has agreed.
        fn fetch(&self, code: u32, params: &[u32], out: &mut Vec<u8>) -> Win<u32> {
            unsafe {
                let list: IPortableDevicePropVariantCollection =
                    CoCreateInstance(&PortableDevicePropVariantCollection, None, CLSCTX_INPROC_SERVER)?;
                for p in params {
                    let mut v = PROPVARIANT::default();
                    let inner = &mut *v.Anonymous.Anonymous;
                    inner.vt = VT_UI4;
                    inner.Anonymous.ulVal = *p;
                    list.Add(&v)?;
                }
                let start = patient(SHORT, || {
                    self.command(&WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_READ, |v| {
                        v.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPERATION_CODE, code)?;
                        v.SetIPortableDevicePropVariantCollectionValue(&WPD_PROPERTY_MTP_EXT_OPERATION_PARAMS, &list)
                    })
                })?;
                let context = HSTRING::from(take(start.GetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT)?));
                let total = start.GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE)? as usize;
                let mut read = || -> Win<()> {
                    let mut room = Vec::new();
                    while out.len() < total {
                        let want = (total - out.len()).min(1 << 20);
                        room.resize(want, 0);
                        let got = self.command(&WPD_COMMAND_MTP_EXT_READ_DATA, |v| {
                            v.SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, &context)?;
                            v.SetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, &room)?;
                            v.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_READ, want as u32)
                        })?;
                        let (mut data, mut len) = (std::ptr::null_mut(), 0);
                        got.GetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, &mut data, &mut len)?;
                        let n = got.GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_READ).unwrap_or(len);
                        if !data.is_null() {
                            out.extend_from_slice(std::slice::from_raw_parts(data, n.min(len) as usize));
                            CoTaskMemFree(Some(data as _));
                        }
                        if n == 0 || len == 0 {
                            return Err(windows::Win32::Foundation::ERROR_READ_FAULT.into());
                        }
                    }
                    Ok(())
                };
                let read = read();
                // Also after an error, or the device waits for ever.
                let end = self.command(&WPD_COMMAND_MTP_EXT_END_DATA_TRANSFER, |v| {
                    v.SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, &context)
                });
                read?;
                end?.GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_RESPONSE_CODE)
            }
        }

        /// Some bytes of a file, `None` if the device has no command for that. A
        /// transfer of the whole file must never be left in the middle: after that
        /// Android does not send any file until the cable is connected again.
        fn part(&self, id: &str, at: u64, size: u32) -> Win<Option<Vec<u8>>> {
            // The name of an object is made of its number.
            let Some(handle) = id.strip_prefix('o').and_then(|n| u32::from_str_radix(n, 16).ok()) else {
                return Ok(None);
            };
            let _turn = self.turn(SHORT)?;
            let mut left = self.parts.lock().unwrap_or_else(|e| e.into_inner());
            let (low, high) = (at as u32, (at >> 32) as u32);
            while let Some(code) = left.first() {
                let mut out = Vec::new();
                let answer = match code {
                    0x95c1 => self.fetch(*code, &[handle, low, high, size], &mut out),
                    _ if high > 0 => return Ok(None),
                    _ => self.fetch(*code, &[handle, low, size], &mut out),
                };
                match answer {
                    Ok(OK) => return Ok(Some(out)),
                    Ok(0x2009) => return Err(windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.into()),
                    // Not supported: by the device or by the driver.
                    Ok(0x2005) => {}
                    Err(e) if matches!(e.code().0 as u32, 0x8000_4001 | 0x8007_0032 | 0x8007_0057) => {}
                    Ok(_) => return Err(windows::Win32::Foundation::ERROR_READ_FAULT.into()),
                    Err(e) => return Err(e),
                }
                *left = &left[1..];
            }
            Ok(None)
        }

        fn delete(&self, phone: &str, path: &[u8]) -> io::Result<()> {
            let id = self.id(phone, path)?;
            let run = || -> Win<()> {
                let _turn = self.turn(SHORT)?;
                unsafe {
                    let ids = id_list(std::slice::from_ref(&id))?;
                    let mut results = None;
                    self.content.0.Delete(PORTABLE_DEVICE_DELETE_NO_RECURSION.0 as u32, &ids, &mut results)
                }
            };
            run().map_err(|e| explain(phone, e))?;
            self.change(split(path).0, |all| all.retain(|o| o.id != id));
            self.forget(path);
            Ok(())
        }
    }

    enum Answer {
        Part(Vec<Object>),
        End(windows::core::HRESULT),
    }

    /// Takes the answers for many objects at once.
    #[windows_core::implement(IPortableDevicePropertiesBulkCallback)]
    struct Bulk(std::sync::mpsc::Sender<Answer>);

    impl IPortableDevicePropertiesBulkCallback_Impl for Bulk_Impl {
        fn OnStart(&self, _: *const windows::core::GUID) -> Win<()> {
            Ok(())
        }

        fn OnProgress(
            &self,
            _: *const windows::core::GUID,
            all: windows::core::Ref<IPortableDeviceValuesCollection>,
        ) -> Win<()> {
            let all = all.ok()?;
            let mut out = Vec::new();
            unsafe {
                let mut n = 0;
                all.GetCount(&mut n)?;
                for i in 0..n {
                    let v = all.GetAt(i)?;
                    if let Ok(id) = v.GetStringValue(&WPD_OBJECT_ID).map(take) {
                        out.push(Device::object(&v, id));
                    }
                }
            }
            let _ = self.0.send(Answer::Part(out));
            Ok(())
        }

        fn OnEnd(&self, _: *const windows::core::GUID, code: windows::core::HRESULT) -> Win<()> {
            let _ = self.0.send(Answer::End(code));
            Ok(())
        }
    }

    fn id_list(ids: &[String]) -> Win<IPortableDevicePropVariantCollection> {
        unsafe {
            let list: IPortableDevicePropVariantCollection =
                CoCreateInstance(&PortableDevicePropVariantCollection, None, CLSCTX_INPROC_SERVER)?;
            for id in ids {
                let mut v = PROPVARIANT::default();
                let inner = &mut *v.Anonymous.Anonymous;
                inner.Anonymous.pwszVal = SHStrDupW(&HSTRING::from(id))?;
                inner.vt = VT_LPWSTR;
                list.Add(&v)?;
            }
            Ok(list)
        }
    }

    /// The storages belong to the device, as drives belong to a computer.
    fn inside_storage(path: &[u8]) -> io::Result<(&[u8], &[u8])> {
        match split(path) {
            (b"/", _) => Err(unsupported()),
            parts => Ok(parts),
        }
    }

    pub fn stat(phone: &str, path: &[u8]) -> io::Result<Stat> {
        outside(|| {
            let d = device(phone)?;
            if path == b"/" {
                return Ok(Stat { kind: FileKind::Dir, size: 0, mode: 0, modified: None });
            }
            d.find(phone, path, |o| o.stat)
        })
    }

    pub fn read_dir(phone: &str, path: &[u8]) -> io::Result<Vec<Item>> {
        outside(|| {
            let d = device(phone)?;
            let item = |o: &Object| Item { name: o.name.clone().into_bytes(), stat: o.stat, target: None };
            let all: Vec<Item> = d.with(phone, path, true, |all| all.iter().map(item).collect())?;
            if path == b"/" && all.is_empty() {
                // Asked again the next time: the device changes when it is unlocked.
                forget(phone);
                let text = "The device shows no files. Unlock it and allow the transfer of files on it";
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, tr(text)));
            }
            Ok(all)
        })
    }

    pub fn create_dir(phone: &str, path: &[u8]) -> io::Result<()> {
        outside(|| {
            let (dir, name) = inside_storage(path)?;
            let d = device(phone)?;
            if d.find(phone, path, |_| ()).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            let parent = d.id(phone, dir)?;
            let name = String::from_utf8_lossy(name).into_owned();
            let run = || -> Win<String> {
                let _turn = d.turn(SHORT)?;
                unsafe {
                    let v = description(&parent, &name)?;
                    v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER)?;
                    v.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_PROPERTIES_ONLY)?;
                    let mut id = PWSTR::null();
                    d.content.0.CreateObjectWithPropertiesOnly(&v, &mut id)?;
                    Ok(take(id))
                }
            };
            let id = run().map_err(|e| explain(phone, e))?;
            let stat = Stat { kind: FileKind::Dir, size: 0, mode: 0, modified: Some(SystemTime::now()) };
            d.change(dir, |all| all.push(Object { name, id, stat }));
            Ok(())
        })
    }

    fn description(parent: &str, name: &str) -> Win<IPortableDeviceValues> {
        let v = values()?;
        let name = HSTRING::from(name);
        unsafe {
            v.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent))?;
            v.SetStringValue(&WPD_OBJECT_NAME, &name)?;
            v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &name)?;
        }
        Ok(v)
    }

    pub fn remove(phone: &str, path: &[u8]) -> io::Result<()> {
        outside(|| {
            inside_storage(path)?;
            device(phone)?.delete(phone, path)
        })
    }

    pub fn rename(phone: &str, from: &[u8], to: &[u8]) -> io::Result<()> {
        outside(|| {
            let ((dir, _), (other, name)) = (inside_storage(from)?, inside_storage(to)?);
            if dir != other {
                return Err(io::ErrorKind::CrossesDevices.into());
            }
            let d = device(phone)?;
            let id = d.id(phone, from)?;
            // Another file with the name would stay beside this one.
            if d.find(phone, to, |o| o.id.clone()).is_ok_and(|other| other != id) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            let name = String::from_utf8_lossy(name).into_owned();
            let run = || -> Win<()> {
                let _turn = d.turn(SHORT)?;
                unsafe {
                    let v = values()?;
                    v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &HSTRING::from(&name))?;
                    let results = d.properties.0.SetValues(&HSTRING::from(&id), &v)?;
                    // The answer for every property is apart.
                    match results.GetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) {
                        Ok(code) => code.ok(),
                        Err(_) => Ok(()),
                    }
                }
            };
            run().map_err(|e| explain(phone, e))?;
            d.forget(from);
            d.change(dir, |all| {
                for o in all.iter_mut().filter(|o| o.id == id) {
                    o.name = name.clone();
                }
            });
            Ok(())
        })
    }

    pub fn space(phone: &str, path: &[u8]) -> io::Result<Option<(u64, u64)>> {
        let Some(storage) = path.split(|b| *b == b'/').find(|p| !p.is_empty()) else { return Ok(None) };
        outside(|| {
            let d = device(phone)?;
            let id = d.id(phone, &[b"/", storage].concat())?;
            let run = || -> Win<(u64, u64)> {
                let _turn = d.turn(SHORT)?;
                unsafe {
                    let v = d.properties.0.GetValues(&HSTRING::from(&id), None)?;
                    let get = |key| v.GetUnsignedLargeIntegerValue(key);
                    Ok((get(&WPD_STORAGE_FREE_SPACE_IN_BYTES)?, get(&WPD_STORAGE_CAPACITY)?))
                }
            };
            Ok(run().ok())
        })
    }

    // ------------------------------------------------------------ Files

    enum State {
        Read {
            id: String,
            /// What has been read ahead, and where it begins.
            buf: Vec<u8>,
            start: u64,
            /// The size of the next part: more and more if they follow each other.
            step: u32,
            /// The whole file if the device cannot send parts.
            whole: Option<std::fs::File>,
        },
        /// Nothing is there until the first byte or the end.
        New,
        /// The device wants to know the size before the contents.
        Write { stream: Free<IStream>, left: u64, turn: Turn },
        /// The size is not known, so everything is kept here first.
        Keep(std::fs::File),
        Done,
    }

    pub struct File {
        phone: String,
        path: Vec<u8>,
        state: State,
        /// The size of the file that is read or was promised.
        size: Option<u64>,
        modified: Option<SystemTime>,
        /// The place of the next byte for the reader.
        place: u64,
        written: u64,
    }

    /// Archives are read in jumps, others from the beginning to the end.
    const SMALL: u32 = 64 << 10;
    const LARGE: u32 = 4 << 20;
    /// Somebody looks at the screen, or a copy that is ready waits for its turn.
    const SHORT: Duration = Duration::from_secs(10);
    const LONG: Duration = Duration::from_secs(600);

    /// The device handles one thing at a time, for example it takes a file.
    fn patient<T>(wait: Duration, mut f: impl FnMut() -> Win<T>) -> Win<T> {
        let end = Instant::now() + wait;
        loop {
            match f() {
                Err(e) if e.code().0 as u32 == BUSY && Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                other => return other,
            }
        }
    }

    fn stream(d: &Device, id: &str) -> Win<IStream> {
        patient(SHORT, || unsafe {
            let mut out = None;
            let mut best = 0;
            let from = d.content.0.Transfer()?;
            from.GetStream(&HSTRING::from(id), &WPD_RESOURCE_DEFAULT, STGM_READ.0, &mut best, &mut out)?;
            out.ok_or_else(windows::core::Error::empty)
        })
    }

    impl File {
        pub fn open(phone: &str, path: &[u8], mode: Mode) -> io::Result<File> {
            outside(|| {
                let d = device(phone)?;
                let old = d.find(phone, path, |o| (o.id.clone(), o.stat));
                let mut file = File {
                    phone: phone.into(),
                    path: path.into(),
                    state: State::New,
                    size: None,
                    modified: None,
                    place: 0,
                    written: 0,
                };
                if !mode.write && !mode.append {
                    let (id, stat) = old?;
                    if stat.kind == FileKind::Dir {
                        return Err(io::ErrorKind::IsADirectory.into());
                    }
                    file.state = State::Read { id, buf: Vec::new(), start: 0, step: SMALL, whole: None };
                    file.size = Some(stat.size);
                    return Ok(file);
                }
                inside_storage(path)?;
                // A file can only be written as a whole.
                if mode.read || mode.append || old.is_ok() && !mode.truncate && !mode.create_new {
                    return Err(unsupported());
                }
                match old {
                    Ok(_) if mode.create_new => return Err(io::ErrorKind::AlreadyExists.into()),
                    Ok((_, s)) if s.kind == FileKind::Dir => return Err(io::ErrorKind::IsADirectory.into()),
                    Ok(_) => {}
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    Err(e) if !mode.create && !mode.create_new => return Err(e),
                    // The folder has to exist.
                    Err(_) => drop(d.id(phone, split(path).0)?),
                }
                Ok(file)
            })
        }

        /// Tells what will be written. If the size is known, nothing has to be kept
        /// here first.
        pub fn expect(&mut self, size: Option<u64>, modified: Option<SystemTime>) {
            if let State::New = self.state {
                (self.size, self.modified) = (size, modified);
            }
        }

        /// Asks the device to take a file.
        fn start(&self, size: u64, wait: bool) -> io::Result<(IStream, Turn)> {
            let d = device(&self.phone)?;
            if d.find(&self.phone, &self.path, |_| ()).is_ok() {
                d.delete(&self.phone, &self.path)?;
            }
            let (dir, name) = split(&self.path);
            let parent = d.id(&self.phone, dir)?;
            let wait = if wait { LONG } else { Duration::ZERO };
            let run = || -> Win<(IStream, Turn)> {
                let turn = d.turn(wait)?;
                let ask = || unsafe {
                    let v = description(&parent, &String::from_utf8_lossy(name))?;
                    v.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size)?;
                    v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_GENERIC_FILE)?;
                    v.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_UNSPECIFIED)?;
                    if let Some(t) = self.modified {
                        let mut date = PROPVARIANT::default();
                        let inner = &mut *date.Anonymous.Anonymous;
                        inner.vt = VT_DATE;
                        inner.Anonymous.date = to_date(t);
                        v.SetValue(&WPD_OBJECT_DATE_MODIFIED, &date)?;
                    }
                    let mut out = None;
                    d.content.0.CreateObjectWithPropertiesAndData(&v, &mut out, &mut 0, std::ptr::null_mut())?;
                    out.ok_or_else(windows::core::Error::empty)
                };
                patient(wait, ask).map(|s| (s, turn))
            };
            run().map_err(|e| explain(&self.phone, e))
        }

        /// Ends a file that will not be complete. The device has been told the size
        /// and gets so many bytes, or it would not answer any more.
        fn give_up(&self, stream: Free<IStream>, mut left: u64, turn: Turn) {
            let nothing = vec![0; 1 << 20];
            while left > 0 {
                match push(&stream.0, &nothing[..left.min(1 << 20) as usize]) {
                    Ok(n) => left -= n as u64,
                    Err(_) => return,
                }
            }
            let done = self.finish(&stream.0, 0).is_ok();
            drop((stream, turn));
            if done {
                let _ = device(&self.phone).and_then(|d| d.delete(&self.phone, &self.path));
            }
        }

        fn finish(&self, stream: &IStream, size: u64) -> io::Result<()> {
            let run = || -> Win<String> {
                unsafe {
                    stream.Commit(STGC_DEFAULT)?;
                    stream.cast::<IPortableDeviceDataStream>()?.GetObjectID().map(take)
                }
            };
            let id = run().map_err(|e| explain(&self.phone, e))?;
            let (dir, name) = split(&self.path);
            let name = String::from_utf8_lossy(name).into_owned();
            let modified = self.modified.or_else(|| Some(SystemTime::now()));
            let stat = Stat { kind: FileKind::File, size, mode: 0, modified };
            device(&self.phone)?.change(dir, |all| all.push(Object { name, id, stat }));
            Ok(())
        }

        pub fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            let (phone, place) = (&self.phone, self.place);
            let State::Read { id, buf, start, step, whole } = &mut self.state else { return Err(unsupported()) };
            let size = self.size.unwrap_or(0);
            if to.is_empty() || place >= size {
                return Ok(0);
            }
            let end = *start + buf.len() as u64;
            if whole.is_none() && !(*start..end).contains(&place) {
                *step = if place == end && !buf.is_empty() { (*step * 2).min(LARGE) } else { SMALL };
                let want = (size - place).min(*step as u64) as u32;
                let fail = |e| explain(phone, e);
                (*buf, *whole) = outside(|| {
                    let d = device(phone)?;
                    Ok::<_, io::Error>(match d.part(id, place, want).map_err(fail)? {
                        Some(part) => {
                            set_lost(phone, false);
                            (part, None)
                        }
                        None => (Vec::new(), Some(copy(&d, id).map_err(fail)??)),
                    })
                })?;
                *start = place;
            }
            let n = match whole {
                Some(f) => {
                    io::Seek::seek(f, SeekFrom::Start(place))?;
                    io::Read::read(f, to)?
                }
                None => {
                    let ready = buf.get((place - *start) as usize..).unwrap_or_default();
                    let n = ready.len().min(to.len());
                    to[..n].copy_from_slice(&ready[..n]);
                    n
                }
            };
            self.place += n as u64;
            Ok(n)
        }

        pub fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let State::New = self.state {
                self.state = match self.size.map(|n| (n, outside(|| self.start(n, false).map(|(s, turn)| (Free(s), turn))))) {
                    Some((left, Ok((stream, turn)))) => State::Write { stream, left, turn },
                    // The source may be on the same device: read to the end first.
                    Some((_, Err(e))) if e.kind() == io::ErrorKind::ResourceBusy => State::Keep(tempfile::tempfile()?),
                    Some((_, Err(e))) => return Err(e),
                    None => State::Keep(tempfile::tempfile()?),
                };
            }
            let n = match &mut self.state {
                State::Keep(f) => io::Write::write(f, buf)?,
                State::Write { stream, left, .. } => {
                    if buf.len() as u64 > *left {
                        return Err(io::Error::other(tr("The file has changed while it was copied")));
                    }
                    let phone = &self.phone;
                    let to = &*stream;
                    let n = outside(|| push(&to.0, buf).map_err(|e| explain(phone, e)))?;
                    *left -= n as u64;
                    n
                }
                _ => return Err(unsupported()),
            };
            self.written += n as u64;
            Ok(n)
        }

        /// The file appears on the device only now; nothing can be added later.
        pub fn flush(&mut self) -> io::Result<()> {
            match std::mem::replace(&mut self.state, State::Done) {
                State::New => outside(|| {
                    if self.size.unwrap_or(0) > 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    self.finish(&self.start(0, true)?.0, 0)
                }),
                State::Write { left: 1.., .. } => Err(io::ErrorKind::UnexpectedEof.into()),
                State::Write { stream, turn, .. } => outside(|| {
                    let (s, _turn) = (stream, turn);
                    self.finish(&s.0, self.written)
                }),
                State::Keep(mut f) => {
                    use std::io::{Read, Seek};
                    f.rewind()?;
                    outside(|| {
                        let (to, _turn) = self.start(self.written, true)?;
                        let mut buf = vec![0; 256 << 10];
                        loop {
                            let n = f.read(&mut buf)?;
                            if n == 0 {
                                break;
                            }
                            let mut part = &buf[..n];
                            while !part.is_empty() {
                                let n = push(&to, part).map_err(|e| explain(&self.phone, e))?;
                                part = &part[n..];
                            }
                        }
                        self.finish(&to, self.written)
                    })
                }
                state => {
                    self.state = state;
                    Ok(())
                }
            }
        }

        pub fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            let place = match (&self.state, to) {
                (State::Read { .. }, SeekFrom::Start(n)) => Some(n),
                (State::Read { .. }, SeekFrom::Current(n)) => self.place.checked_add_signed(n),
                (State::Read { .. }, SeekFrom::End(n)) => self.size.unwrap_or(0).checked_add_signed(n),
                // What is kept here can be corrected until the end.
                (State::New, _) if self.size.is_none() => {
                    self.state = State::Keep(tempfile::tempfile()?);
                    return self.seek(to);
                }
                (State::Keep(_), _) => {
                    let State::Keep(f) = &mut self.state else { unreachable!() };
                    return io::Seek::seek(f, to);
                }
                (_, SeekFrom::Current(0)) => Some(self.written),
                _ => return Err(unsupported()),
            };
            let place = place.ok_or(io::ErrorKind::InvalidInput)?;
            if let State::Read { .. } = self.state {
                self.place = place;
            }
            Ok(place)
        }

        pub fn stat(&self) -> io::Result<Stat> {
            match self.state {
                State::Read { .. } | State::Done => stat(&self.phone, &self.path),
                _ => Ok(Stat { kind: FileKind::File, size: self.written, mode: 0, modified: self.modified }),
            }
        }
    }

    impl Drop for File {
        fn drop(&mut self) {
            // The streams end in a thread that may use them.
            let state = std::mem::replace(&mut self.state, State::Done);
            if let State::Write { stream, left, turn } = state {
                outside(|| self.give_up(stream, left, turn));
            }
        }
    }

    /// The file as a whole, to the very end.
    fn copy(d: &Device, id: &str) -> Win<io::Result<std::fs::File>> {
        let _turn = d.turn(SHORT)?;
        let from = stream(d, id)?;
        let mut kept = tempfile::tempfile();
        let mut buf = vec![0; 1 << 20];
        loop {
            let n = pull(&from, &mut buf)?;
            if n == 0 {
                return Ok(kept);
            }
            // A full disk is no reason to stop the device in the middle.
            let done = kept.as_mut().map(|f| io::Write::write_all(f, &buf[..n]));
            if let Ok(Err(e)) = done {
                kept = Err(e);
            }
        }
    }

    fn pull(from: &IStream, buf: &mut [u8]) -> Win<usize> {
        let mut n = 0;
        let size = buf.len().min(4 << 20) as u32;
        unsafe { from.Read(buf.as_mut_ptr() as _, size, Some(&mut n)) }.ok()?;
        Ok(n as usize)
    }

    fn push(to: &IStream, buf: &[u8]) -> Win<usize> {
        let mut n = 0;
        let size = buf.len().min(4 << 20) as u32;
        unsafe { to.Write(buf.as_ptr() as _, size, Some(&mut n)) }.ok()?;
        match n {
            0 => Err(windows::Win32::Foundation::ERROR_WRITE_FAULT.into()),
            n => Ok(n as usize),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn dates() {
            let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
            let back = from_date(to_date(now)).unwrap();
            let apart = back.duration_since(now).or_else(|_| now.duration_since(back)).unwrap();
            assert!(apart < Duration::from_millis(5), "{apart:?}");
        }
    }
}

/// Elsewhere the system has no such interface.
#[cfg(not(windows))]
mod os {
    use super::*;

    fn unsupported<T>() -> io::Result<T> {
        Err(io::Error::new(io::ErrorKind::Unsupported, crate::tr("The device cannot do this")))
    }

    pub fn list() -> Vec<String> {
        Vec::new()
    }

    pub fn stat(_: &str, _: &[u8]) -> io::Result<Stat> {
        unsupported()
    }

    pub fn read_dir(_: &str, _: &[u8]) -> io::Result<Vec<Item>> {
        unsupported()
    }

    pub fn create_dir(_: &str, _: &[u8]) -> io::Result<()> {
        unsupported()
    }

    pub fn remove(_: &str, _: &[u8]) -> io::Result<()> {
        unsupported()
    }

    pub fn rename(_: &str, _: &[u8], _: &[u8]) -> io::Result<()> {
        unsupported()
    }

    pub fn space(_: &str, _: &[u8]) -> io::Result<Option<(u64, u64)>> {
        unsupported()
    }

    pub enum File {}

    impl File {
        pub fn open(_: &str, _: &[u8], _: Mode) -> io::Result<File> {
            unsupported()
        }

        pub fn expect(&mut self, _: Option<u64>, _: Option<SystemTime>) {
            match *self {}
        }

        pub fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            match *self {}
        }

        pub fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            match *self {}
        }

        pub fn flush(&mut self) -> io::Result<()> {
            match *self {}
        }

        pub fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            match *self {}
        }

        pub fn stat(&self) -> io::Result<Stat> {
            match *self {}
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parts_of_paths() {
        let split = |p: &'static str| {
            let (a, b) = super::split(p.as_bytes());
            (std::str::from_utf8(a).unwrap(), std::str::from_utf8(b).unwrap())
        };
        assert_eq!(split("/Internal/DCIM/a.jpg"), ("/Internal/DCIM", "a.jpg"));
        assert_eq!((split("/Internal"), split("/")), (("/", "Internal"), ("/", "")));
    }
}
