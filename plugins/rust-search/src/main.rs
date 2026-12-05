// rs [-d X] <term>...   search file names on an NTFS volume (reads the MFT; needs an admin shell).
// rs [-d X] --serve     keep the index in memory, follow the USN journal, answer queries over a named pipe.
// With a server running, `rs <term>` answers in milliseconds; without one it scans the volume itself.
// rs --install / --uninstall   (admin) run the server at every boot as a SYSTEM scheduled task.
use std::{
    env,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    mem::{size_of, ManuallyDrop},
    os::windows::io::FromRawHandle,
    path::PathBuf,
    ptr,
    sync::{Arc, Mutex, RwLock},
    thread,
    time::{Duration, Instant},
};
mod common;
mod sizes;
mod changes;
mod dirpipe;
mod hardnames;
mod linktot;
mod scm;
mod sizesearch;
mod snapshot_map;
use common::*;
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SECURITY_ATTRIBUTES},
    Storage::FileSystem::*,
    System::{IO::DeviceIoControl, Ioctl::*, Pipes::*},
};

/// Compact file index. A file's slot is its MFT record number (the low 48 bits of the FRN; the sequence
/// number is dropped), so lookup is a plain Vec index. Names live in one byte arena instead of one
/// String each. ~12 bytes per slot + the name bytes, about a third of a HashMap<u64, (u64, String)>.
#[derive(Clone, Copy, Default)]
#[repr(C, packed(2))] // 10 bytes, not 12: ~3 MB less per 1.6 M slots (the snapshot file keeps its 12-byte slots)
struct Ent {
    parent: u32, // parent's record number
    off: u32,    // name offset in the arena
    len: u16,    // name length in bytes; 0 = slot unused
}

const _: () = assert!(size_of::<Ent>() == 10);

#[derive(Default)]
struct Index {
    ents: Vec<Ent>,
    sizes: sizes::Sizes,
    children: dirpipe::Children,
    epoch: u64,
    names_revision: u64,
    links: linktot::Links,
    arena: Vec<u8>,
    live: usize,
    garbage: usize, // arena bytes owned by deleted/renamed entries
}

fn new_epoch()->u64 {
    use std::sync::atomic::{AtomicU64,Ordering::Relaxed};
    static EPOCH:AtomicU64=AtomicU64::new(1);
    EPOCH.fetch_add(1,Relaxed)
}

const MAGIC: &[u8; 8] = b"RSIDX003";
const REC_MASK: u64 = (1 << 48) - 1;
const MAX_REC: usize = 1 << 28; // ignore absurd record numbers rather than allocating for them

impl Index {
    fn new() -> Self {
        Self {epoch:new_epoch(),..Self::default()}
    }

    fn len(&self) -> usize {
        self.live
    }

    fn insert(&mut self, frn: u64, parent: u64, name: &str) {
        let rec = (frn & REC_MASK) as usize;
        if rec >= MAX_REC || name.len() > u16::MAX as usize {
            return;
        }
        if rec >= self.ents.len() {
            // grow in fixed chunks: after shrink() a doubling Vec would double the whole index
            if rec >= self.ents.capacity() {
                self.ents.reserve_exact(rec + 1 - self.ents.len() + (1 << 16));
            }
            self.ents.resize(rec + 1, Ent::default());
        }
        if self.get(rec as u32)==Some(((parent & REC_MASK) as u32,name)) {return;}
        self.names_revision=self.names_revision.wrapping_add(1);
        let old = self.ents[rec].len as usize;
        if old > 0 {
            self.garbage += old;
        } else {
            self.live += 1;
        }
        if self.arena.capacity() - self.arena.len() < name.len() {
            self.arena.reserve_exact(1 << 20);
        }
        let off = self.arena.len() as u32;
        self.arena.extend_from_slice(name.as_bytes());
        self.ents[rec] = Ent { parent: (parent & REC_MASK) as u32, off, len: name.len() as u16 };
        // a dead name is kept until it is an eighth of the arena (was a third: ~4 MB held for nothing on a busy disk)
        if self.garbage > (2 << 20) && self.garbage * 8 > self.arena.len() {
            self.compact();
        }
    }

    fn remove(&mut self, frn: u64) {
        if let Some(e) = self.ents.get_mut((frn & REC_MASK) as usize) {
            if e.len > 0 {
                self.garbage += e.len as usize;
                e.len = 0;
                self.live -= 1;
                self.names_revision=self.names_revision.wrapping_add(1);
            }
        }
    }

    fn name(&self, e: &Ent) -> &str {
        // SAFETY: the arena only ever receives bytes of a &str, and (off, len) always span one whole name.
        unsafe { std::str::from_utf8_unchecked(&self.arena[e.off as usize..e.off as usize + e.len as usize]) }
    }

    /// (parent record, name) of a live record.
    fn get(&self, rec: u32) -> Option<(u32, &str)> {
        self.ents.get(rec as usize).filter(|e| e.len > 0).map(|e| (e.parent, self.name(e)))
    }

