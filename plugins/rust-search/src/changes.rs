use super::*;

pub(super) const REASONS: u32 = USN_REASON_DATA_EXTEND | USN_REASON_DATA_TRUNCATION
    | USN_REASON_DATA_OVERWRITE | USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_NEW_NAME | USN_REASON_HARD_LINK_CHANGE | USN_REASON_COMPRESSION_CHANGE
    | USN_REASON_CLOSE;

pub(super) fn journal_covers(j: &USN_JOURNAL_DATA_V0, id: u64, usn: i64) -> bool {
    id == j.UsnJournalID && (j.FirstUsn.max(j.LowestValidUsn)..=j.NextUsn).contains(&usn)
}

type Observed = ((u64,u64), Option<Vec<hardnames::Location>>);

pub(super) fn read_size(volume: HANDLE, frn: u64, topology:bool, confirm:bool) -> io::Result<Option<Observed>> {
    let id = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: frn as i64 },
    };
    let h = unsafe {
        OpenFileById(volume, &id, FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                     ptr::null(), FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
    };
    if h == INVALID_HANDLE_VALUE {
        let e = io::Error::last_os_error();
        return match e.raw_os_error().map(|c| c as u32) {
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DELETE_PENDING) => Ok(None),
            _ => Err(e),
        };
    }
    let answer = (|| {
        fn info<T: Default>(h: HANDLE, class: FILE_INFO_BY_HANDLE_CLASS) -> io::Result<T> {
            let mut value = T::default();
            let ok = unsafe { GetFileInformationByHandleEx(h, class, (&mut value as *mut T).cast(), size_of::<T>() as u32) };
            if ok == 0 { return Err(io::Error::last_os_error()); }
            Ok(value)
        }
        let st: FILE_STANDARD_INFO = info(h, FileStandardInfo)?;
        if st.DeletePending { return Ok(None); }
        let attrs: FILE_ATTRIBUTE_TAG_INFO = info(h, FileAttributeTagInfo)?;
        let alloc = if attrs.FileAttributes & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE) != 0 {
            info::<FILE_COMPRESSION_INFO>(h, FileCompressionInfo)?.CompressedFileSize.max(0) as u64
        } else {
            st.AllocationSize.max(0) as u64
        };
        let paths = if topology && (st.NumberOfLinks > 1 || confirm) { hardnames::names(h,st.NumberOfLinks > 1) } else { None };
        Ok(Some(((st.EndOfFile.max(0) as u64, alloc),paths)))
    })();
    unsafe { CloseHandle(h); }
    answer
}

impl Index {
    pub(super) fn shift_ancestors(&mut self, child: u32, mut parent: u32, usage: [u64; 3], added: bool) {
        use winrust_common::mft::ROOT;
        for _ in 0..256 {
            if parent == child { break; }
            let Some((next, _)) = self.get(parent) else { break; };
            if !self.sizes.adjust(parent, usage, added) { break; }
            if parent == ROOT || next == parent { break; }
            parent = next;
        }
    }

    #[cfg(test)]
    pub(super) fn entry_change(&mut self, frn: u64, parent: u64, name: &str, reason: u32, directory: bool, size: Option<(u64,u64)>) {
        self.apply_change(frn,parent,name,reason,directory,size,None);
    }

