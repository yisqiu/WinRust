use super::*;
use std::sync::{OnceLock, mpsc};
use windows_sys::Win32::System::Services::*;

type SharedIndex = Arc<RwLock<Shared>>;
static CONFIG: OnceLock<(char, Option<String>)> = OnceLock::new();
static EVENTS: OnceLock<mpsc::Sender<Event>> = OnceLock::new();

enum Event { Ready(SharedIndex), Stop, Failed(String) }

pub(super) fn prefix() -> String {
    match option_env!("WINRUST_QA_PIPE_SUFFIX") {
        Some(id) => format!("rs-search-{id}"),
        None => "rs-search".into(),
    }
}

pub(super) fn run(drive: char, allow: Option<String>) -> Result<(), String> {
    CONFIG.set((drive, allow)).map_err(|_| "service already initialized")?;
    let mut name = format!("{}-{drive}",prefix()).encode_utf16().chain([0]).collect::<Vec<_>>();
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(start) },
        SERVICE_TABLE_ENTRYW { lpServiceName: ptr::null_mut(), lpServiceProc: None },
    ];
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(format!("StartServiceCtrlDispatcher: {}", io::Error::last_os_error()));
    }
    Ok(())
}

unsafe extern "system" fn control(code: u32, _: u32, _: *mut std::ffi::c_void, _: *mut std::ffi::c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            if let Some(out) = EVENTS.get() { let _ = out.send(Event::Stop); }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

fn status(h: SERVICE_STATUS_HANDLE, state: u32, checkpoint: u32, error: u32) {
    let pending = matches!(state,SERVICE_START_PENDING | SERVICE_STOP_PENDING);
    let s = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS, dwCurrentState: state,
        dwControlsAccepted: if state==SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWin32ExitCode: error, dwServiceSpecificExitCode: 0, dwCheckPoint: checkpoint,
        dwWaitHint: if pending { 15_000 } else { 0 },
    };
    unsafe { SetServiceStatus(h,&s); }
}

unsafe extern "system" fn start(_: u32, _: *mut windows_sys::core::PWSTR) {
    let (drive, allow) = CONFIG.get().unwrap().clone();
    serve_log(drive);
    let (tx,rx) = mpsc::channel();
    if EVENTS.set(tx.clone()).is_err() { return; }
    let name = format!("{}-{drive}",prefix()).encode_utf16().chain([0]).collect::<Vec<_>>();
    let h = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(),Some(control),ptr::null()) };
    if h.is_null() { eprintln!("SCM handler: {}",io::Error::last_os_error()); return; }
    let mut checkpoint = 1;
    status(h,SERVICE_START_PENDING,checkpoint,NO_ERROR);
    thread::spawn(move || {
        let ready = tx.clone();
        let result = std::panic::catch_unwind(|| serve(drive,allow,move |g| { let _ = ready.send(Event::Ready(g)); }));
        let error = match result {
            Ok(Err(e)) => e, Err(_) => "pipe worker panicked".into(), Ok(Ok(())) => "pipe worker exited".into(),
        };
        let _ = tx.send(Event::Failed(error));
    });

    let mut shared = None;
    loop {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Event::Ready(idx)) => {
                status(h,SERVICE_RUNNING,0,NO_ERROR);
                shared = Some(idx);
            }
            Ok(Event::Stop) => {
                status(h,SERVICE_STOP_PENDING,1,NO_ERROR);
                let saved = shared.as_deref().is_none_or(|idx| save(drive,idx));
                eprintln!("service {drive}: stop; snapshot saved={saved}");
                status(h,SERVICE_STOPPED,0,if saved { NO_ERROR } else { ERROR_WRITE_FAULT });
                return;
            }
            Ok(Event::Failed(e)) => {
                eprintln!("service {drive}: {e}");
                status(h,SERVICE_STOPPED,0,ERROR_GEN_FAILURE);
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if shared.is_none() {
                    checkpoint += 1;
                    status(h,SERVICE_START_PENDING,checkpoint,NO_ERROR);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                status(h,SERVICE_STOPPED,0,ERROR_GEN_FAILURE);
                return;
            }
        }
    }
}