    /// `f(record number, name)` over every live entry, split across all cores; results keep record order.
    fn par_filter_map<T: Send>(&self, f: impl Fn(u32, &str) -> Option<T> + Sync) -> Vec<T> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        let chunk = self.ents.len().div_ceil(threads).max(1);
        std::thread::scope(|s| {
            let f = &f;
            let jobs: Vec<_> = self
                .ents
                .chunks(chunk)
                .enumerate()
                .map(|(ci, c)| {
                    s.spawn(move || {
                        let live = c.iter().enumerate().filter(|(_, e)| e.len > 0);
                        live.filter_map(|(i, e)| f((ci * chunk + i) as u32, self.name(e))).collect::<Vec<T>>()
                    })
                })
                .collect();
            jobs.into_iter().flat_map(|j| j.join().unwrap()).collect()
        })
    }

    fn compact(&mut self) {
        let mut arena = Vec::with_capacity(self.arena.len() - self.garbage);
        for e in self.ents.iter_mut().filter(|e| e.len > 0) {
            let s = e.off as usize;
            let off = arena.len() as u32;
            arena.extend_from_slice(&self.arena[s..s + e.len as usize]);
            e.off = off;
        }
        self.arena = arena;
        self.garbage = 0;
    }

    /// Snapshot file: header, then the slots, then the name arena. `jid`/`usn` = the journal position the
    /// snapshot is consistent with, so a later run can replay only what changed since.
    fn write_to(&self, w: &mut impl Write, jid: u64, usn: i64) -> io::Result<()> {
        w.write_all(MAGIC)?;
        for v in [jid, usn as u64, self.ents.len() as u64, self.arena.len() as u64, self.live as u64] {
            w.write_all(&v.to_le_bytes())?;
        }
        for e in &self.ents {
            w.write_all(&e.parent.to_le_bytes())?;
            w.write_all(&e.off.to_le_bytes())?;
            w.write_all(&e.len.to_le_bytes())?;
            w.write_all(&[0, 0])?;
        }
        w.write_all(&self.arena)?;
        self.sizes.write(w)?;
        self.links.write(w)
    }

    /// Inverse of write_to. None for anything that is not a fully consistent snapshot: the arena is read
    /// back through `from_utf8_unchecked`, so every live name is re-validated here.
    fn read_from(b: &[u8]) -> Option<(Index, u64, i64)> { Self::decode(b, None) }

    fn decode(b: &[u8], mapping: Option<(&File, bool)>) -> Option<(Index, u64, i64)> {
        const HEADER: usize = 8 + 5 * 8;
        if b.len() < HEADER || &b[..8] != MAGIC {
            return None;
        }
        let num = |i: usize| u64::from_le_bytes(b[8 + i * 8..16 + i * 8].try_into().unwrap());
        let (jid, usn, n_ents, arena_len, live) = (num(0), num(1) as i64, num(2) as usize, num(3) as usize, num(4) as usize);
        if n_ents > MAX_REC { return None; }
        let slots_end = HEADER + n_ents * 12;
        let arena_end = slots_end.checked_add(arena_len)?;
        let arena = b.get(slots_end..arena_end)?.to_vec();
        let tail = b.get(arena_end..)?;
        let count = usize::try_from(u64::from_le_bytes(tail.get(..8)?.try_into().ok()?)).ok()?;
        let split = count.checked_mul(24)?.checked_add(8)?;
        let (size_bytes, link_bytes) = tail.split_at_checked(split)?;
        if count > n_ents { return None; }
        let sizes = match mapping {
            Some((file, alternative)) if count != 0 => snapshot_map::Snapshot::region(file, arena_end + 8, count * 24).ok()
                .and_then(|map| sizes::Sizes::from_mapping(Arc::new(map), 0, count, alternative))
                .or_else(|| sizes::Sizes::read(size_bytes, n_ents))?,
            _ => sizes::Sizes::read(size_bytes, n_ents)?,
        };
        let links = linktot::Links::read(link_bytes, n_ents)?;
        let (mut ents, mut seen, mut used) = (Vec::with_capacity(n_ents), 0usize, 0usize);
        for c in b[HEADER..HEADER + n_ents * 12].chunks_exact(12) {
            let e = Ent { parent: u32::from_le_bytes(c[0..4].try_into().unwrap()), off: u32::from_le_bytes(c[4..8].try_into().unwrap()), len: u16::from_le_bytes(c[8..10].try_into().unwrap()) };
            if e.len > 0 {
                let name = arena.get(e.off as usize..e.off as usize + e.len as usize)?;
                std::str::from_utf8(name).ok()?;
                seen += 1;
                used += e.len as usize;
            }
            ents.push(e);
        }
        if seen != live { return None; }
        let mut idx = Index { ents, sizes, children: Default::default(), links, epoch:new_epoch(), names_revision:0, arena, live, garbage: arena_len.saturating_sub(used) };
        idx.rebuild_children();
        Some((idx, jid, usn))
    }

    /// Drop the slack left by growth; call once after the initial scan.
    fn shrink(&mut self) {
        self.compact();
        self.ents.shrink_to_fit();
        self.arena.shrink_to_fit();
    }
}
const SHOW: usize = 100;

fn open_volume(drive: char) -> Result<HANDLE, String> {
    let path: Vec<u16> = format!("\\\\.\\{drive}:").encode_utf16().chain([0]).collect();
    let h = unsafe {
        CreateFileW(path.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, ptr::null(), OPEN_EXISTING, 0, ptr::null_mut())
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(format!(
            "cannot open {drive}: (error {}). Run from an elevated (admin) shell; volume must be NTFS.",
            unsafe { GetLastError() }
        ));
    }
    Ok(h)
}

/// Calls f(frn, parent frn, reason, name) for each USN_RECORD_V2 in an ioctl reply (first 8 bytes = next cursor).
fn records(b: &[u8], mut f: impl FnMut(u64, u64, u32, u32, String)) {
    let mut off = 8;
    while off + 60 <= b.len() {
        let r = &b[off..];
        let len = u32::from_le_bytes(r[0..4].try_into().unwrap()) as usize;
        if !(60..=r.len()).contains(&len) || u16::from_le_bytes(r[4..6].try_into().unwrap()) != 2 {
            break; // only V2 (NTFS)
        }
        let frn = u64::from_le_bytes(r[8..16].try_into().unwrap());
        let parent = u64::from_le_bytes(r[16..24].try_into().unwrap());
        let reason = u32::from_le_bytes(r[40..44].try_into().unwrap());
        let nlen = u16::from_le_bytes(r[56..58].try_into().unwrap()) as usize;
        let noff = u16::from_le_bytes(r[58..60].try_into().unwrap()) as usize;
        let attrs = u32::from_le_bytes(r[52..56].try_into().unwrap());
        let Some(bytes) = r[..len].get(noff..noff + nlen) else { break };
        let name: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        f(frn, parent, reason, attrs, String::from_utf16_lossy(&name));
        off += len;
    }
}

