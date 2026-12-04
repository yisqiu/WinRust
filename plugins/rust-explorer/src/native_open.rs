use super::*;
use std::collections::VecDeque;
use windows_sys::Win32::{
    System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION},
    UI::{Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
         Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT},
         Shell::CommandLineToArgvW},
};

thread_local! { static SEEN: RefCell<VecDeque<u32>> = const { RefCell::new(VecDeque::new()) }; }

pub(crate) fn start() {
    std::thread::spawn(|| unsafe {
        let hook = SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_CREATE, ptr::null_mut(),
            Some(created), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        trace(if hook.is_null() { "hook failed" } else { "hook started" });
        if hook.is_null() { return; }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        UnhookWinEvent(hook);
    });
}

unsafe extern "system" fn created(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    if hwnd.is_null() || object != 0 || child != 0 { return; }
    let mut pid = 0;
    let mut shell = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        GetWindowThreadProcessId(GetShellWindow(), &mut shell);
    }
    if shell == 0 || pid == 0 || pid == shell { return; }
    if !SEEN.with_borrow_mut(|seen| {
        if seen.contains(&pid) { return false; }
        if seen.len() == 128 { seen.pop_front(); }
        seen.push_back(pid);
        true
    }) { return; }
    if !is_system_explorer(pid) { return; }
    let own_binding = binding_is_ours();
    let line = winrust_common::proc::cmdline(pid);
    let path = line.as_deref().and_then(folder_arg);
    trace(&format!("explorer pid={pid} own_binding={own_binding} path_recognized={}", path.is_some()));
    if !own_binding || unsafe { GetAsyncKeyState(VK_SHIFT as i32) } < 0 { return; }
    if let Some(path) = path {
        let dir = path.is_dir();
        let forwarded = dir && wake_resident_path(&path, false);
        trace(&format!("explorer pid={pid} local_directory={dir} forwarded={forwarded}"));
    }
}

pub(super) fn trace(line: &str) {
    if let Some(path) = env::var_os("RX_NATIVE_OPEN_TRACE") {
        use std::io::Write;
        if let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(path) {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn is_system_explorer(pid: u32) -> bool {
    let mut image = [0u16; 1024];
    let mut len = image.len() as u32;
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() { return false; }
        let ok = QueryFullProcessImageNameW(process, 0, image.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ok != 0
    };
    let Some(root) = env::var_os("SystemRoot") else { return false; };
    ok && String::from_utf16_lossy(&image[..len as usize])
        .eq_ignore_ascii_case(&PathBuf::from(root).join("explorer.exe").to_string_lossy())
}

fn binding_is_ours() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let Some(exe) = env::current_exe().ok() else { return false; };
    let expected = format!("\"{}\" \"%1\"", exe.display());
    let binding = w(r"Software\Classes\Folder\shell\open\command");
    let mut command = [0u16; 1024];
    let mut size = (command.len() * 2) as u32;
    let result = unsafe { RegGetValueW(HKEY_CURRENT_USER, binding.as_ptr(), ptr::null(), RRF_RT_REG_SZ,
        ptr::null_mut(), command.as_mut_ptr().cast(), &mut size) };
    result == 0 && String::from_utf16_lossy(&command[..(size as usize / 2).saturating_sub(1)])
        .eq_ignore_ascii_case(&expected)
}

fn folder_arg(command: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut count = 0;
    let args = unsafe { CommandLineToArgvW(w(command).as_ptr(), &mut count) };
    if args.is_null() { return None; }
    let path = if count == 2 {
        let arg = unsafe { *args.add(1) };
        let size = (0..).take_while(|&i| unsafe { *arg.add(i) != 0 }).count();
        let path = PathBuf::from(std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(arg, size) }));
        (path.is_absolute() && matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))).then_some(path)
    } else { None };
    unsafe { LocalFree(args as _); }
    path
}
