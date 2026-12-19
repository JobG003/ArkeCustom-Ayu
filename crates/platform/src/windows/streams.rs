//! Reading an alternate data stream of a file (`name:stream`) through CreateFileW.
//! Rust's `std::fs` rejects the colon in `path:stream`, so the Shell's SummaryInformation
//! and our FolderNoteComment stream are read directly.

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
};
use windows::core::PCWSTR;

/// The bytes of `stream` on `path`, or `None` when the stream is not there.
pub fn read_ads(path: &Path, stream: &str) -> Option<Vec<u8>> {
    let mut full = OsString::from(arke_core::path::verbatim(path).as_os_str());
    full.push(":");
    full.push(stream);
    let mut wide: Vec<u16> = full.encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is NUL-terminated and lives for the call.
    let handle: HANDLE = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut read = 0u32;
        // SAFETY: handle is valid; buf is writable; read is a valid out pointer.
        let ok = unsafe { ReadFile(handle, Some(&mut buf), Some(&raw mut read), None) };
        if ok.is_err() || read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
    }
    // SAFETY: handle came from CreateFileW and is not used again.
    unsafe {
        let _ = CloseHandle(handle);
    }
    Some(out)
}