fn scan(h: HANDLE) -> Result<Index, String> {
    let mut idx = Index::new();
    let mut med = MFT_ENUM_DATA_V0 { StartFileReferenceNumber: 0, LowUsn: 0, HighUsn: i64::MAX };
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_ENUM_USN_DATA,
                &med as *const _ as _,
                size_of::<MFT_ENUM_DATA_V0>() as u32,
                buf.as_mut_ptr() as _,
                buf.len() as u32,
                &mut n,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            let e = unsafe { GetLastError() };
            return if e == ERROR_HANDLE_EOF {
                idx.shrink();
                Ok(idx)
            } else { Err(format!("FSCTL_ENUM_USN_DATA failed (error {e})")) };
        }
        let b = &buf[..n as usize];
        med.StartFileReferenceNumber = u64::from_le_bytes(b[..8].try_into().unwrap());
        records(b, |frn, parent, _, _, name| {
            idx.insert(frn, parent, &name);
        });
    }
}

fn scan_sized(drive: char) -> Result<Index, String> {
    let recs = winrust_common::mft::scan(drive)?;
    let mut idx = Index::new();
    for (&id, rec) in &recs {
        idx.insert(u64::from(id), u64::from(rec.parent), &rec.name);
    }
    idx.sizes = sizes::Sizes::build(&recs, idx.ents.len());
    for (&id, rec) in &recs {
        if !rec.dir && let Some(parents) = &rec.extra_parents {
            let mut parents: Vec<_> = parents.iter().copied().filter(|&p| p != rec.parent && recs.get(&p).is_some_and(|r| r.dir)).collect();
            parents.sort_unstable();
            parents.dedup();
            if !parents.is_empty() { idx.links.0.insert(id,parents); }
        }
    }
    idx.add_alias_totals();
    idx.rebuild_link_locations();
    idx.rebuild_children();
    idx.shrink();
    Ok(idx)
}

fn journal(h: HANDLE) -> Result<USN_JOURNAL_DATA_V0, String> {
    let mut j: USN_JOURNAL_DATA_V0 = unsafe { std::mem::zeroed() };
    let mut n = 0u32;
    let query = |j: &mut USN_JOURNAL_DATA_V0, n: &mut u32| unsafe {
        DeviceIoControl(h, FSCTL_QUERY_USN_JOURNAL, ptr::null(), 0, j as *mut _ as _, size_of::<USN_JOURNAL_DATA_V0>() as u32, n, ptr::null_mut()) != 0
    };
    if query(&mut j, &mut n) {
        return Ok(j);
    }
    let err = unsafe { GetLastError() };
    if err != ERROR_JOURNAL_NOT_ACTIVE {
        return Err(format!("USN journal not available (error {err})"));
    }
    // A drive nobody asked for one yet (a games or data disk) has none and the search used to give up on it. Made with
    // Windows' own default size (32 MB, grown 8 MB at a time), as its indexer would; nothing else on the drive changes.
    let create = CREATE_USN_JOURNAL_DATA { MaximumSize: 32 << 20, AllocationDelta: 8 << 20 };
    let made = unsafe { DeviceIoControl(h, FSCTL_CREATE_USN_JOURNAL, &create as *const _ as _, size_of::<CREATE_USN_JOURNAL_DATA>() as u32, ptr::null_mut(), 0, &mut n, ptr::null_mut()) != 0 };
    if !made || !query(&mut j, &mut n) {
        return Err(format!("USN journal not available and could not be made (error {})", unsafe { GetLastError() }));
    }
    Ok(j)
}

/// The live index plus the journal position it is consistent with. Index and position change together
/// under one lock, so a snapshot taken under that lock can always be resumed from `usn`.
struct Shared {
    idx: Index,
    jid: u64,
    usn: i64,
    dirty: bool, // changed since the last snapshot
}

/// Applies journal changes to the shared index. Returns only when the journal can no longer be followed.
fn tail(drive: char, sh: &RwLock<Shared>) {
    let h = match open_volume(drive) {
        Ok(h) => h,
        Err(e) => return eprintln!("{e}"),
    };
    let mask = changes::REASONS;
    let mut buf = vec![0u8; 1 << 16];
    let (jid, mut usn) = {
        let g = sh.read().unwrap();
        (g.jid, g.usn)
    };
    loop {
        let rd = READ_USN_JOURNAL_DATA_V0 { StartUsn: usn, ReasonMask: mask, ReturnOnlyOnClose: 0, Timeout: 1, BytesToWaitFor: 1, UsnJournalID: jid };
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(h, FSCTL_READ_USN_JOURNAL, &rd as *const _ as _, size_of::<READ_USN_JOURNAL_DATA_V0>() as u32, buf.as_mut_ptr() as _, buf.len() as u32, &mut n, ptr::null_mut())
        };
        if ok == 0 {
            eprintln!("journal read failed (error {}); rebuilding the index", unsafe { GetLastError() });
            unsafe { CloseHandle(h) };
            return;
        }
        let b = &buf[..n as usize];
        let Some(next) = b.get(..8) else {
            unsafe { CloseHandle(h); }
            return;
        };
        usn = i64::from_le_bytes(next.try_into().unwrap());
        let mut updates = Vec::new();
        records(b, |frn, parent, reason, attrs, name| {
            if frn & REC_MASK < 24 || reason & (mask & !USN_REASON_CLOSE) == 0 { return; }
            let directory = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
            let (size, locations) = if directory { (None, None) } else {
                let topology = reason & (USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE |
                    USN_REASON_RENAME_NEW_NAME | USN_REASON_HARD_LINK_CHANGE) != 0;
                let confirm = reason & (USN_REASON_HARD_LINK_CHANGE | USN_REASON_FILE_DELETE) != 0;
                match changes::read_size(h, frn, topology, confirm) {
                    Ok(Some((size, locations))) => (Some(size),locations),
                    Ok(None) => (None,None),
                    // NTFS returns ERROR_INVALID_PARAMETER for a retired
                    // file reference; a DELETE record disambiguates the case.
                    Err(e) if reason & USN_REASON_FILE_DELETE != 0
                        && e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => (None,None),
                    Err(_) => return, // preserve last known value while file is inaccessible
                }
            };
            updates.push((frn, parent, reason, name, directory, size, locations));
        });
        let mut g = sh.write().unwrap();
        for (frn, parent, reason, name, directory, size, locations) in updates {
            g.idx.apply_change(frn, parent, &name, reason, directory, size, locations);
            g.dirty = true;
        }
        g.usn = usn;
    }
}

