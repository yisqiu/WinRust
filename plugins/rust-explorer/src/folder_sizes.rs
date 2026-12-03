//! Visible folder totals are calculated off the UI thread and reused in both panes.
use super::*;
use std::collections::{HashMap, HashSet};
use std::sync::{OnceLock, atomic::AtomicU32, mpsc};
use std::time::{Duration, Instant};
use windows_sys::Win32::{Storage::FileSystem::GetDriveTypeW, System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST}};

static GENERATION: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static QUEUES: [OnceLock<mpsc::Sender<Job>>; 2] = [OnceLock::new(), OnceLock::new()];

struct Job {
    hwnd: usize,
    pane: usize,
    generation: u32,
    path: PathBuf,
    modified: u64,
}

pub(crate) struct Result {
    job: Job,
    total: Option<FolderTotal>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FolderTotal {
    bytes: u64,
    skipped: bool,
}

type Cache = HashMap<PathBuf, (u64, Option<FolderTotal>, Instant)>;
thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(HashMap::new());
    static PENDING: RefCell<[HashSet<PathBuf>; 2]> = RefCell::new(Default::default());
}

fn local(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(p)) = path.components().next() else { return false };
    let letter = match p.kind() { Prefix::Disk(c) | Prefix::VerbatimDisk(c) => c, _ => return false };
    let root = [letter as u16, 58, 92, 0];
    // DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_CDROM or DRIVE_RAMDISK.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

fn walk(path: &Path, stale: impl Fn() -> bool) -> Option<FolderTotal> {
    walk_reading(path, stale, |dir| fs::read_dir(dir))
}

fn walk_reading(path: &Path, stale: impl Fn() -> bool, read: impl Fn(&Path) -> std::io::Result<fs::ReadDir>) -> Option<FolderTotal> {
    const REPARSE_POINT: u32 = 0x400;
    let root = fs::symlink_metadata(path).ok()?;
    if root.file_attributes() & REPARSE_POINT != 0 { return None; }
    let mut dirs = vec![path.to_owned()];
    let mut total = FolderTotal { bytes: 0, skipped: false };
    while let Some(dir) = dirs.pop() {
        if stale() { return None; }
        let entries = match read(&dir) {
            Ok(entries) => entries,
            Err(_) if dir == path => return None,
            Err(_) => { total.skipped = true; continue; }
        };
        for entry in entries {
            if stale() { return None; }
            let Ok(entry) = entry else { total.skipped = true; continue; };
            let Ok(meta) = entry.metadata() else { total.skipped = true; continue; };
            if meta.file_attributes() & REPARSE_POINT != 0 { continue; }
            if meta.is_dir() { dirs.push(entry.path()); }
            else { total.bytes = total.bytes.saturating_add(meta.len()); }
        }
    }
    Some(total)
}

/// An explicit refresh must rescan immediate children even when only a deeper directory changed.
pub(crate) fn invalidate_children(dir: &Path) {
    CACHE.with_borrow_mut(|cache| cache.retain(|path, _| path.parent() != Some(dir)));
}

pub(crate) fn details(path: &Path, modified: u64) -> Option<String> {
    let total = cached(path, modified).flatten()?;
    Some(if total.skipped {
        format!("已读取 {} 字节。部分项目无法读取，显示下限。", total.bytes)
    } else {
        format!("{} 字节", total.bytes)
    })
}

pub(crate) fn new_listing(pane: usize) {
    GENERATION[pane].fetch_add(1, Relaxed);
    PENDING.with_borrow_mut(|p| p[pane].clear());
}

pub(crate) fn folder_text(hwnd: HWND, pane: usize, dir: &Path, name: &str, modified: u64) -> String {
    if is_pc(dir) || desk() || zipx::split_zip(dir).is_some() || sh::is_portable(dir) { return String::new(); }
    let path = dir.join(name);
    if let Some(value) = cached(&path, modified) {
        return value.map(|total| {
            let formatted = size_text(total.bytes);
            if total.skipped { format!("≥{formatted}") } else { formatted }
        }).unwrap_or_else(|| "—".into());
    }
    if PENDING.with_borrow_mut(|p| p[pane].insert(path.clone())) {
        let send = QUEUES[pane].get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::spawn(move || {
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST); }
                for job in rx {
                    let stale = || GENERATION[job.pane].load(Relaxed) != job.generation;
                    if stale() { continue; }
                    let total = if local(&job.path) { walk(&job.path, &stale) } else { None };
                    if stale() { continue; }
                    let hwnd = job.hwnd as HWND;
                    let result = Box::into_raw(Box::new(Result { job, total }));
                    if unsafe { PostMessageW(hwnd, WM_DIRSIZE, result as usize, 0) } == 0 {
                        unsafe { drop(Box::from_raw(result)); }
                    }
                }
            });
            tx
        });
        let _ = send.send(Job { hwnd: hwnd as usize, pane, generation: GENERATION[pane].load(Relaxed), path, modified });
    }
    "…".into()
}

fn cached(path: &Path, modified: u64) -> Option<Option<FolderTotal>> {
    CACHE.with_borrow(|cache| cache.get(path).filter(|(time, _, at)| *time == modified && at.elapsed() < Duration::from_secs(300)).map(|(_, n, _)| *n))
}

pub(crate) fn populate(dir: &Path, rows: &mut [Row]) {
    for row in rows.iter_mut().filter(|r| r.dir && !r.hdr) {
        if let Some(Some(total)) = cached(&dir.join(&row.name), row.time) { row.size = total.bytes; }
    }
}

pub(crate) unsafe fn handle(raw: usize) {
    let Result { job, total } = unsafe { *Box::from_raw(raw as *mut Result) };
    if GENERATION[job.pane].load(Relaxed) != job.generation { return; }
    PENDING.with_borrow_mut(|p| { p[job.pane].remove(&job.path); });
    CACHE.with_borrow_mut(|c| {
        if c.len() >= 4096 { c.retain(|_, (_, _, at)| at.elapsed() < Duration::from_secs(300)); }
        if c.len() >= 4096 { c.clear(); }
        c.insert(job.path.clone(), (job.modified, total, Instant::now()));
    });
    let Some(name) = job.path.file_name().map(|s| s.to_string_lossy().into_owned()) else { return };
    let (list, entry) = in_pane(job.pane, || ST.with_borrow_mut(|st| {
        let item = st.rows.iter_mut().position(|r| {
            if r.dir && r.name == name { if let Some(total) = total { r.size = total.bytes; } true } else { false }
        });
        (st.list, item)
    }));
    if let Some(i) = entry { put(list, LVM_REDRAWITEMS, i, i as isize); }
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
    fn walk_skips_inaccessible_child_and_keeps_readable_bytes() {
        let root = env::temp_dir().join(format!("rx-denied-test-{}", std::process::id()));
        let denied = root.join("denied");
        fs::create_dir_all(&denied).unwrap();
        fs::write(root.join("readable"), [0; 23]).unwrap();
        fs::write(denied.join("not-counted"), [0; 60]).unwrap();
        let total = walk_reading(&root, || false, |dir| {
            if dir == denied {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                fs::read_dir(dir)
            }
        });
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(total, Some(FolderTotal { bytes: 23, skipped: true }));
    }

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
        assert_eq!(result, Some(FolderTotal { bytes: 17, skipped: false }));
    }
}