    pub(super) fn apply_change(&mut self, frn: u64, parent: u64, name: &str, reason: u32, directory: bool,
        size: Option<(u64,u64)>, locations: Option<Vec<hardnames::Location>>) {
        let id = (frn & REC_MASK) as u32;
        if id < 24 || id as usize >= MAX_REC { return; }
        let old = self.get(id).map(|(p, _)| p);
        if reason & USN_REASON_FILE_DELETE != 0 && size.is_none() {
            if let Some(p) = old {
                let usage = self.sizes.usage(id);
                self.adjust_linked_file(id,p,usage,false);
                self.links.0.remove(&id);
                self.children.remove(p,id);
                self.sizes.clear(id);
                self.remove(frn);
            }
            return;
        }
        if size.is_none() && !directory { return; }
        if reason & USN_REASON_FILE_DELETE != 0 && locations.is_none() { return; }
        let moved = reason & USN_REASON_RENAME_NEW_NAME != 0;
        let updated_parent = if moved || old.is_none() { (parent & REC_MASK) as u32 } else { old.unwrap() };
        let (updated_parent, name) = if let Some(paths) = &locations {
            if let Some((p,n)) = paths.iter().find(|(p,n)| *p==updated_parent && n==name)
                .or_else(|| paths.iter().find(|(p,n)| self.get(id).is_some_and(|(prev, prev_name)| prev==*p && prev_name==n)))
                .or_else(|| paths.first()) { (*p,n.as_str()) } else { (updated_parent,name) }
        } else { (updated_parent,name) };
        let before = self.sizes.usage(id);
        if let Some(p) = old {
            self.adjust_linked_file(id,p,before,false);
        }
        if old.is_none() || moved || locations.is_some() && self.get(id) != Some((updated_parent,name)) {
            self.insert(frn,u64::from(updated_parent),name);
        }
        if let Some(paths) = locations {
            let mut extra: Vec<_> = paths.into_iter().map(|(p,_)| p).filter(|&p| p != updated_parent).collect();
            extra.sort_unstable();
            extra.dedup();
            if extra.is_empty() { self.links.0.remove(&id); } else { self.links.0.insert(id,extra); }
        }
        if !directory {
            let (logical, disk) = size.unwrap();
            self.sizes.set_file(id, logical, disk);
        } else if old.is_none() {
            self.sizes.set_directory(id);
        }
        if directory {
            if let Some(p) = old { self.children.remove(p,id); }
            self.children.insert(updated_parent,id);
        }
        let after = self.sizes.usage(id);
        self.adjust_linked_file(id,updated_parent,after,true);
        if directory && let Some(p) = old {
            self.transfer_link_corrections(id,p,updated_parent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_journal_id_and_wrapped_cursor_are_rejected() {
        let j = USN_JOURNAL_DATA_V0 {
            UsnJournalID: 7, FirstUsn: 100, LowestValidUsn: 128, NextUsn: 256,
            ..Default::default()
        };
        assert!(journal_covers(&j, 7, 128));
        assert!(journal_covers(&j, 7, 256));
        assert!(!journal_covers(&j, 7, 127));
        assert!(!journal_covers(&j, 7, 257));
        assert!(!journal_covers(&j, 8, 128));
    }

    #[test]
    fn create_resize_move_and_remove_incrementally() {
        let mut idx=Index::new();
        idx.insert(5,5,".");
        idx.sizes.set_directory(5);
        idx.entry_change(24,5,"a",USN_REASON_FILE_CREATE,true,None);
        idx.entry_change(25,5,"b",USN_REASON_FILE_CREATE,true,None);
        idx.entry_change(26,24,"deep",USN_REASON_FILE_CREATE,true,None);
        idx.entry_change(27,26,"file",USN_REASON_FILE_CREATE,false,Some((100,128)));
        assert_eq!(idx.sizes.usage(5),[100,128,1]);
        idx.entry_change(27,26,"file",USN_REASON_DATA_TRUNCATION,false,Some((10,16)));
        assert_eq!(idx.sizes.usage(24),[10,16,1]);
        idx.entry_change(26,25,"deep",USN_REASON_RENAME_NEW_NAME,true,None);
        assert_eq!(idx.sizes.usage(24),[0,0,0]);
        assert_eq!(idx.sizes.usage(25),[10,16,1]);
        assert_eq!(idx.sizes.usage(5),[10,16,1]);
        idx.entry_change(27,26,"file",USN_REASON_FILE_DELETE,false,None);
        for id in [5,24,25,26,27] { assert_eq!(idx.sizes.usage(id),[0,0,0]); }
    }
}