/// Keeps the index current for as long as the process lives: follow the journal, and when that is no
/// longer possible (journal wrapped past us, recreated, volume remounted) index from scratch and go on.
fn maintain(drive: char, sh: Arc<RwLock<Shared>>) {
    loop {
        tail(drive, &sh);
        thread::sleep(Duration::from_secs(10)); // never spin if the failure is persistent
        loop {
            match open_volume(drive).and_then(|h| {
                // cursor first, then scan: nothing is missed
                let r = journal(h).and_then(|j| scan_sized(drive).map(|idx| (idx, j)));
                unsafe { CloseHandle(h) };
                r
            }) {
                Ok((idx, j)) => {
                    *sh.write().unwrap() = Shared { idx, jid: j.UsnJournalID, usn: j.NextUsn, dirty: true };
                    eprintln!("index rebuilt");
                    break;
                }
                Err(e) => {
                    eprintln!("rebuild failed: {e}; retrying in 30s");
                    thread::sleep(Duration::from_secs(30));
                }
            }
        }
    }
}

/// Per-drive snapshot path. Under the account's own LOCALAPPDATA: for the SYSTEM service that is its private
/// profile, so other users cannot read a listing of every file name on the disk.
fn index_path(drive: char) -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("LOCALAPPDATA")?).join(scm::prefix()).join(format!("index-{drive}.bin")))
}

/// The saved index and the journal position to resume from, if it still fits this volume's journal.
fn load_saved(drive: char, j: &USN_JOURNAL_DATA_V0) -> Option<(Index, i64)> {
    let primary = index_path(drive)?;
    let mut choices: Vec<_> = [(false, primary.clone()), (true, primary.with_extension("alt.bin"))].into_iter()
        .filter_map(|(alt, path)| {
            let mut file = File::open(path).ok()?;
            let mut header = [0; 24];
            file.read_exact(&mut header).ok()?;
            if &header[..8] != MAGIC { return None; }
            let jid = u64::from_le_bytes(header[8..16].try_into().ok()?);
            let usn = i64::from_le_bytes(header[16..24].try_into().ok()?);
            changes::journal_covers(j, jid, usn).then_some((usn, alt, file))
        }).collect();
    choices.sort_unstable_by_key(|(usn, _, _)| std::cmp::Reverse(*usn));
    for (usn, alternative, mut file) in choices {
        let decoded = if let Ok(map) = snapshot_map::Snapshot::open(&file) {
            Index::decode(map.bytes(), Some((&file, alternative)))
        } else {
            use std::io::{Seek, SeekFrom};
            let mut bytes = Vec::new();
            file.seek(SeekFrom::Start(0)).ok().and_then(|_| file.read_to_end(&mut bytes).ok())
                .and_then(|_| Index::read_from(&bytes))
        };
        if let Some((idx, _, _)) = decoded { return Some((idx, usn)); }
    }
    None
}

/// Writes the snapshot (temp file + rename, so a crash never leaves a torn file) if anything changed.
fn save(drive: char, sh: &RwLock<Shared>) -> bool {
    static SAVER: Mutex<()> = Mutex::new(());
    let _single_writer = SAVER.lock().unwrap();
    let Some(mut path) = index_path(drive) else { return false };
    let g = sh.read().unwrap();
    if !g.dirty {
        return true;
    }
    if g.idx.sizes.mapped_slot() == Some(false) { path = path.with_extension("alt.bin"); }
    let tmp = path.with_extension("tmp");
    let r = fs::create_dir_all(path.parent().unwrap()).and_then(|_| {
        let mut w = BufWriter::new(File::create(&tmp)?);
        g.idx.write_to(&mut w, g.jid, g.usn)?;
        w.flush()?;
        fs::rename(&tmp, &path)
    });
    let position = (g.jid, g.usn);
    let newest = if r.is_ok() {
        let alt = g.idx.sizes.mapped_slot() == Some(false);
        let offset = 48 + g.idx.ents.len() * 12 + g.idx.arena.len() + 8;
        let count = g.idx.sizes.len();
        File::open(&path).ok().and_then(|f| snapshot_map::Snapshot::region(&f, offset, count * 24).ok())
            .and_then(|map| sizes::Sizes::from_mapping(Arc::new(map), 0, count, alt))
    } else { None };
    drop(g);
    match r {
        Ok(()) => {
            let mut g = sh.write().unwrap();
            if (g.jid, g.usn) == position {
                if let Some(newest) = newest { g.idx.sizes = newest; }
                g.dirty = false;
            }
            true
        },
        Err(e) => {
            eprintln!("cannot save index to {}: {e}", path.display());
            false
        },
    }
}

const SAVE_EVERY: Duration = Duration::from_secs(if option_env!("WINRUST_QA_PIPE_SUFFIX").is_some() { 2 } else { 600 });

fn full_path(idx: &Index, drive: char, mut rec: u32) -> String {
    let mut parts = Vec::new();
    // depth cap guards against cycles in a corrupt index
    while let Some((parent, name)) = idx.get(rec) {
        if parent == rec { break; } // the raw MFT root refers to itself
        parts.push(name);
        rec = parent;
        if parts.len() > 256 {
            break;
        }
    }
    parts.reverse();
    format!("{drive}:\\{}", parts.join("\\"))
}

