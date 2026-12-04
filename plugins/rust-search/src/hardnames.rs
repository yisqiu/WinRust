use super::*;

pub(super) type Location = (u32, String);

pub(super) fn names(h:HANDLE, many:bool) -> Option<Vec<Location>> {
    let mut path = vec![0u16; 32768];
    let n = unsafe { GetFinalPathNameByHandleW(h,path.as_mut_ptr(),path.len() as u32,FILE_NAME_OPENED) } as usize;
    if n == 0 || n >= path.len() { return None; }
    let full = String::from_utf16(&path[..n]).ok()?;
    let first = location(&full)?;
    if !many { return Some(vec![first]); }
    let drive = full.get(..6)?; // \\?\C:
    let mut found = vec![0u16; 32768];
    let mut len = found.len() as u32;
    let f = unsafe { FindFirstFileNameW(path.as_ptr(),0,&mut len,found.as_mut_ptr()) };
    if f == INVALID_HANDLE_VALUE { return None; }
    let mut out = vec![first];
    let mut ok = true;
    loop {
        let n = found.iter().position(|&c| c==0).unwrap_or(found.len());
        if let Ok(name) = String::from_utf16(&found[..n]) {
            if let Some(p) = location(&format!("{drive}{name}")) { out.push(p); }
            else { ok = false; }
        } else { ok = false; }
        len = found.len() as u32;
        if unsafe { FindNextFileNameW(f,&mut len,found.as_mut_ptr()) } == 0 {
            ok &= unsafe { GetLastError() } == ERROR_HANDLE_EOF;
            break;
        }
    }
    unsafe { FindClose(f); }
    if !ok { return None; }
    Some(out)
}

fn location(full: &str) -> Option<Location> {
    let p = std::path::Path::new(full);
    let name = p.file_name()?.to_str()?.to_owned();
    let parent: Vec<_> = p.parent()?.to_str()?.encode_utf16().chain([0]).collect();
    let h = unsafe { CreateFileW(parent.as_ptr(),FILE_READ_ATTRIBUTES,FILE_SHARE_READ|FILE_SHARE_WRITE|FILE_SHARE_DELETE,
        ptr::null(),OPEN_EXISTING,FILE_FLAG_BACKUP_SEMANTICS|FILE_FLAG_OPEN_REPARSE_POINT,ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE { return None; }
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    let ok = unsafe { GetFileInformationByHandle(h,&mut i) };
    unsafe { CloseHandle(h); }
    (ok != 0).then_some((i.nFileIndexLow,name))
}
