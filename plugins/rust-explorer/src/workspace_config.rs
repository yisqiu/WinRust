use super::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::OpenOptions,
    io,
    sync::{OnceLock, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CONFIG: &str = "workspace.toml";
const LEGACY_SETTINGS: [&str; 7] = [
    "rail-width.txt", "rail-colors.txt", "rail-icon.txt", "rail-text.txt",
    "default-sort.txt", "toolbar-buttons.txt", "desktop-color.txt",
];
const HISTORY_LIMIT: usize = 40;
const WRITE_DELAY: Duration = Duration::from_millis(700);

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Visit {
    pub(crate) path: PathBuf,
    at: i64,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Configuration {
    settings: BTreeMap<String, String>,
    history: Vec<Visit>,
}

impl Visit {
    pub(crate) fn new(path: PathBuf) -> Self {
        let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as i64;
        Self { path, at }
    }
}

pub(crate) fn merge_visits(current: &mut Vec<Visit>, incoming: impl IntoIterator<Item = Visit>) {
    current.extend(incoming);
    current.sort_by_key(|entry| std::cmp::Reverse(entry.at));
    let mut paths = HashSet::new();
    current.retain(|entry| paths.insert(entry.path.to_string_lossy().to_lowercase()));
    current.truncate(HISTORY_LIMIT);
}

fn legacy(root: &Path) -> Configuration {
    let settings = LEGACY_SETTINGS.into_iter().filter_map(|key| {
        fs::read_to_string(root.join(key)).ok().map(|value| (key.to_owned(), value))
    }).collect();
    let mut history = Vec::new();
    if let Ok(text) = fs::read_to_string(root.join("folder-history.txt")) {
        merge_visits(&mut history, text.lines().filter(|s| !s.is_empty()).map(|path| Visit { path: path.into(), at: 0 }));
    }
    Configuration { settings, history }
}

fn read(root: &Path) -> io::Result<Configuration> {
    match fs::read_to_string(root.join(CONFIG)) {
        Ok(text) => toml::from_str(&text).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(legacy(root)),
        Err(error) => Err(error),
    }
}

fn change(root: &Path, apply: impl FnOnce(&mut Configuration)) -> io::Result<()> {
    fs::create_dir_all(root)?;
    // Locks out other explorer processes through the complete read/merge/rename transaction.
    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(root.join("workspace.lock"))?;
    lock.lock()?;
    let mut config = read(root)?;
    apply(&mut config);
    let text = toml::to_string(&config).map_err(io::Error::other)?;
    let temp = root.join(format!("workspace.{}.tmp", std::process::id()));
    let result = fs::write(&temp, text).and_then(|_| fs::rename(&temp, root.join(CONFIG)));
    if result.is_err() { let _ = fs::remove_file(&temp); }
    result
}

fn root() -> PathBuf { place_file().parent().expect("workspace directory").to_owned() }

thread_local! {
    static SETTINGS: RefCell<Configuration> = RefCell::new(read(&root()).unwrap_or_default());
}

pub(crate) fn migrate() {
    let root = root();
    if !root.join(CONFIG).exists() && LEGACY_SETTINGS.iter().chain([&"folder-history.txt"]).any(|key| root.join(key).is_file()) {
        if let Err(error) = change(&root, |_| {}) { eprintln!("Workspace settings migration: {error}"); }
    }
}

pub(crate) fn preference(key: &str) -> Option<String> {
    SETTINGS.with_borrow(|config| config.settings.get(key).cloned())
}

pub(crate) fn save_preference(key: &str, value: &str) -> io::Result<()> {
    change(&root(), |config| { config.settings.insert(key.to_owned(), value.to_owned()); })?;
    SETTINGS.with_borrow_mut(|config| { config.settings.insert(key.to_owned(), value.to_owned()); });
    Ok(())
}

pub(crate) fn visits() -> Vec<Visit> {
    SETTINGS.with_borrow(|config| config.history.clone())
}

enum Write {
    Visit(Visit),
    Flush(mpsc::Sender<io::Result<()>>),
}

static WRITER: OnceLock<mpsc::Sender<Write>> = OnceLock::new();

fn write_batch(root: &Path, pending: &mut Vec<Visit>) -> io::Result<()> {
    if pending.is_empty() { return Ok(()); }
    change(root, |config| merge_visits(&mut config.history, pending.iter().cloned()))?;
    pending.clear();
    Ok(())
}

fn writer(root: PathBuf, rx: mpsc::Receiver<Write>) {
    let mut pending = Vec::new();
    let mut deadline = Instant::now();
    loop {
        let command = if pending.is_empty() {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        };
        match command {
            Ok(Write::Visit(visit)) => {
                if pending.is_empty() { deadline = Instant::now() + WRITE_DELAY; }
                merge_visits(&mut pending, [visit]);
            }
            Ok(Write::Flush(done)) => { let _ = done.send(write_batch(&root, &mut pending)); }
            Err(mpsc::RecvTimeoutError::Disconnected) => { let _ = write_batch(&root, &mut pending); break; }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !pending.is_empty() && Instant::now() >= deadline {
            if let Err(error) = write_batch(&root, &mut pending) { eprintln!("Workspace history: {error}"); }
            deadline = Instant::now() + WRITE_DELAY;
        }
    }
}

pub(crate) fn queue_visit(visit: Visit) {
    let tx = WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let root = root();
        std::thread::spawn(move || writer(root, rx));
        tx
    });
    let _ = tx.send(Write::Visit(visit));
}

pub(crate) fn flush_history() {
    if let Some(writer) = WRITER.get() {
        let (tx, rx) = mpsc::channel();
        if writer.send(Write::Flush(tx)).is_ok() {
            match rx.recv_timeout(Duration::from_secs(3)) {
                Ok(Ok(())) => {}
                Ok(Err(error)) => eprintln!("Workspace history on close: {error}"),
                Err(error) => eprintln!("Workspace history flush: {error}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visit(path: impl Into<PathBuf>, at: i64) -> Visit { Visit { path: path.into(), at } }

    #[test]
    fn history_uses_newest_case_insensitive_visit_and_caps_at_forty() {
        let mut rows = (0..40).map(|i| visit(format!("C:/目录/{i:02}"), i)).collect();
        merge_visits(&mut rows, [visit("c:/目录/39", 100), visit("C:/新增", 41)]);
        assert_eq!(rows.len(), 40);
        assert_eq!(rows[0].path, Path::new("c:/目录/39"));
        assert_eq!(rows[1].path, Path::new("C:/新增"));
        assert!(!rows.iter().any(|v| v.at == 39 || v.at == 0));
    }

    #[test]
    fn old_preferences_and_history_migrate_once_into_workspace_config() {
        let root = env::temp_dir().join(format!("rx-config-test-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("rail-width.txt"), "112").unwrap();
        fs::write(root.join("rail-colors.txt"), "history\t5\nshortcut:1\t3").unwrap();
        fs::write(root.join("folder-history.txt"), "C:/甲\nc:/乙\nc:/甲").unwrap();
        change(&root, |_| {}).unwrap();
        fs::write(root.join("rail-width.txt"), "24").unwrap();
        let config = read(&root).unwrap();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(config.settings["rail-width.txt"], "112");
        assert_eq!(config.settings["rail-colors.txt"], "history\t5\nshortcut:1\t3");
        assert_eq!(config.history.into_iter().map(|v| v.path).collect::<Vec<_>>(), [PathBuf::from("C:/甲"), PathBuf::from("c:/乙")]);
    }
}
