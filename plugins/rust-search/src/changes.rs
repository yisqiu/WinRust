use super::*;

pub(super) const REASONS: u32 = USN_REASON_DATA_EXTEND | USN_REASON_DATA_TRUNCATION
    | USN_REASON_DATA_OVERWRITE | USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_NEW_NAME | USN_REASON_HARD_LINK_CHANGE | USN_REASON_COMPRESSION_CHANGE
    | USN_REASON_CLOSE;

pub(super) fn journal_covers(j: &USN_JOURNAL_DATA_V0, id: u64, usn: i64) -> bool {
    id == j.UsnJournalID && (j.FirstUsn.max(j.LowestValidUsn)..=j.NextUsn).contains(&usn)
}

pub(super) fn read_size(volume: HANDLE, frn: u64) -> io::Result<Option<(u64, u64)>> {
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
        Ok(Some((st.EndOfFile.max(0) as u64, alloc)))
    })();
    unsafe { CloseHandle(h); }
    answer
}

impl Index {
    fn shift_ancestors(&mut self, child: u32, mut parent: u32, usage: [u64; 3], added: bool) {
        use winrust_common::mft::ROOT;
        for _ in 0..256 {
            if parent == child { break; }
            let Some((next, _)) = self.get(parent) else { break; };
            if !self.sizes.adjust(parent, usage, added) { break; }
            if parent == ROOT || next == parent { break; }
            parent = next;
        }
    }

    pub(super) fn entry_change(&mut self, frn: u64, parent: u64, name: &str, reason: u32, directory: bool, size: Option<(u64,u64)>) {
        let id = (frn & REC_MASK) as u32;
        if id < 24 || id as usize >= MAX_REC { return; }
        let old = self.get(id).map(|(p, _)| p);
        if reason & USN_REASON_FILE_DELETE != 0 && size.is_none() {
            if let Some(p) = old {
                let usage = self.sizes.usage(id);
                self.shift_ancestors(id,p,usage,false);
                self.sizes.clear(id);
                self.remove(frn);
            }
            return;
        }
        if size.is_none() && !directory { return; }
        if reason & USN_REASON_FILE_DELETE != 0 { return; } // a hard link survives
        let moved = reason & USN_REASON_RENAME_NEW_NAME != 0;
        let updated_parent = if moved || old.is_none() { (parent & REC_MASK) as u32 } else { old.unwrap() };
        let before = self.sizes.usage(id);
        if let Some(p) = old {
            self.shift_ancestors(id,p,before,false);
        }
        if old.is_none() || moved {
            self.insert(frn,u64::from(updated_parent),name);
        }
        if !directory {
            let (logical, disk) = size.unwrap();
            self.sizes.set_file(id, logical, disk);
        } else if old.is_none() {
            self.sizes.set_directory(id);
        }
        let after = self.sizes.usage(id);
        self.shift_ancestors(id,updated_parent,after,true);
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
