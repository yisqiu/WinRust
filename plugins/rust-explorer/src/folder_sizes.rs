//! Batch directory totals from rs, with background native enumeration when offline.
use super::*;
use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Mutex, OnceLock, atomic::AtomicU32, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH, FindClose,
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetDriveTypeW,
    GetFileAttributesW, GetVolumeInformationW, WIN32_FIND_DATAW,
};

static GENERATION: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static BATCHES: [OnceLock<mpsc::Sender<Batch>>; 2] = [OnceLock::new(), OnceLock::new()];
static ENUMERATE: OnceLock<mpsc::Sender<Work>> = OnceLock::new();
const FALLBACK_TTL: Duration = Duration::from_secs(300);

#[derive(Clone)]
struct Batch {
    dir: PathBuf,
    rows: Vec<(String, u64)>,
    hwnd: usize,
    pane: usize,
    generation: u32,
    refresh: bool,
    started: Instant,
}

impl Batch {
    fn stale(&self) -> bool { GENERATION[self.pane].load(Relaxed) != self.generation }
}

struct Work {
    path: PathBuf,
    name: String,
    modified: u64,
    hwnd: usize,
    pane: usize,
    generation: u32,
    refresh: bool,
}

struct Result {
    dir: PathBuf,
    pane: usize,
    generation: u32,
    indexed: bool,
    started: Instant,
    totals: Vec<(String, u64, Option<FolderTotal>)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
struct FolderTotal {
    bytes: u64,
    files: u64,
    skipped: bool,
}

type Cache = HashMap<PathBuf, (u64, Option<FolderTotal>, Instant)>;
thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(HashMap::new());
    static INDEXED: RefCell<[HashSet<String>; 2]> = RefCell::new(Default::default());
    static REFRESH: RefCell<[bool; 2]> = RefCell::new([false; 2]);
}

fn ntfs(path: &Path) -> Option<char> {
    use std::path::{Component, Prefix};
    let Component::Prefix(prefix) = path.components().next()? else { return None; };
    let letter = match prefix.kind() { Prefix::Disk(c) | Prefix::VerbatimDisk(c) => c, _ => return None };
    let root = [letter as u16, 58, 92, 0];
    if unsafe { GetDriveTypeW(root.as_ptr()) } != 3 { return None; }
    let mut fs_name = [0; 16];
    let ok = unsafe { GetVolumeInformationW(root.as_ptr(), ptr::null_mut(), 0, ptr::null_mut(),
        ptr::null_mut(), ptr::null_mut(), fs_name.as_mut_ptr(), fs_name.len() as u32) };
    (ok != 0 && fs_name.starts_with(&[78, 84, 70, 83, 0])).then(|| letter.to_ascii_uppercase() as char)
}

fn native_path(path: &Path) -> String {
    let p = path.to_string_lossy();
    if p.starts_with(r"\\?\") { p.into_owned() }
    else if let Some(unc) = p.strip_prefix(r"\\") { format!(r"\\?\UNC\{unc}") }
    else { format!(r"\\?\{}", p) }
}

fn walk(path: &Path, stale: impl Fn() -> bool) -> Option<FolderTotal> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE};
    let attr = unsafe { GetFileAttributesW(w(&native_path(path)).as_ptr()) };
    if attr == u32::MAX || attr & FILE_ATTRIBUTE_REPARSE_POINT != 0 { return None; }
    let mut dirs = vec![path.to_owned()];
    let mut total = FolderTotal { bytes: 0, files: 0, skipped: false };
    while let Some(dir) = dirs.pop() {
        if stale() { return None; }
        let pattern = w(&native_path(&dir.join("*")));
        let mut data = WIN32_FIND_DATAW::default();
        let h = unsafe { FindFirstFileExW(pattern.as_ptr(), FindExInfoBasic, (&mut data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch, ptr::null(), FIND_FIRST_EX_LARGE_FETCH) };
        if h == INVALID_HANDLE_VALUE {
            if unsafe { GetLastError() } == ERROR_FILE_NOT_FOUND { continue; }
            if dir == path { return None; }
            total.skipped = true;
            continue;
        }
        let mut steps = 0;
        loop {
            let attr = data.dwFileAttributes;
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
            let name = &data.cFileName[..len];
            if attr & FILE_ATTRIBUTE_REPARSE_POINT == 0 && name != [46] && name != [46,46] {
                if attr & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    use std::os::windows::ffi::OsStringExt;
                    dirs.push(dir.join(std::ffi::OsString::from_wide(name)));
                } else {
                    total.bytes = total.bytes.saturating_add((u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow));
                    total.files = total.files.saturating_add(1);
                }
            }
            steps += 1;
            if steps % 64 == 0 && stale() {
                unsafe { FindClose(h); }
                return None;
            }
            if unsafe { FindNextFileW(h, &mut data) } == 0 {
                total.skipped |= unsafe { GetLastError() } != ERROR_NO_MORE_FILES;
                break;
            }
        }
        unsafe { FindClose(h); }
    }
    Some(total)
}

