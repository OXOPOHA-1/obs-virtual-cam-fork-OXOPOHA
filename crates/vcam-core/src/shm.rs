//! Thin RAII wrapper over a named, pagefile-backed file mapping.

use std::ffi::c_void;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, FILE_MAP_ALL_ACCESS, FILE_MAP_READ,
    MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};

/// Why a mapping could not be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateError {
    /// A mapping with this name already exists: another writer owns the device.
    InUse,
    /// The requested geometry does not make sense.
    InvalidSize,
    /// The operating system refused; the payload is the Win32 error code.
    Os(u32),
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CreateError::InUse => f.write_str("the camera is already in use by another output"),
            CreateError::InvalidSize => f.write_str("invalid frame size"),
            CreateError::Os(code) => write!(f, "Windows error {code}"),
        }
    }
}

/// A mapped view of a named shared-memory section.
pub struct Mapping {
    handle: HANDLE,
    ptr: *mut u8,
    len: usize,
}

// The mapping is plain memory; synchronisation is the business of the queue built on top.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

impl Mapping {
    /// Creates a new zero-filled section. Fails with [`CreateError::InUse`] if the name is taken.
    pub fn create(name: &str, len: usize) -> Result<Self, CreateError> {
        if len == 0 {
            return Err(CreateError::InvalidSize);
        }
        let name = wide(name);
        let len64 = len as u64;
        unsafe {
            let handle =
                CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, (len64 >> 32) as u32, len64 as u32, PCWSTR(name.as_ptr()))
                    .map_err(|e| CreateError::Os(e.code().0 as u32 & 0xFFFF))?;

            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return Err(CreateError::InUse);
            }

            let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, len);
            if view.Value.is_null() {
                let code = GetLastError().0;
                let _ = CloseHandle(handle);
                return Err(CreateError::Os(code));
            }
            Ok(Mapping { handle, ptr: view.Value as *mut u8, len })
        }
    }

    /// Opens an existing section read-only. Returns `None` if nobody has created it.
    pub fn open(name: &str) -> Option<Self> {
        let name = wide(name);
        unsafe {
            let handle = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())).ok()?;
            let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                return None;
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let got = VirtualQuery(Some(view.Value as *const c_void), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
            if got == 0 || info.RegionSize == 0 {
                let _ = UnmapViewOfFile(view);
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Mapping { handle, ptr: view.Value as *mut u8, len: info.RegionSize })
        }
    }

    /// Returns `true` if a section with this name currently exists.
    pub fn exists(name: &str) -> bool {
        let name = wide(name);
        unsafe {
            match OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())) {
                Ok(handle) => {
                    let _ = CloseHandle(handle);
                    true
                }
                Err(_) => false,
            }
        }
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr as *mut c_void });
            let _ = CloseHandle(self.handle);
        }
    }
}
