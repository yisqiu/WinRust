use super::*;
use std::{collections::VecDeque, sync::Mutex};

const CLASS: &str = "WinRust.Explorer.Dispatcher";
const ENSURE_SPARE: u32 = WM_APP + 65;
const SPARES: usize = 5;
const REFILL_TIMER: usize = 1;

struct Pool {
    idle: Vec<isize>,
    active: Vec<isize>,
    pending: VecDeque<String>,
    warming: bool,
}

impl Pool {
    fn claim(&mut self) -> Option<(isize, String)> {
        if self.pending.is_empty() { return None; }
        let window = self.idle.pop()?;
        Some((window, self.pending.pop_front().unwrap()))
    }

    fn begin_refill(&mut self) -> bool {
        if self.warming || self.idle.len() >= SPARES { return false; }
        self.warming = true;
        true
    }
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    idle: Vec::new(), active: Vec::new(), pending: VecDeque::new(), warming: false,
});

pub fn endpoint() -> HWND {
    unsafe { FindWindowExW(HWND_MESSAGE, ptr::null_mut(), profile_object_name(CLASS).as_ptr(), ptr::null()) }
}

unsafe fn dispatch(pool: &mut Pool) {
    unsafe {
        // The first leased window may still be loading and not yet visible. Requests
        // posted to its UI thread run after its initial WM_RESIDENT_OPEN.
        if !pool.pending.is_empty() && !multi_marker().exists() {
            let visible = visible_browser();
            let target = if !visible.is_null() { visible } else {
                pool.active.last().copied().unwrap_or_default() as HWND
            };
            if !target.is_null() {
                let mut pid = 0;
                GetWindowThreadProcessId(target, &mut pid);
                AllowSetForegroundWindow(pid);
                let request = pool.pending.pop_front().unwrap();
                if pid != std::process::id() {
                    if send_resident(target, TAB_MAGIC, &mut request.encode_utf16().collect::<Vec<_>>()) { return; }
                    pool.pending.push_front(request);
                } else {
                    let request = Box::into_raw(Box::new(request));
                    if PostMessageW(target, WM_TAB, request as usize, 0) != 0 { return; }
                    pool.pending.push_front(*Box::from_raw(request));
                }
            }
        }
        let Some((window, request)) = pool.claim() else { return; };
        let request = Box::into_raw(Box::new(request));
        if PostMessageW(window as HWND, WM_RESIDENT_OPEN, request as usize, 0) != 0 {
            pool.active.push(window);
        } else {
            pool.pending.push_front(*Box::from_raw(request));
        }
    }
}

unsafe fn ensure_spare() {
    unsafe {
        let mut pool = POOL.lock().unwrap();
        if !pool.begin_refill() { return; }
        if std::thread::Builder::new().name("explorer-window".into()).spawn(|| {
            let start = std::time::Instant::now();
            sh::init();
            ui::init_scale();
            let ole = start.elapsed();
            let window = create_browser_window();
            native_open::trace(&format!("spare HWND={window:?} OLE={ole:?} total={:?}", start.elapsed()));
            let mut pool = POOL.lock().unwrap();
            pool.warming = false;
            if window.is_null() { return; }
            if pool.idle.len() >= SPARES {
                drop(pool);
                DestroyWindow(window);
                return;
            }
            pool.idle.push(window as isize);
            dispatch(&mut pool);
            drop(pool);
            PostMessageW(endpoint(), ENSURE_SPARE, 0, 0);
            browser_message_loop();
        }).is_err() {
            pool.warming = false;
        }
    }
}

pub unsafe fn recycle(window: HWND) -> bool {
    unsafe {
        let mut pool = POOL.lock().unwrap();
        pool.active.retain(|&active| active != window as isize);
        if pool.idle.len() + usize::from(pool.warming) >= SPARES { return false; }
        pool.idle.push(window as isize);
        dispatch(&mut pool);
        PostMessageW(endpoint(), ENSURE_SPARE, 0, 0);
        true
    }
}

unsafe extern "system" fn dispatcher(window: HWND, message: u32, wp: usize, lp: isize) -> isize {
    unsafe {
        match message {
            WM_COPYDATA => {
                if lp == 0 { return 0; }
                let data = &*(lp as *const windows_sys::Win32::System::DataExchange::COPYDATASTRUCT);
                let mut pool = POOL.lock().unwrap();
                let request = match data.dwData {
                    RESIDENT_MAGIC if !data.lpData.is_null() && data.cbData <= 256 * 1024 => {
                        let bytes = std::slice::from_raw_parts(data.lpData.cast::<u8>(), data.cbData as usize);
                        let Some(request) = receive_resident_path(bytes) else { return 0; };
                        request
                    }
                    _ => return 0,
                };
                if pool.pending.len() >= 64 { return 0; }
                pool.pending.push_back(request);
                dispatch(&mut pool);
                if pool.idle.is_empty() {
                    PostMessageW(window, ENSURE_SPARE, 0, 0);
                } else {
                    // Let the burst use ready windows before starting background window creation.
                    SetTimer(window, REFILL_TIMER, 100, None);
                }
                1
            }
            WM_TIMER if wp == REFILL_TIMER => {
                KillTimer(window, REFILL_TIMER);
                ensure_spare();
                0
            }
            ENSURE_SPARE => { ensure_spare(); 0 }
            WM_CLOSE if wp == RESIDENT_MAGIC => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(window, message, wp, lp),
        }
    }
}

pub unsafe fn run(instance: HINSTANCE) {
    unsafe {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
            System::Threading::CreateMutexW,
        };
        let mutex = CreateMutexW(ptr::null(), 0, profile_object_name(r"Local\WinRust.Explorer.Resident").as_ptr());
        if mutex.is_null() { return; }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(mutex);
            return;
        }
        let class = profile_object_name(CLASS);
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(dispatcher), hInstance: instance, lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        });
        let window = CreateWindowExW(0, class.as_ptr(), ptr::null(), 0, 0, 0, 0, 0,
            HWND_MESSAGE, ptr::null_mut(), instance, ptr::null());
        if !window.is_null() {
            ensure_spare();
            native_open::start();
            browser_message_loop();
            DestroyWindow(window);
        }
        CloseHandle(mutex);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claimed_spare_is_replenished_without_dropping_queued_requests() {
        let mut pool = Pool {
            idle: (1..=SPARES as isize).collect(),
            active: Vec::new(),
            pending: ["first".into(), "second".into()].into(),
            warming: false,
        };
        assert!(!pool.begin_refill());
        assert_eq!(pool.claim(), Some((SPARES as isize, "first".into())));
        assert!(pool.begin_refill());
        assert!(!pool.begin_refill());
        pool.idle.clear();
        assert_eq!(pool.claim(), None);
        pool.warming = false;
        pool.idle.push(10);
        assert_eq!(pool.claim(), Some((10, "second".into())));
        assert!(pool.begin_refill());
    }
}