#[derive(serde::Deserialize, serde::Serialize)]
struct DiskEntry { path: PathBuf, modified: u64, timestamp: u64, total: FolderTotal }

fn disk_path(path: &Path) -> Option<PathBuf> {
    let mut hash = DefaultHasher::new();
    path.hash(&mut hash);
    Some(PathBuf::from(env::var_os("LOCALAPPDATA")?).join("rust-explorer").join("dirsize-cache-v1")
        .join(format!("{:03x}.toml", hash.finish() % 4096)))
}

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }

fn fallback(job: &Work, stale: impl Fn() -> bool) -> Option<FolderTotal> {
    let disk = disk_path(&job.path);
    if !job.refresh && let Some(entry) = disk.as_ref().and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| toml::from_str::<DiskEntry>(&s).ok())
        .filter(|e| e.path == job.path && e.modified == job.modified && now().saturating_sub(e.timestamp) < FALLBACK_TTL.as_secs()) {
        return Some(entry.total);
    }
    let total = walk(&job.path, &stale)?;
    if !stale() && let Some(file) = disk {
        let entry = DiskEntry { path: job.path.clone(), modified: job.modified, timestamp: now(), total };
        if let Ok(data) = toml::to_string(&entry) {
            let tmp = file.with_extension(format!("{}-{:?}.tmp", std::process::id(), std::thread::current().id()));
            if fs::create_dir_all(file.parent().unwrap()).is_ok() && fs::write(&tmp, data).is_ok()
                && fs::rename(&tmp, file).is_err() {
                let _ = fs::remove_file(tmp);
            }
        }
    }
    Some(total)
}

fn post(hwnd: usize, reply: Result) {
    let result = Box::into_raw(Box::new(reply));
    if unsafe { PostMessageW(hwnd as HWND, WM_DIRSIZE, result as usize, 0) } == 0 {
        unsafe { drop(Box::from_raw(result)); }
    }
}

fn dispatch_fallback(batch: &Batch, missing: impl Fn(&str) -> bool) {
    let queue = ENUMERATE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Work>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..4 {
            let rx = rx.clone();
            std::thread::spawn(move || {
                use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL); }
                loop {
                    let job = { rx.lock().unwrap().recv() };
                    let Ok(job) = job else { break };
                    let stale = || GENERATION[job.pane].load(Relaxed) != job.generation;
                    if stale() { continue; }
                    let total = fallback(&job, stale);
                    if stale() { continue; }
                    post(job.hwnd, Result { dir: job.path.parent().unwrap().to_owned(), pane: job.pane,
                        generation: job.generation, indexed: false, started: Instant::now(),
                        totals: vec![(job.name, job.modified, total)] });
                }
            });
        }
        tx
    });
    for (name, modified) in &batch.rows {
        if missing(name) {
            let _ = queue.send(Work { path: batch.dir.join(name), name: name.clone(), modified: *modified, hwnd: batch.hwnd,
                pane: batch.pane, generation: batch.generation, refresh: batch.refresh });
        }
    }
}

