//! Publishes the same mode icon that Windows supplies to its taskbar input indicator.
use std::{
    cell::RefCell,
    ffi::c_void,
    io::{self, Write},
    mem::{offset_of, size_of, zeroed},
    ptr::{self, NonNull},
    sync::{Arc, Mutex, atomic::{AtomicI32, AtomicU16, AtomicU32, AtomicU64, Ordering::SeqCst}},
};
use windows::{
    Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, implement, interface},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE},
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GdiFlush, SelectObject,
    },
    System::{
        Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE},
        Diagnostics::Debug::ReadProcessMemory,
        Memory::{CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile},
        SystemInformation::GetTickCount64,
        Threading::{CreateMutexW, GetCurrentProcess},
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Input::KeyboardAndMouse::GetKeyboardLayout,
        WindowsAndMessaging::{DI_NORMAL, DispatchMessageW, DrawIconEx, EVENT_SYSTEM_FOREGROUND,
            GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HICON, MSG, WINEVENT_OUTOFCONTEXT},
    },
};

const MAPPING_NAME: &str = r"Local\WinRustImeState";
const PUBLISHER_NAME: &str = r"Local\WinRustImePublisher";
const MAGIC: u32 = 0x5345_4D49;
const VERSION: u32 = 1;
const UNKNOWN: i32 = -1;

// Atomics have the same size and alignment as the corresponding C-compatible scalar fields.
#[repr(C)]
struct Wire {
    magic: AtomicU32,
    version: AtomicU32,
    seq: AtomicU32,
    state: AtomicI32,
    hkl: AtomicU64,
    fg_hwnd: AtomicU64,
    fg_pid: AtomicU32,
    reserved: AtomicU32,
    updated_tick: AtomicU64,
    ime_name: [AtomicU16; 64],
    source: [AtomicU16; 32],
}

const _: () = {
    assert!(size_of::<Wire>() == 240);
    assert!(offset_of!(Wire, seq) == 8);
    assert!(offset_of!(Wire, updated_tick) == 40);
    assert!(offset_of!(Wire, ime_name) == 48);
    assert!(offset_of!(Wire, source) == 176);
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Foreground {
    hwnd: u64,
    hkl: u64,
    pid: u32,
}

impl Foreground {
    fn current() -> Self {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() { return Self::default(); }
            let mut pid = 0;
            let tid = GetWindowThreadProcessId(hwnd, &mut pid);
            Self { hwnd: hwnd as usize as u64, hkl: GetKeyboardLayout(tid) as usize as u64 & 0xffff_ffff, pid }
        }
    }
}

struct Snapshot {
    state: i32,
    fg: Foreground,
    name: String,
    source: &'static str,
}

impl Snapshot {
    fn foreground(fg: Foreground) -> Self {
        if fg.hkl == 0x0409_0409 {
            Self { state: 0, fg, name: "English (US)".into(), source: "keyboard-layout" }
        } else {
            Self { state: UNKNOWN, fg, name: String::new(), source: "foreground" }
        }
    }
}

fn store_text<const N: usize>(target: &[AtomicU16; N], text: &str) {
    let mut units = text.encode_utf16();
    for field in &target[..N - 1] { field.store(units.next().unwrap_or(0), SeqCst); }
    target[N - 1].store(0, SeqCst);
}

fn read_text<const N: usize>(source: &[AtomicU16; N]) -> String {
    let text: Vec<u16> = source.iter().map(|v| v.load(SeqCst)).take_while(|v| *v != 0).collect();
    String::from_utf16_lossy(&text)
}

impl Wire {
    fn publish(&self, snapshot: &Snapshot) {
        let seq = self.seq.load(SeqCst).wrapping_add(1) | 1;
        self.seq.store(seq, SeqCst);
        self.magic.store(MAGIC, SeqCst);
        self.version.store(VERSION, SeqCst);
        self.state.store(snapshot.state, SeqCst);
        self.hkl.store(snapshot.fg.hkl, SeqCst);
        self.fg_hwnd.store(snapshot.fg.hwnd, SeqCst);
        self.fg_pid.store(snapshot.fg.pid, SeqCst);
        self.reserved.store(0, SeqCst);
        store_text(&self.ime_name, &snapshot.name);
        store_text(&self.source, snapshot.source);
        self.updated_tick.store(unsafe { GetTickCount64() }, SeqCst);
        self.seq.store(seq.wrapping_add(1), SeqCst);
    }