/// Case-insensitive `name.contains(t)` for an already-lowercase `t`. Names are scanned millions of times
/// per query, so the ASCII case (nearly all names) must not allocate.
fn contains_ci(name: &str, t: &str) -> bool {
    if name.is_ascii() && t.is_ascii() {
        let (h, n) = (name.as_bytes(), t.as_bytes());
        if n.is_empty() {
            return true;
        }
        if n.len() > h.len() {
            return false;
        }
        // hand-rolled: the first-byte test rejects almost every position without a call
        'at: for i in 0..=h.len() - n.len() {
            if h[i].to_ascii_lowercase() != n[0] {
                continue;
            }
            for j in 1..n.len() {
                if h[i + j].to_ascii_lowercase() != n[j] {
                    continue 'at;
                }
            }
            return true;
        }
        false
    } else {
        name.to_lowercase().contains(t)
    }
}

/// Ranked paths (exact name, then name starts with first term, then the rest; shorter names first) and total hit count.
fn query(idx: &Index, drive: char, terms: &[String]) -> (Vec<String>, usize) {
    let (rows,total)=query_ranked(idx,drive,terms);
    (rows.into_iter().map(|(_,p)| p).collect(),total)
}

fn query_ranked(idx: &Index, drive: char, terms: &[String]) -> (Vec<(u32,String)>, usize) {
    let hits=idx.par_filter_map(|id,n| {
        if !terms.iter().all(|t|contains_ci(n,t)){return None;}
        rank_hit(id,n,terms)
    });
    rank_paths(idx,drive,hits)
}

fn rank_hit(rec:u32,n:&str,terms:&[String])->Option<(u8,u8,usize,u32)> {
    let first=terms.first()?;
    if n.is_ascii() {
        let bytes=n.as_bytes();
        let prefix=bytes.get(..first.len()).is_some_and(|x|x.eq_ignore_ascii_case(first.as_bytes()));
        let rank=if !prefix{2}else if n.len()==first.len(){0}else{1};
        let app=bytes.get(bytes.len().saturating_sub(4)..)
            .is_some_and(|x|x.eq_ignore_ascii_case(b".lnk")||x.eq_ignore_ascii_case(b".exe"));
        return Some((u8::from(!app),rank,n.len(),rec));
    }
    let n=n.to_lowercase();
    let rank=if n==*first {0}else if n.starts_with(first){1}else{2};
    Some((!(n.ends_with(".lnk")||n.ends_with(".exe")) as u8,rank,n.len(),rec))
}

type RankHit = (u8,u8,usize,u32);

fn trim_rank_candidates(hits:&mut Vec<RankHit>) {
    const CAND: usize = 1000;
    if hits.len() > CAND {
        hits.select_nth_unstable(CAND - 1);
        hits.truncate(CAND);
    }
}

fn rank_paths(idx:&Index,drive:char,mut hits:Vec<(u8,u8,usize,u32)>)->(Vec<(u32,String)>,usize) {
    let total = hits.len();
    trim_rank_candidates(&mut hits);
    // Order: Start Menu apps, other shortcuts (.lnk), .exe files, everything else; inside a tier by name match rank;
    // ties: OS component stores (WinSxS, WindowsApps) last, then shorter paths first.
    let mut paths: Vec<(u8, u8, u8, usize, String,u32)> = hits
        .into_iter()
        .map(|(_, rank, _, f)| {
            let p = full_path(idx, drive, f);
            let l = p.to_lowercase();
            let tier = if l.ends_with(".lnk") { if l.contains(START_MENU) { 0 } else { 1 } } else if l.ends_with(".exe") { 2 } else { 3 };
            let junk = JUNK.iter().any(|j| l.contains(j)) as u8;
            (tier, rank, junk, p.len(), p,f)
        })
        .collect();
    paths.sort_unstable();
    (paths.into_iter().take(SHOW).map(|t| (t.5,t.4)).collect(), total)
}

const START_MENU: &str = "\\start menu\\programs\\";

const JUNK: [&str; 2] = ["\\winsxs\\", "\\windowsapps\\"];

fn render(idx: &Index, drive: char, terms: &[String]) -> String {
    let (paths, total) = query(idx, drive, terms);
    let mut out = paths.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    if total > SHOW {
        out += &format!("... {} more\n", total - SHOW);
    }
    out
}

/// Pipe security: only SYSTEM, Administrators and `allow` (a user SID) get access. None = default (admins only).
fn pipe_security(allow: Option<&str>) -> Result<Option<SECURITY_ATTRIBUTES>, String> {
    let Some(sid) = allow else { return Ok(None) };
    let sddl: Vec<u16> = format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{sid})").encode_utf16().chain([0]).collect();
    let mut sd = ptr::null_mut();
    let ok = unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut sd, ptr::null_mut()) };
    if ok == 0 {
        return Err(format!("bad --allow SID (error {})", unsafe { GetLastError() }));
    }
    // sd is intentionally never freed: it lives as long as the pipe, i.e. the process
    Ok(Some(SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 }))
}

