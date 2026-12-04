//! Independent read-only ABI check and timing fixture.
use std::{
    io::{self, Write},
    mem::size_of,
    ptr,
    sync::atomic::{AtomicI32, AtomicU16, AtomicU32, AtomicU64, Ordering::SeqCst},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::{
        Memory::{FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile},
        SystemInformation::GetTickCount64,
        Performance::QueryPerformanceCounter,
    },
};

#[repr(C)]
struct ImeStateV1 {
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

fn text<const N: usize>(value: &[AtomicU16; N]) -> String {
    String::from_utf16_lossy(&value.iter().map(|v| v.load(SeqCst)).take_while(|v| *v != 0).collect::<Vec<_>>())
}

fn main() -> io::Result<()> {
    let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(60);
    let name: Vec<u16> = r"Local\WinRustImeState".encode_utf16().chain([0]).collect();
    let handle = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr()) };
    if handle.is_null() { return Err(io::Error::last_os_error()); }
    let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, size_of::<ImeStateV1>()) };
    if view.Value == ptr::null_mut() {
        let error = io::Error::last_os_error();
        unsafe { CloseHandle(handle); }
        return Err(error);
    }
    let data = unsafe { &*view.Value.cast::<ImeStateV1>() };
    let start = Instant::now();
    let mut previous = None;
    let mut stdout = io::stdout().lock();
    let mut result = Ok(());
    while start.elapsed() < Duration::from_secs(seconds) {
        let seq = data.seq.load(SeqCst);
        if seq & 1 == 0 && previous != Some(seq) && data.magic.load(SeqCst) == 0x5345_4D49 && data.version.load(SeqCst) == 1 {
            let state = data.state.load(SeqCst);
            let hkl = data.hkl.load(SeqCst);
            let hwnd = data.fg_hwnd.load(SeqCst);
            let pid = data.fg_pid.load(SeqCst);
            let updated = data.updated_tick.load(SeqCst);
            let name = text(&data.ime_name);
            let source = text(&data.source);
            if seq == data.seq.load(SeqCst) {
                let observed = unsafe { GetTickCount64() };
                let mut counter = 0;
                unsafe { QueryPerformanceCounter(&mut counter); }
                let entry = serde_json::json!({
                    "seq": seq, "state": state, "hkl": hkl, "fg_hwnd": hwnd,
                    "fg_pid": pid, "updated_tick": updated, "observed_tick": observed, "observed_counter": counter,
                    "ime_name": name, "source": source,
                });
                result = writeln!(stdout, "{entry}").and_then(|()| stdout.flush());
                if result.is_err() { break; }
                previous = Some(seq);
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    unsafe { UnmapViewOfFile(view); CloseHandle(handle); }
    result
}