    fn read(&self) -> Option<serde_json::Value> {
        for _ in 0..8 {
            let seq = self.seq.load(SeqCst);
            if seq & 1 != 0 { continue; }
            let magic = self.magic.load(SeqCst);
            let version = self.version.load(SeqCst);
            let state = self.state.load(SeqCst);
            let hkl = self.hkl.load(SeqCst);
            let hwnd = self.fg_hwnd.load(SeqCst);
            let pid = self.fg_pid.load(SeqCst);
            let tick = self.updated_tick.load(SeqCst);
            let name = read_text(&self.ime_name);
            let source = read_text(&self.source);
            if self.seq.load(SeqCst) == seq && magic == MAGIC && version == VERSION {
                return Some(serde_json::json!({
                    "magic": magic, "version": version, "seq": seq, "state": state,
                    "hkl": hkl, "fg_hwnd": hwnd, "fg_pid": pid, "updated_tick": tick,
                    "ime_name": name, "source": source,
                }));
            }
        }
        None
    }
}

fn wide(name: &str) -> Vec<u16> { name.encode_utf16().chain([0]).collect() }

struct Handle(HANDLE);

impl Handle {
    fn new(handle: HANDLE) -> io::Result<Self> {
        if handle.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(handle)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) { unsafe { CloseHandle(self.0); } }
}

struct Mapping {
    view: NonNull<Wire>,
    _file: Handle,
}

impl Mapping {
    fn open(write: bool) -> io::Result<Self> {
        let name = wide(MAPPING_NAME);
        unsafe {
            let file = Handle::new(if write {
                CreateFileMappingW(INVALID_HANDLE_VALUE, ptr::null(), PAGE_READWRITE, 0,
                    size_of::<Wire>() as u32, name.as_ptr())
            } else {
                OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr())
            })?;
            let address = MapViewOfFile(file.0, if write { FILE_MAP_WRITE } else { FILE_MAP_READ },
                0, 0, size_of::<Wire>());
            let view = NonNull::new(address.Value.cast()).ok_or_else(io::Error::last_os_error)?;
            Ok(Self { view, _file: file })
        }
    }

    fn wire(&self) -> &Wire { unsafe { self.view.as_ref() } }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view.as_ptr().cast() }); }
    }
}

// The address stays mapped until the final owner drops it; payload fields are atomics.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

struct Publisher {
    mapping: Mapping,
    current: Mutex<Snapshot>,
}

impl Publisher {
    fn new(mapping: Mapping) -> Self {
        let current = Snapshot::foreground(Foreground::current());
        mapping.wire().publish(&current);
        Self { current: Mutex::new(current), mapping }
    }

    fn foreground(&self) {
        let fg = Foreground::current();
        let mut current = self.current.lock().unwrap();
        if current.fg != fg {
            *current = Snapshot::foreground(fg);
            self.mapping.wire().publish(&current);
        }
    }

    fn profile(&self, name: Option<String>) {
        let fg = Foreground::current();
        let mut current = self.current.lock().unwrap();
        if current.fg != fg { *current = Snapshot::foreground(fg); }
        if let Some(name) = name
            && current.name != name
        {
            current.name = name;
        }
        self.mapping.wire().publish(&current);
    }

    fn mode(&self, state: i32, recognized: bool, fg: Foreground) {
        // A focus change during the GDI call must not attribute the old icon to the new window.
        if Foreground::current() != fg || fg.hwnd == 0 { return; }
        let mut current = self.current.lock().unwrap();
        if current.fg != fg { *current = Snapshot::foreground(fg); }
        if recognized { current.name = "豆包输入法".into(); }
        let source = if recognized { "inputswitch-mode-icon" } else { "inputswitch-unknown" };
        if current.state != state || current.source != source || current.fg != fg {
            current.state = state;
            current.source = source;
            self.mapping.wire().publish(&current);
        }
    }
}

thread_local! {
    static PUBLISHER: RefCell<Option<Arc<Publisher>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn foreground_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    PUBLISHER.with_borrow(|p| { if let Some(p) = p { p.foreground(); } });
}