fn serve(drive: char, allow: Option<String>, ready: impl FnOnce(Arc<RwLock<Shared>>)) -> Result<(), String> {
    let sa = pipe_security(allow.as_deref())?;
    let h = open_volume(drive)?;
    let j = journal(h)?; // read the cursor BEFORE scanning so no change is missed
    let t = Instant::now();
    // A saved snapshot is only a head start: the journal replays everything that changed since it was written.
    let (idx, usn, how) = match load_saved(drive, &j) {
        Some((idx, usn)) => (idx, usn, "loaded"),
        None => (scan_sized(drive)?, j.NextUsn, "scanned"),
    };
    unsafe { CloseHandle(h) };
    eprintln!("{how} {} entries in {:?}, serving {}", idx.len(), t.elapsed(), pipe_name(drive));
    let idx = Arc::new(RwLock::new(Shared { idx, jid: j.UsnJournalID, usn, dirty: how == "scanned" }));

    let sh = idx.clone();
    thread::spawn(move || {
        if how == "loaded" {
            // The persisted totals and path lookup already answer requests.
            // Reconstruct the incremental hard-link map under a read lock so
            // warm service startup and named-pipe reads can run in parallel.
            let locations = sh.read().unwrap().idx.link_location_map();
            sh.write().unwrap().idx.links.set_locations(locations);
        }
        maintain(drive, sh);
    });
    let sh = idx.clone();
    thread::spawn(move || loop {
        save(drive, &sh);
        thread::sleep(SAVE_EVERY);
    });

    let name: Vec<u16> = pipe_name(drive).encode_utf16().chain([0]).collect();
    let pipe = unsafe {
        CreateNamedPipeW(name.as_ptr(), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 1 << 16, 1 << 16, 0, sa.as_ref().map_or(ptr::null(), |s| s as *const _))
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(format!("cannot create pipe (error {}); is a server already running?", unsafe { GetLastError() }));
    }
    ready(idx.clone());
    let mut search_cache=sizesearch::Matches::default();
    loop {
        let ok = unsafe { ConnectNamedPipe(pipe, ptr::null_mut()) };
        if ok != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED {
            // ManuallyDrop: the pipe handle is reused for the next client, so File must not close it
            let mut f = ManuallyDrop::new(unsafe { File::from_raw_handle(pipe as _) });
            let mut buf = [0u8; 4096];
            if let Ok(n) = f.read(&mut buf) {
                let request = String::from_utf8_lossy(&buf[..n]);
                let out = if request == "memstats" {
                    let index = idx.read().unwrap();
                    let i = &index.idx;
                    memory_stats(i)
                } else if let Some(path) = request.strip_prefix("dirsizes\t") {
                    idx.read().unwrap().idx.dir_sizes(drive, path)
                } else if let Some(query)=request.strip_prefix("search\t") {
                    sizesearch::render(&idx.read().unwrap().idx,drive,query,&mut search_cache)
                } else {
                    let terms = split_terms(&request);
                    if terms.is_empty() { String::new() } else { render(&idx.read().unwrap().idx, drive, &terms) }
                };
                if !out.is_empty() {
                    let _ = f.write_all(out.as_bytes());
                    let _ = f.sync_all(); // FlushFileBuffers: wait until the client has read the reply
                }
            }
        }
        unsafe { DisconnectNamedPipe(pipe) };
    }
}

/// rs --bench <term>: scan once, then time the query 5 times (separates query cost from pipe/process overhead).
fn bench(drive: char, args: &[String]) -> Result<(), String> {
    let terms = split_terms(&args.join(" "));
    if terms.is_empty() {
        return Err("usage: rs --bench <term>".into());
    }
    let idx = scan(open_volume(drive)?)?;
    for _ in 0..5 {
        let t = Instant::now();
        let (_, total) = query(&idx, drive, &terms);
        println!("query {:?} -> {total} hits in {:?}", terms, t.elapsed());
    }
    Ok(())
}

fn ps(script: &str) -> Result<String, String> {
    let o = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("cannot run powershell: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).into_owned())
    }
}

fn install_dir() -> PathBuf {
    PathBuf::from(env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into())).join(scm::prefix())
}

fn manage_services(action: &str, sid: &str, drives: &[char]) -> Result<(), String> {
    fn quote(s: &str) -> String { format!("'{}'", s.replace('\'', "''")) }
    let source = env::current_exe().map_err(|e| e.to_string())?;
    let list = drives.iter().map(char::to_string).collect::<Vec<_>>().join(",");
    let args = format!("$action={}; $sid={}; $drives={}; $prefix={}; $dir={}; $source={};\n",
        quote(action), quote(sid), quote(&list), quote(&scm::prefix()),
        quote(&install_dir().to_string_lossy()), quote(&source.to_string_lossy()));
    ps(&(args + include_str!("scm_install.ps1"))).map(|_| ())
}

/// Install one SCM service per fixed NTFS volume. Services run as SYSTEM;
/// the signed-in desktop user's SID is the only non-admin pipe grant.
fn install() -> Result<(), String> {
    let sid = match env::var(winrust_common::reg::SID_ENV).ok().filter(|s| winrust_common::reg::valid_sid(s)) {
        Some(sid) => sid,
        None => ps("whoami /user /fo csv /nh")?.trim().rsplit('"').nth(1).unwrap_or("").to_string(),
    };
    if !winrust_common::reg::valid_sid(&sid) { return Err("cannot determine desktop user SID".into()); }
    let drives = fixed_ntfs_drives();
    if drives.is_empty() { return Err("no fixed NTFS drives found".into()); }
    manage_services("install", &sid, &drives)?;
    println!("installed {} Windows services in {}", drives.len(), install_dir().display());
    Ok(())
}

fn uninstall() -> Result<(), String> {
    manage_services("uninstall", "", &[])?;
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
    let snapshots = system.join(r"System32\config\systemprofile\AppData\Local").join(scm::prefix());
    for d in 'A'..='Z' {
        for ext in ["bin", "tmp", "alt.bin", "alt.tmp"] {
            let _ = fs::remove_file(snapshots.join(format!("index-{d}.{ext}")));
        }
    }
    let _ = fs::remove_dir(snapshots);
    let dir = install_dir();
    for d in 'A'..='Z' { let _ = fs::remove_file(dir.join(format!("serve-{d}.log"))); }
    let _ = fs::remove_file(dir.join("rs.exe"));
    let _ = fs::remove_dir(&dir); // rs-launcher and unrelated files belong to their installer
    println!("uninstalled Windows services and legacy indexing tasks");
    Ok(())
}

fn split_terms(s: &str) -> Vec<String> {
    s.split_whitespace().map(|t| t.to_lowercase()).collect()
}

/// The boot task has no console, so stderr would go nowhere: when run from Program Files, send it to serve-<drive>.log there
/// (admin-only writable, unlike ProgramData where a user could plant a link for SYSTEM to follow). Restarted at 1 MB.
fn serve_log(drive: char) {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};
    if !env::current_exe().is_ok_and(|e| e.starts_with(install_dir())) {
        return;
    }
    let p = install_dir().join(format!("serve-{drive}.log"));
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::remove_file(&p);
    }
    let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) else { return };
    unsafe { SetStdHandle(STD_ERROR_HANDLE, f.into_raw_handle() as _) };
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    eprintln!("[{t}] serve {drive}: start"); // unix seconds, like the launcher's install.log
}