fn worker(rx: mpsc::Receiver<Batch>) {
    let mut next = rx.recv().ok();
    while let Some(mut batch) = next.take() {
        while let Ok(fresh) = rx.try_recv() { batch = fresh; }
        if batch.stale() { next = rx.recv().ok(); continue; }
        let drive = ntfs(&batch.dir);
        let mut attempted = HashSet::new();
        let mut previous = None;
        let mut last_index = Instant::now();
        let mut fallback_since = Instant::now();
        loop {
            if batch.stale() { next = rx.recv().ok(); break; }
            if fallback_since.elapsed() >= FALLBACK_TTL / 2 {
                attempted.clear();
                fallback_since = Instant::now();
            }
            let answer = drive.and_then(|d| winrust_common::search::dir_sizes(d, &batch.dir.to_string_lossy()));
            if answer.is_none() && previous.is_some() {
                attempted.clear();
                post(batch.hwnd, Result { dir: batch.dir.clone(), pane: batch.pane, generation: batch.generation,
                    indexed: true, started: batch.started, totals: Vec::new() });
            }
            if let Some(answer) = &answer {
                if previous.as_ref() != Some(answer) || last_index.elapsed() >= FALLBACK_TTL / 2 {
                    let totals = batch.rows.iter().filter_map(|(name, modified)| {
                        let &[bytes, _, files] = answer.get(name)?;
                        Some((name.clone(), *modified, Some(FolderTotal { bytes, files, skipped: false })))
                    }).collect();
                    post(batch.hwnd, Result { dir: batch.dir.clone(), pane: batch.pane, generation: batch.generation,
                        indexed: true, started: batch.started, totals });
                    last_index = Instant::now();
                }
            }
            let missing: HashSet<_> = batch.rows.iter().filter_map(|(name, _)| {
                (answer.as_ref().is_none_or(|a| !a.contains_key(name)) && attempted.insert(name.clone())).then_some(name.as_str())
            }).collect();
            if !missing.is_empty() { dispatch_fallback(&batch, |name| missing.contains(name)); }
            previous = answer;
            let wait = if drive.is_none() { FALLBACK_TTL / 2 } else if previous.is_some() {
                Duration::from_secs(2)
            } else { Duration::from_millis(350) };
            match rx.recv_timeout(wait) {
                Ok(fresh) => { next = Some(fresh); break; }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

pub(crate) fn invalidate_children(dir: &Path) {
    CACHE.with_borrow_mut(|cache| cache.retain(|path, _| path.parent() != Some(dir)));
    REFRESH.with_borrow_mut(|r| r[PANE.get()] = true);
}

pub(crate) fn details(path: &Path, modified: u64) -> Option<String> {
    let t = cached(path, modified).flatten()?;
    Some(if t.skipped { format!("已读取 {} 字节。部分项目无法读取，显示下限。", t.bytes) }
        else { format!("{} 字节 · {} 个文件", t.bytes, t.files) })
}

pub(crate) fn new_listing(pane: usize) {
    GENERATION[pane].fetch_add(1, Relaxed);
    INDEXED.with_borrow_mut(|p| p[pane].clear());
}

pub(crate) fn schedule(hwnd: HWND, pane: usize, dir: &Path, rows: &[(String,u64)]) {
    if is_pc(dir) || desk() || zipx::split_zip(dir).is_some() || sh::is_portable(dir) || rows.is_empty() { return; }
    let tx = BATCHES[pane].get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || worker(rx));
        tx
    });
    let started = Instant::now();
    qa_line(format!("LIST pane={pane} dir={dir:?} count={}", rows.len()));
    let _ = tx.send(Batch { dir: dir.to_owned(), rows: rows.to_owned(), hwnd: hwnd as usize, pane, started,
        generation: GENERATION[pane].load(Relaxed), refresh: REFRESH.with_borrow_mut(|r| std::mem::take(&mut r[pane])) });
}

fn qa_line(line: String) {
    if option_env!("WINRUST_QA_PIPE_SUFFIX").is_some() && let Some(path) = env::var_os("WINRUST_QA_DIRSIZE_LOG")
        && let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

pub(crate) fn folder_text(_hwnd: HWND, _pane: usize, dir: &Path, name: &str, modified: u64) -> String {
    if is_pc(dir) || desk() || zipx::split_zip(dir).is_some() || sh::is_portable(dir) { return String::new(); }
    match cached(&dir.join(name), modified) {
        Some(Some(t)) if t.skipped => format!("≥{}", size_text(t.bytes)),
        Some(Some(t)) if t.bytes == 0 => "0 B".into(),
        Some(Some(t)) => size_text(t.bytes),
        Some(None) => "—".into(),
        None => "…".into(),
    }
}

fn cached(path: &Path, modified: u64) -> Option<Option<FolderTotal>> {
    CACHE.with_borrow(|cache| cache.get(path).filter(|(time, _, at)| *time == modified && at.elapsed() < FALLBACK_TTL)
        .map(|(_, n, _)| *n))
}

pub(crate) fn populate(dir: &Path, rows: &mut [Row]) {
    for row in rows.iter_mut().filter(|r| r.dir && !r.hdr) {
        if let Some(Some(total)) = cached(&dir.join(&row.name), row.time) { row.size = total.bytes; }
    }
}

pub(crate) unsafe fn handle(raw: usize) {
    let msg = unsafe { *Box::from_raw(raw as *mut Result) };
    if GENERATION[msg.pane].load(Relaxed) != msg.generation { return; }
    let count = msg.totals.len();
    if msg.indexed { INDEXED.with_borrow_mut(|v| v[msg.pane] = msg.totals.iter().map(|(n,_,_)| n.clone()).collect()); }
    let mut redraw = None;
    in_pane(msg.pane, || ST.with_borrow_mut(|st| {
        if st.dir != msg.dir { return; }
        CACHE.with_borrow_mut(|cache| {
            if cache.len() + count > 8192 { cache.retain(|_, (_, _, at)| at.elapsed() < FALLBACK_TTL); }
            if cache.len() + count > 8192 { cache.clear(); }
            for (name, modified, total) in msg.totals {
                if !msg.indexed && INDEXED.with_borrow(|v| v[msg.pane].contains(&name)) { continue; }
                cache.insert(msg.dir.join(&name), (modified, total, Instant::now()));
            }
            for row in st.rows.iter_mut().filter(|r| r.dir && !r.hdr) {
                if let Some((_, Some(t), _)) = cache.get(&msg.dir.join(&row.name)) { row.size = t.bytes; }
            }
        });
        redraw = Some(st.list);
    }));
    if let Some(list) = redraw {
        unsafe { InvalidateRect(list, ptr::null(), 0); }
        if option_env!("WINRUST_QA_PIPE_SUFFIX").is_some() {
            if msg.indexed && count != 0 {
                unsafe { windows_sys::Win32::Graphics::Gdi::UpdateWindow(list); }
            }
            qa_line(format!("PAINT pane={} dir={:?} source={} count={} elapsed_ms={:.3}",
                msg.pane, msg.dir, if msg.indexed && count != 0 { "index" } else if msg.indexed { "offline" } else { "fallback" },
                count, msg.started.elapsed().as_secs_f64() * 1000.));
        }
    }
}

struct Capacity {
    total: u64,
    free: u64,
}

struct CapacityResult {
    root: PathBuf,
    data: Option<Capacity>,
}

#[derive(Clone, Copy)]
pub(crate) enum DriveSpace {
    Loading,
    Unavailable,
    Ready { total: u64, free: u64 },
}

thread_local! {
    static SPACES: RefCell<HashMap<PathBuf, (Option<Capacity>, Instant)>> = RefCell::new(HashMap::new());
    static SPACE_PENDING: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
}

pub(crate) fn drive_space(hwnd: HWND, root: &Path) -> DriveSpace {
    if let Some(space) = SPACES.with_borrow(|c| c.get(root).filter(|(_, time)| time.elapsed() < Duration::from_secs(60))
        .map(|(data, _)| data.as_ref().map_or(DriveSpace::Unavailable, |cap| DriveSpace::Ready { total: cap.total, free: cap.free }))) {
        return space;
    }
    let root = root.to_owned();
    if SPACE_PENDING.with_borrow_mut(|p| p.insert(root.clone())) {
        let hwnd = hwnd as usize;
        std::thread::spawn(move || {
            let mut total = 0;
            let mut free = 0;
            let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                w(&root.to_string_lossy()).as_ptr(), ptr::null_mut(), &mut total, &mut free) };
            let data = (ok != 0 && total > 0).then_some(Capacity { total, free: free.min(total) });
            let result = Box::into_raw(Box::new(CapacityResult { root, data }));
            if unsafe { PostMessageW(hwnd as HWND, WM_DRIVE_CAPACITY, result as usize, 0) } == 0 {
                unsafe { drop(Box::from_raw(result)); }
            }
        });
    }
    DriveSpace::Loading
}

