//! Client of the rust-search service (rs.exe --serve): one named pipe per indexed drive. Shared by rs, rs-launcher and topbar,
//! so asking for files never needs a new process.
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
};
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

pub fn pipe_name(d: char) -> String {
    match option_env!("WINRUST_QA_PIPE_SUFFIX") {
        Some(suffix) => format!("\\\\.\\pipe\\rs-search-{d}-{suffix}"),
        None => format!("\\\\.\\pipe\\rs-search-{d}"),
    }
}

/// Letters of all mounted drives. Cheap: no volume is touched, so sleeping disks stay asleep.
pub fn drive_letters() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i as u8) as char).collect()
}

/// Asks drive `d`'s service. None = no service for that drive (pipe missing).
pub fn ask(d: char, q: &str) -> Option<io::Result<String>> {
    let mut p = match OpenOptions::new().read(true).write(true).open(pipe_name(d)) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Err(e)),
    };
    Some((|| {
        p.write_all(q.as_bytes())?;
        let (mut out, mut chunk) = (Vec::new(), [0u8; 1 << 16]);
        loop {
            match p.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&chunk[..n]),
                // the server ends its reply by hanging up: BROKEN_PIPE (109) / NOT_CONNECTED (233) is EOF
                Err(e) if matches!(e.raw_os_error(), Some(109 | 233)) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    })())
}

/// Result paths from every drive's service (the "... N more" line dropped). Empty when no service runs.
pub fn ask_all(q: &str) -> Vec<String> {
    drive_letters()
        .into_iter()
        .filter_map(|d| ask(d, q)?.ok())
        .flat_map(|s| s.lines().filter(|l| !l.is_empty() && !l.starts_with("... ")).map(String::from).collect::<Vec<_>>())
        .collect()
}

/// One request for the direct subdirectories of a fixed local NTFS folder.
/// The result stays off the UI thread; only read bytes already in the pipe.
pub fn dir_sizes(d: char, path: &str) -> Option<std::collections::HashMap<String, [u64; 3]>> {
    if path.len() > 4000 || path.contains(['\t', '\r', '\n']) { return None; }
    let data=exchange(d,&format!("dirsizes\t{path}"),70)?;
    parse_dir_sizes(&data)
}

fn exchange(d:char, query:&str, timeout_ms:u64)->Option<Vec<u8>> {
    use std::{os::windows::io::AsRawHandle, ptr, thread, time::{Duration, Instant}};
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let name = pipe_name(d);
    let mut pipe = loop {
        match OpenOptions::new().read(true).write(true).open(&name) {
            Ok(pipe) => break pipe,
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => thread::sleep(Duration::from_millis(1)),
            _ => return None,
        }
    };
    pipe.write_all(query.as_bytes()).ok()?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 16 << 10];
    while Instant::now() < deadline {
        let mut available = 0;
        if unsafe { PeekNamedPipe(pipe.as_raw_handle().cast(), ptr::null_mut(), 0,
            ptr::null_mut(), &mut available, ptr::null_mut()) } == 0 { break; }
        if available == 0 { thread::sleep(Duration::from_millis(1)); continue; }
        let capacity = chunk.len().min(available as usize);
        match pipe.read(&mut chunk[..capacity]) {
            Ok(0) => break,
            Ok(n) => {
                data.extend_from_slice(&chunk[..n]);
                if data.ends_with(b"\nEND\n") { break; }
                if data.len() > 8 << 20 { return None; }
            }
            _ => break,
        }
    }
    data.ends_with(b"\nEND\n").then_some(data)
}

fn parse_dir_sizes(data:&[u8])->Option<std::collections::HashMap<String,[u64;3]>> {
    let body = std::str::from_utf8(data).ok()?.strip_prefix("DIRSIZES1\n")?.strip_suffix("END\n")?;
    body.lines().map(|row| {
        let mut fields = row.split('\t');
        let name = fields.next()?.to_owned();
        let sizes = [fields.next()?.parse().ok()?, fields.next()?.parse().ok()?, fields.next()?.parse().ok()?];
        (fields.next().is_none()).then_some((name, sizes))
    }).collect()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SearchOrder { #[default] Rank, SizeAsc, SizeDesc }

impl SearchOrder {
    fn key(self) -> &'static str {
        match self { Self::Rank => "rank", Self::SizeAsc => "asc", Self::SizeDesc => "desc" }
    }
}

#[derive(Clone, Debug)]
pub struct SearchHit { pub path:String, pub directory:bool, pub bytes:u64 }

#[derive(Default)]
pub struct SearchPage { pub hits:Vec<SearchHit>, pub total:usize, pub indexed:usize }

pub fn search_drive(drive:char, query:&str, order:SearchOrder) -> Option<SearchPage> {
    if query.len()>2000 || query.contains(['\t','\r','\n']) { return None; }
    let bytes=exchange(drive,&format!("search\t{}\t{query}",order.key()),70)?;
    let mut lines=std::str::from_utf8(&bytes).ok()?.lines();
    let indexed=lines.next()?.strip_prefix("SEARCH1\t")?.parse().ok()?;
    let mut page=SearchPage {indexed,..Default::default()};
    for line in lines.by_ref() {
        if let Some(total)=line.strip_prefix("TOTAL\t") {
            page.total=total.parse().ok()?;
            break;
        }
        if line=="END" && query.trim().is_empty(){return Some(page);}
        let mut f=line.splitn(3,'\t');
        let directory=match f.next()? {"0"=>false,"1"=>true,_=>return None};
        let bytes=f.next()?.parse().ok()?;
        page.hits.push(SearchHit {path:f.next()?.to_owned(),directory,bytes});
    }
    (lines.next()==Some("END")).then_some(page)
}

pub fn search_all(query:&str, order:SearchOrder) -> Option<SearchPage> {
    let pages=std::thread::scope(|scope| {
        let jobs:Vec<_>=drive_letters().into_iter()
            .map(|d| scope.spawn(move || search_drive(d,query,order))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok().flatten()).collect::<Vec<_>>()
    });
    if pages.is_empty(){return None;}
    let mut merged=SearchPage::default();
    for page in pages {
        merged.hits.extend(page.hits);
        merged.total+=page.total;
        merged.indexed+=page.indexed;
    }
    match order {
        SearchOrder::Rank=>{},
        SearchOrder::SizeAsc=>merged.hits.sort_by(|a,b| a.bytes.cmp(&b.bytes).then(a.path.cmp(&b.path))),
        SearchOrder::SizeDesc=>merged.hits.sort_by(|a,b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path))),
    }
    merged.hits.truncate(100);
    Some(merged)
}