fn memory_stats(i: &Index) -> String {
    let (parents, parent_capacity, child_capacity) = i.children.capacities();
    let (link_capacity, link_parent_capacity, location_capacity, location_child_capacity) = i.links.capacities();
    format!("MEMSTATS1\tlive={}\tslot_bytes={}\tsize_bytes={}\tsize_mapped_bytes={}\tsize_overlay_capacity={}\tname_bytes={}\tchild_parents={}\tchild_parent_capacity={}\tchild_id_capacity={}\tlink_capacity={}\tlink_parent_id_capacity={}\tlocation_capacity={}\tlocation_id_capacity={}\nEND\n",
        i.live, i.ents.capacity() * size_of::<Ent>(), i.sizes.capacity_bytes(), i.sizes.mapped_bytes(), i.sizes.overlay_capacity(), i.arena.capacity(),
        parents, parent_capacity, child_capacity, link_capacity, link_parent_capacity, location_capacity, location_child_capacity)
}

fn inspect_snapshot(args: &[String]) -> Result<(), String> {
    let file = args.first().ok_or("usage: rs --inspect-snapshot <path> [--buffered]")?;
    let start = Instant::now();
    let decoded = if args.get(1).is_some_and(|mode| mode == "--buffered") {
        Index::read_from(&fs::read(file).map_err(|e| e.to_string())?)
    } else {
        let file = File::open(file).map_err(|e| e.to_string())?;
        let mapped = Arc::new(snapshot_map::Snapshot::open(&file).map_err(|e| e.to_string())?);
        Index::decode(mapped.bytes(), Some((&file, false)))
    };
    let (mut index, _, _) = decoded.ok_or("invalid index snapshot")?;
    println!("Load elapsed {:.2?}", start.elapsed());
    print!("{}", memory_stats(&index));
    if args.iter().any(|arg| arg == "--with-link-locations") {
        let start = Instant::now();
        index.rebuild_link_locations();
        println!("After rebuilding hard-link locations ({:.2?})", start.elapsed());
        print!("{}", memory_stats(&index));
    }
    if let Ok(ms) = env::var("RS_INSPECT_HOLD_MS").unwrap_or_default().parse::<u64>() {
        thread::sleep(Duration::from_millis(ms.min(5000)));
    }
    Ok(())
}

