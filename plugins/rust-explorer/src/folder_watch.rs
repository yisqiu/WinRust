use super::*;
use std::{os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}, sync::Arc};
use windows_sys::Win32::{
    Storage::FileSystem::{FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE},
    System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE},
};

pub(super) const CHANGED: u32 = WM_APP + 65;
const TIMER: usize = 3410;
static NEXT_WATCH: AtomicUsize = AtomicUsize::new(1);

struct Watch {
    dir: PathBuf,
    id: usize,
    stop: Arc<OwnedHandle>,
    pending: bool,
}

impl Drop for Watch {
    fn drop(&mut self) { unsafe { SetEvent(self.stop.as_raw_handle()); } }
}

thread_local! {
    static WATCHES: RefCell<[Option<Watch>; 2]> = const { RefCell::new([None, None]) };
}

pub(super) fn follow(h: HWND, pane: usize, dir: &Path) {
    WATCHES.with_borrow_mut(|watches| {
        if watches[pane].as_ref().is_some_and(|watch| watch.dir == dir) { return; }
        watches[pane] = None;
        unsafe { KillTimer(h, TIMER + pane); }
        if !dir.is_absolute() || is_pc(dir) || sh::is_portable(dir) { return; }
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() { return; }
        let stop = Arc::new(unsafe { OwnedHandle::from_raw_handle(event) });
        let worker_stop = Arc::clone(&stop);
        let path = w(&dir.to_string_lossy());
        let owner = h as isize;
        let id = NEXT_WATCH.fetch_add(1, Relaxed);
        let worker = std::thread::Builder::new().spawn(move || unsafe {
            let flags = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME |
                FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
            let change = FindFirstChangeNotificationW(path.as_ptr(), 0, flags);
            if change == INVALID_HANDLE_VALUE { return; }
            let wait = [worker_stop.as_raw_handle(), change];
            while WaitForMultipleObjects(wait.len() as u32, wait.as_ptr(), 0, INFINITE) == WAIT_OBJECT_0 + 1 {
                if PostMessageW(owner as HWND, CHANGED, pane, id as isize) == 0 || FindNextChangeNotification(change) == 0 { break; }
            }
            FindCloseChangeNotification(change);
        });
        if worker.is_ok() { watches[pane] = Some(Watch { dir: dir.to_owned(), id, stop, pending: false }); }
    });
}

pub(super) unsafe fn notify(h: HWND, pane: usize, id: usize) {
    WATCHES.with_borrow_mut(|watches| {
        if let Some(watch) = watches.get_mut(pane).and_then(Option::as_mut)
            && watch.id == id && !watch.pending
        {
            watch.pending = unsafe { SetTimer(h, TIMER + pane, 240, None) } != 0;
        }
    });
}

pub(super) unsafe fn timer(h: HWND, timer: usize) -> bool {
    if !(TIMER..TIMER + 2).contains(&timer) { return false; }
    let pane = timer - TIMER;
    let dir = WATCHES.with_borrow(|w| w[pane].as_ref().map(|watch| watch.dir.clone()));
    if let Some(dir) = dir {
        in_pane(pane, || {
            let (list, filtering) = ST.with_borrow(|st| (st.list, st.filter_rows.is_some()));
            if cur_dir() == dir && (workspace::search_pane() == Some(pane) || filtering ||
                unsafe { GetCapture() } == list || put(list, LVM_GETEDITCONTROL, 0, 0) != 0)
            {
                unsafe { SetTimer(h, timer, 750, None); }
                return;
            }
            unsafe { KillTimer(h, timer); }
            WATCHES.with_borrow_mut(|w| { if let Some(watch) = &mut w[pane] { watch.pending = false; } });
            if cur_dir() == dir { refresh_folder(h); }
        });
    } else { unsafe { KillTimer(h, timer); } }
    true
}

pub(super) unsafe fn close(h: HWND) {
    for pane in 0..2 { unsafe { KillTimer(h, TIMER + pane); } }
    WATCHES.with_borrow_mut(|w| *w = [None, None]);
}