const CLSID_INPUT_SWITCH: GUID = GUID::from_u128(0xb9bc2a50_43c3_41aa_a086_5db14e184bae);

// The two COM interfaces are registered by InputSwitch.dll. Only the slots used here are declared.
#[interface("B9BC2A50-43C3-41AA-A082-5DB14E184BAE")]
unsafe trait InputSwitch: IUnknown {
    fn init(&self, client: u32) -> HRESULT;
    fn set_callback(&self, sink: *mut c_void) -> HRESULT;
}

#[interface("B9BC2A50-43C3-41AA-A083-5DB14E184BAE")]
unsafe trait InputEvents: IUnknown {
    fn profile(&self, data: *const c_void) -> HRESULT;
    fn floating(&self, flags: u32) -> HRESULT;
    fn count(&self, count: u32, flag: i32) -> HRESULT;
    fn visibility(&self, a: i32, b: i32, c: i32) -> HRESULT;
    fn mode(&self, data: *const c_void) -> HRESULT;
    fn modality(&self, mode: u32) -> HRESULT;
    fn context(&self, flags: u32) -> HRESULT;
    fn touch(&self) -> HRESULT;
}

const OK: HRESULT = HRESULT(0);

#[implement(InputEvents)]
struct Sink(Arc<Publisher>);

impl InputEvents_Impl for Sink_Impl {
    unsafe fn profile(&self, data: *const c_void) -> HRESULT {
        // The input-method name is the fourth string pointer after the profile identifiers.
        let name_ptr = read_local::<[usize; 5]>(data).map(|words| words[4]);
        self.0.profile(name_ptr.and_then(read_string));
        OK
    }
    unsafe fn floating(&self, _: u32) -> HRESULT { OK }
    unsafe fn count(&self, _: u32, _: i32) -> HRESULT { OK }
    unsafe fn visibility(&self, _: i32, _: i32, _: i32) -> HRESULT { OK }
    unsafe fn mode(&self, data: *const c_void) -> HRESULT {
        let fg = Foreground::current();
        let words = read_local::<[usize; 2]>(data);
        let doubao = fg.hkl == 0x0804_0804 && words.and_then(|w| read_string(w[0]))
            .is_some_and(|tip| tip.contains("豆包输入法"));
        let state = if doubao {
            match words.and_then(|w| icon_fingerprint(w[1] as HICON)) {
                Some(0xE5FA_946A_F48A_B501) => 1,
                Some(0xC8CB_A6BA_F4CB_C1C0) => 0,
                _ => UNKNOWN,
            }
        } else {
            Snapshot::foreground(fg).state
        };
        self.0.mode(state, doubao, fg);
        OK
    }
    unsafe fn modality(&self, _: u32) -> HRESULT { OK }
    unsafe fn context(&self, _: u32) -> HRESULT { self.0.foreground(); OK }
    unsafe fn touch(&self) -> HRESULT { OK }
}

fn read_local<T: Copy + Default>(address: *const c_void) -> Option<T> {
    if address.is_null() { return None; }
    let mut value = T::default();
    let mut bytes = 0;
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), address, (&mut value as *mut T).cast(), size_of::<T>(), &mut bytes)
    };
    (ok != 0 && bytes == size_of::<T>()).then_some(value)
}

fn read_string(address: usize) -> Option<String> {
    let mut units = Vec::with_capacity(32);
    for i in 0..64 {
        let pointer = address.checked_add(i * size_of::<u16>())?;
        let ch = read_local::<u16>(pointer as *const c_void)?;
        if ch == 0 { return (!units.is_empty()).then(|| String::from_utf16_lossy(&units)); }
        units.push(ch);
    }
    None
}