fn main() {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let (mut drive, mut explicit) = ('C', None);
    if args.first().map(|a| a == "-d").unwrap_or(false) && args.len() >= 2 {
        drive = args[1].chars().next().unwrap_or('C').to_ascii_uppercase();
        explicit = Some(drive);
        args.drain(..2);
    }
    let cmd = args.first().map(String::as_str);
    if cmd == Some("--serve") {
        serve_log(drive);
    }
    if matches!(cmd, Some("--serve" | "--service" | "--install" | "--uninstall" | "--bench" | "--inspect-snapshot")) {
        let allow = args.iter().position(|a| a == "--allow").and_then(|i| args.get(i + 1)).cloned();
        let r = match cmd {
            Some("--serve") => serve(drive, allow, |_| {}),
            Some("--service") => scm::run(drive, allow),
            Some("--install") => install(),
            Some("--bench") => bench(drive, &args[1..]),
            Some("--inspect-snapshot") => inspect_snapshot(&args[1..]),
            _ => uninstall(),
        };
        if let Err(e) = r {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    let q = args.join(" ");
    let terms = split_terms(&q);
    if terms.is_empty() {
        eprintln!("usage: rs [-d X] <term>...   |   rs [-d X] --serve");
        std::process::exit(2);
    }

    // Ask every drive's service; a missing pipe only means that drive has none.
    let mut answered = false;
    for d in explicit.map_or_else(drive_letters, |d| vec![d]) {
        match ask(d, &q) {
            Some(Ok(out)) => {
                answered = true;
                print!("{out}");
            }
            Some(Err(e)) => {
                eprintln!("cannot reach the {d}: service: {e}");
                std::process::exit(1);
            }
            None => {}
        }
    }
    if answered {
        return;
    }
    // No service anywhere: scan the volume(s) ourselves (needs an admin shell).
    for d in explicit.map_or_else(fixed_ntfs_drives, |d| vec![d]) {
        let t = Instant::now();
        let idx = open_volume(d).and_then(scan).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1);
        });
        eprintln!("no server running; indexed {} entries on {d}: in {:?}", idx.len(), t.elapsed());
        print!("{}", render(&idx, d, &terms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Index {
        let mut idx = Index::new();
        idx.insert(5, 0, "Users"); // parent 0 is not in the index = volume root
        idx.insert(6, 5, "Docs");
        idx.insert(7, 6, "Report Final.TXT");
        idx.insert(8, 6, "report");
        idx.insert(10, 0, "WinSxS");
        idx.insert(11, 10, "hosts");
        idx.insert(12, 6, "hosts"); // longer path than the WinSxS one, but must still win
        idx
    }

    #[test]
    fn frn_sequence_bits_are_ignored_and_delete_rename_work() {
        let mut idx = sample();
        idx.insert((3 << 48) | 13, (9 << 48) | 6, "new.txt"); // real FRNs carry a sequence number up top
        assert_eq!(full_path(&idx, 'C', 13), "C:\\Users\\Docs\\new.txt");
        idx.insert(13, 6, "renamed.txt");
        idx.remove((3 << 48) | 7);
        assert_eq!(full_path(&idx, 'C', 13), "C:\\Users\\Docs\\renamed.txt");
        assert_eq!(query(&idx, 'C', &["report".into()]).1, 1); // "Report Final.TXT" is gone
        assert_eq!(idx.len(), 7);
    }

    fn snapshot(idx: &Index) -> Vec<u8> {
        let mut b = Vec::new();
        idx.write_to(&mut b, 42, 1000).unwrap();
        b
    }

    #[test]
    fn snapshot_roundtrips_including_garbage_and_deletes() {
        let mut idx = sample();
        idx.insert(13, 6, "old name");
        idx.insert(13, 6, "new name"); // leaves garbage in the arena
        idx.remove(7);
        let (back, jid, usn) = Index::read_from(&snapshot(&idx)).unwrap();
        assert_eq!((jid, usn, back.len(), back.garbage), (42, 1000, idx.len(), idx.garbage));
        assert_eq!(full_path(&back, 'C', 13), "C:\\Users\\Docs\\new name");
        assert_eq!(query(&back, 'C', &["report".into()]).1, 1); // record 7 stays deleted
    }

    #[test]
    fn corrupt_snapshots_are_rejected_not_trusted() {
        let good = snapshot(&sample());
        assert!(Index::read_from(&good).is_some());
        assert!(Index::read_from(&good[..good.len() - 1]).is_none(), "truncated");
        assert!(Index::read_from(&[good.clone(), vec![0]].concat()).is_none(), "trailing bytes");
        let mut bad_magic = good.clone();
        bad_magic[0] ^= 0xff;
        assert!(Index::read_from(&bad_magic).is_none(), "magic");
        let mut bad_utf8 = good.clone();
        bad_utf8[48 + sample().ents.len() * 12 + sample().arena.len() - 1] = 0xff; // last byte of the arena: not valid UTF-8 (read back unchecked otherwise)
        assert!(Index::read_from(&bad_utf8).is_none(), "utf-8");
        let mut old = good.clone();
        old[..8].copy_from_slice(b"RSIDX001");
        assert!(Index::read_from(&old).is_none());
        let mut bad_count = good.clone();
        bad_count[8 + 4 * 8] ^= 1; // the `live` counter no longer matches the slots
        assert!(Index::read_from(&bad_count).is_none(), "live count");
        assert!(Index::read_from(&[]).is_none());
    }

    #[test]
    fn start_menu_shortcuts_come_first() {
        let mut idx = sample();
        idx.insert(30, 0, "ProgramData");
        idx.insert(31, 30, "Start Menu");
        idx.insert(32, 31, "Programs");
        idx.insert(33, 32, "My Editor.lnk");
        idx.insert(34, 6, "editor"); // exact name match, but not an app shortcut
        idx.insert(35, 6, "My Editor.lnk"); // .lnk outside the Start Menu (e.g. Recent): second tier, after the apps
        let (p, _) = query(&idx, 'C', &["editor".into()]);
        assert_eq!(p[0], "C:\\ProgramData\\Start Menu\\Programs\\My Editor.lnk");
        assert!(p[1].ends_with("My Editor.lnk") && !p[1].contains("Start Menu"), "other shortcuts come right after the apps");
        assert_eq!(p[2], "C:\\Users\\Docs\\editor");
    }

    #[test]
    fn contains_ci_handles_ascii_and_unicode() {
        assert!(contains_ci("Report Final.TXT", "final"));
        assert!(!contains_ci("abc", "abcd"));
        assert!(contains_ci("ÄPFEL.txt", "äpfel")); // non-ASCII falls back to to_lowercase
        assert!(contains_ci("anything", ""));
    }

    // cargo test --release -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_query_over_1_5m_names() {
        let mut idx = Index::new();
        for i in 1..1_500_000u64 {
            idx.insert(i, 5, &format!("Some_File_Name_{i}.dat"));
        }
        let t = std::time::Instant::now();
        let (_, total) = query(&idx, 'C', &["name_77".into()]);
        eprintln!("query over {} names: {:?}, {total} hits", idx.len(), t.elapsed());
    }

    #[test]
    #[ignore]
    fn bench_snapshot_of_1_5m_names() {
        let mut idx = Index::new();
        for i in 1..1_500_000u64 {
            idx.insert(i, 5, &format!("Some_File_Name_{i}.dat"));
        }
        let (t, b) = (Instant::now(), snapshot(&idx));
        let w = t.elapsed();
        let t = Instant::now();
        assert!(Index::read_from(&b).is_some());
        eprintln!("snapshot {} MB: write {w:?}, load+validate {:?}", b.len() >> 20, t.elapsed());
    }

    #[test]
    fn compaction_keeps_live_names() {
        let mut idx = sample();
        let big = "x".repeat(1000);
        for _ in 0..9000 {
            idx.insert(20, 6, &big); // each rewrite orphans 1000 bytes -> triggers compact() past 8 MB
        }
        assert!(idx.arena.len() < 4 << 20, "arena was not compacted: {}", idx.arena.len());
        assert_eq!(idx.get(20).unwrap().1, big);
        assert_eq!(full_path(&idx, 'C', 12), "C:\\Users\\Docs\\hosts");
    }

    #[test]
    fn os_component_stores_rank_last_within_a_tie() {
        let (p, total) = query(&sample(), 'C', &["hosts".into()]);
        assert_eq!(total, 2);
        assert_eq!(p, vec!["C:\\Users\\Docs\\hosts", "C:\\WinSxS\\hosts"]);
    }

    #[test]
    fn exe_files_rank_first() {
        let mut idx = sample();
        idx.insert(20, 6, "tool.txt");
        idx.insert(21, 0, "tooling.exe"); // longer name and path than tool.txt, must still be first
        let (p, _) = query(&idx, 'C', &["tool".into()]);
        assert_eq!(p[0], "C:\\tooling.exe");
    }

    #[test]
    fn resolves_paths() {
        assert_eq!(full_path(&sample(), 'C', 7), "C:\\Users\\Docs\\Report Final.TXT");
    }

    #[test]
    fn ranks_exact_then_prefix_and_requires_all_terms() {
        let idx = sample();
        let (p, total) = query(&idx, 'C', &["report".into()]);
        assert_eq!(total, 2);
        assert_eq!(p[0], "C:\\Users\\Docs\\report");
        assert_eq!(p[1], "C:\\Users\\Docs\\Report Final.TXT");
        assert_eq!(query(&idx, 'C', &["report".into(), "txt".into()]).1, 1);
        assert_eq!(query(&idx, 'C', &["nope".into()]).1, 0);
    }
}
