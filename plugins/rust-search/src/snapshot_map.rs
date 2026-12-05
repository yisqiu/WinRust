use std::{fs::File, io, os::windows::io::AsRawHandle, ptr, slice};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Memory::{CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READONLY, UnmapViewOfFile},
};

/// Borrow the immutable checkpoint during load, without a second large private heap buffer.
pub(super) struct Snapshot { view: MEMORY_MAPPED_VIEW_ADDRESS, len: usize, skip: usize }

// A read-only view of an immutable checkpoint. The service never overwrites a mapped checkpoint.
unsafe impl Send for Snapshot {}
unsafe impl Sync for Snapshot {}

impl Snapshot {
    pub(super) fn open(file: &File) -> io::Result<Self> {
        let len = usize::try_from(file.metadata()?.len()).ok().filter(|&n| n != 0 && n <= isize::MAX as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid snapshot length"))?;
        Self::region(file, 0, len)
    }

    pub(super) fn region(file: &File, offset: usize, len: usize) -> io::Result<Self> {
        use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "empty snapshot view"));
        }
        unsafe {
            let mut info: SYSTEM_INFO = std::mem::zeroed();
            GetSystemInfo(&mut info);
            let skip = offset % info.dwAllocationGranularity as usize;
            let start = (offset - skip) as u64;
            let view_len = len.checked_add(skip).filter(|&n| n <= isize::MAX as usize)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid snapshot view"))?;
            let mapping = CreateFileMappingW(file.as_raw_handle(), ptr::null(), PAGE_READONLY, 0, 0, ptr::null());
            if mapping.is_null() { return Err(io::Error::last_os_error()); }
            let view = MapViewOfFile(mapping, FILE_MAP_READ, (start >> 32) as u32, start as u32, view_len);
            let error = io::Error::last_os_error();
            CloseHandle(mapping);
            if view.Value.is_null() { return Err(error); }
            Ok(Self { view, len, skip })
        }
    }
    pub(super) fn bytes(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.view.Value.cast::<u8>().add(self.skip), self.len) }
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) { unsafe { UnmapViewOfFile(self.view); } }
}