pub(crate) unsafe fn handle_capacity(hwnd: HWND, raw: usize) {
    let CapacityResult { root, data } = unsafe { *Box::from_raw(raw as *mut CapacityResult) };
    SPACE_PENDING.with_borrow_mut(|p| { p.remove(&root); });
    SPACES.with_borrow_mut(|m| { m.insert(root, (data, Instant::now())); });
    let left = ST.with_borrow(|st| st.list);
    unsafe { InvalidateRect(left, ptr::null(), 0); }
    let right = in_pane(1, || ST.with_borrow(|p| p.list));
    unsafe { InvalidateRect(right, ptr::null(), 0); }
    unsafe { InvalidateRect(hwnd, ptr::null(), 0); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_skips_junction_without_counting_target_bytes() {
        let root = env::temp_dir().join(format!("rx-junction-test-{}", std::process::id()));
        let tree = root.join("tree");
        let outside = root.join("outside");
        let junction = tree.join("junction");
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(tree.join("readable"), [0; 17]).unwrap();
        fs::write(outside.join("not-counted"), [0; 99]).unwrap();
        // A directory junction is a real reparse point and does not require symlink privileges.
        let output = std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J"]).arg(&junction).arg(&outside).output().unwrap();
        let result = if output.status.success() { walk(&tree, || false) } else { None };
        if output.status.success() { fs::remove_dir(&junction).unwrap(); }
        fs::remove_dir_all(&root).unwrap();
        assert!(output.status.success());
        assert_eq!(result, Some(FolderTotal { bytes: 17, files: 1, skipped: false }));
    }
}