fn icon_fingerprint(icon: HICON) -> Option<u64> {
    if icon.is_null() { return None; }
    const SIDE: i32 = 32;
    unsafe {
        let dc = CreateCompatibleDC(ptr::null_mut());
        if dc.is_null() { return None; }
        let mut info: BITMAPINFO = zeroed();
        info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = SIDE;
        info.bmiHeader.biHeight = -SIDE;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut pixels = ptr::null_mut();
        let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, ptr::null_mut(), 0);
        let mut hash = None;
        if !bmp.is_null() {
            let old = SelectObject(dc, bmp);
            if DrawIconEx(dc, 0, 0, icon, SIDE, SIDE, 0, ptr::null_mut(), DI_NORMAL) != 0 {
                GdiFlush();
                let data = std::slice::from_raw_parts(pixels.cast::<u8>(), (SIDE * SIDE * 4) as usize);
                hash = Some(data.chunks_exact(4).fold(0xCBF2_9CE4_8422_2325u64, |sum, pixel| {
                    (sum ^ u64::from(pixel[0].max(pixel[1]).max(pixel[2]))).wrapping_mul(0x100_0000_01B3)
                }));
            }
            SelectObject(dc, old);
            DeleteObject(bmp);
        }
        DeleteDC(dc);
        hash
    }
}

/// Runs on its own STA, blocked in the Windows message loop while idle.
pub fn run_publisher() {
    unsafe {
        let name = wide(PUBLISHER_NAME);
        let mutex = CreateMutexW(ptr::null(), 0, name.as_ptr());
        let existed = GetLastError() == ERROR_ALREADY_EXISTS;
        let Ok(_ownership) = Handle::new(mutex) else { return; };
        if existed { return; }
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() { return; }
        run_sta();
        CoUninitialize();
    }
}

unsafe fn run_sta() {
    unsafe {
        let Ok(mapping) = Mapping::open(true) else { return; };
        let publisher = Arc::new(Publisher::new(mapping));
        PUBLISHER.replace(Some(publisher.clone()));
        let hook = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, ptr::null_mut(),
            Some(foreground_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        let switch = if cfg!(target_pointer_width = "64") {
            CoCreateInstance::<_, InputSwitch>(&CLSID_INPUT_SWITCH, None, CLSCTX_INPROC_SERVER).ok()
        } else { None };
        let sink: InputEvents = Sink(publisher).into();
        if let Some(control) = &switch
            && control.init(100).is_ok()
        {
            let _ = control.set_callback(sink.as_raw());
        }
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 { DispatchMessageW(&msg); }
        if let Some(control) = &switch { let _ = control.set_callback(ptr::null_mut()); }
        if !hook.is_null() { UnhookWinEvent(hook); }
        PUBLISHER.replace(None);
    }
}

pub fn print_state() {
    let snapshot = Mapping::open(false).ok().and_then(|m| m.wire().read()).unwrap_or_else(|| {
        serde_json::json!({
            "magic": MAGIC, "version": VERSION, "seq": 0, "state": UNKNOWN, "hkl": 0,
            "fg_hwnd": 0, "fg_pid": 0, "updated_tick": 0, "ime_name": "", "source": "unavailable",
        })
    });
    unsafe {
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        if stdout.is_null() || stdout == INVALID_HANDLE_VALUE { AttachConsole(ATTACH_PARENT_PROCESS); }
    }
    let _ = writeln!(io::stdout().lock(), "{snapshot}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_produces_an_even_sequence_and_a_complete_snapshot() {
        let wire: Wire = unsafe { zeroed() };
        assert!(wire.read().is_none());
        let foreground = Foreground { hwnd: 0x1234, hkl: 0x0804_0804, pid: 42 };
        let mut state = Snapshot {
            state: 1, fg: foreground, name: "豆包输入法".into(), source: "inputswitch-mode-icon",
        };
        wire.publish(&state);
        let first = wire.read().expect("complete snapshot");
        assert_eq!(first["seq"], 2);
        assert_eq!(first["state"], 1);
        assert_eq!(first["fg_hwnd"], foreground.hwnd);
        assert_eq!(first["ime_name"], state.name);
        assert_eq!(first["source"], state.source);
        state.state = 0;
        wire.publish(&state);
        let second = wire.read().expect("complete snapshot");
        assert_eq!(second["seq"], 4);
        assert_eq!(second["state"], 0);
    }

    #[test]
    fn readers_reject_in_progress_and_incompatible_snapshots() {
        let wire: Wire = unsafe { zeroed() };
        wire.publish(&Snapshot::foreground(Foreground::default()));
        wire.seq.store(3, SeqCst);
        assert!(wire.read().is_none());
        wire.seq.store(4, SeqCst);
        wire.version.store(VERSION + 1, SeqCst);
        assert!(wire.read().is_none());
    }
}
