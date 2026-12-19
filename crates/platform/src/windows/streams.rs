//! Alternate data streams of a file (`name:stream`) through CreateFileW, and the one property
//! that lives in the Shell's `SummaryInformation` stream. Rust's `std::fs` rejects the colon in
//! `path:stream`, so the Shell's SummaryInformation and our FolderNoteComment stream are read,
//! removed and (for the comment property alone) cleared here.
//!
//! Clearing the comment goes through `IPropertyStore` rather than rewriting the stream: Windows
//! rewrites only PID 6 (`System.Comment`) and keeps the file's other Shell properties.

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE, PROPERTYKEY};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DeleteFileW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, ReadFile, SetFileAttributesW,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_READWRITE, IPropertyStore, SHGetPropertyStoreFromParsingName,
};
use windows::core::{GUID, PCWSTR};

use crate::windows::fileops::Com;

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

/// Removes `stream` from `path`, returning whether it was there. A missing stream is not an
/// error: clearing a remark runs over files that may keep their remark in another store.
pub fn remove_ads(path: &Path, stream: &str) -> std::io::Result<bool> {
    use windows::Win32::Foundation::ERROR_PATH_NOT_FOUND;
    let mut full = OsString::from(arke_core::path::verbatim(path).as_os_str());
    full.push(":");
    full.push(stream);
    let mut wide: Vec<u16> = full.encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is NUL-terminated and lives for the call; DeleteFileW removes an alternate
    // data stream when the path carries `:stream`.
    match unsafe { DeleteFileW(PCWSTR(wide.as_ptr())) } {
        Ok(()) => Ok(true),
        Err(err)
            if err.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                || err.code() == ERROR_PATH_NOT_FOUND.to_hresult() =>
        {
            Ok(false)
        }
        Err(err) => Err(std::io::Error::from_raw_os_error(err.code().0 & 0xFFFF)),
    }
}

/// Clears the Comment property (`SummaryInformation` PID 6) of the file at `path`. Windows'
/// property store rewrites the stream, so every other property in it is kept.
pub fn clear_summary_comment(path: &Path) -> Result<(), String> {
    let _com = Com::init().map_err(|err| err.to_string())?;
    let wide = arke_core::wide(path.as_os_str());
    // SAFETY: COM is initialized on this thread; `wide` is NUL-terminated and outlives the call.
    let store: IPropertyStore =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(wide.as_ptr()), None, GPS_READWRITE) }
            .map_err(|err| err.message())?;
    let key = PROPERTYKEY {
        fmtid: GUID::from_u128(0xF29F85E0_4FF9_1068_AB91_08002B27B3D9),
        pid: 6,
    };
    // An empty PROPVARIANT (VT_EMPTY) tells the property store to remove the value.
    let empty = PROPVARIANT::default();
    // SAFETY: the store is live, and both the key and the empty value outlive the call.
    unsafe { store.SetValue(&raw const key, &raw const empty) }.map_err(|err| err.message())?;
    // SAFETY: same store; Commit writes the change back to SummaryInformation.
    unsafe { store.Commit() }.map_err(|err| err.message())
}

/// Writes `text` as the file's Comment property (`SummaryInformation` PID 6). Windows rewrites
/// the stream, so every other property in it is kept.
pub fn set_summary_comment(path: &Path, text: &str) -> Result<(), String> {
    use std::mem::ManuallyDrop;

    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::core::PWSTR;

    let _com = Com::init().map_err(|err| err.to_string())?;
    let wide = arke_core::wide(path.as_os_str());
    // SAFETY: COM is initialized on this thread; `wide` is NUL-terminated and outlives the call.
    let store: IPropertyStore =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(wide.as_ptr()), None, GPS_READWRITE) }
            .map_err(|err| err.message())?;
    let key = PROPERTYKEY {
        fmtid: GUID::from_u128(0xF29F85E0_4FF9_1068_AB91_08002B27B3D9),
        pid: 6,
    };
    let mut text = arke_core::wide(text);
    // Never dropped: the variant points at `text`, and SetValue copies the string.
    let mut value = ManuallyDrop::new(PROPVARIANT::default());
    // SAFETY: the tagged part of a zeroed variant, filled in below.
    let tagged = unsafe { &mut value.Anonymous.Anonymous };
    tagged.vt = VT_LPWSTR;
    tagged.Anonymous.pwszVal = PWSTR(text.as_mut_ptr());
    // SAFETY: the store is live, and both the key and the value outlive the call.
    unsafe { store.SetValue(&raw const key, &raw const *value) }.map_err(|err| err.message())?;
    // SAFETY: same store; Commit writes the change back to SummaryInformation.
    unsafe { store.Commit() }.map_err(|err| err.message())
}

/// Clears the read-only attribute of `path`, so `desktop.ini` can be rewritten or removed.
pub fn make_writable(path: &Path) -> std::io::Result<()> {
    let wide = arke_core::wide(path.as_os_str());
    // SAFETY: `wide` is NUL-terminated and lives for the call.
    let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(std::io::Error::last_os_error());
    }
    if attrs & FILE_ATTRIBUTE_READONLY.0 == 0 {
        return Ok(());
    }
    // SAFETY: same path; only the read-only bit is taken off.
    unsafe {
        SetFileAttributesW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(attrs & !FILE_ATTRIBUTE_READONLY.0),
        )
    }
    .map_err(|err| std::io::Error::from_raw_os_error(err.code().0 & 0xFFFF))
}

/// Marks `path` hidden and system, as Windows keeps a folder's `desktop.ini`.
pub fn set_hidden_system(path: &Path) -> std::io::Result<()> {
    let wide = arke_core::wide(path.as_os_str());
    // SAFETY: `wide` is NUL-terminated and lives for the call.
    unsafe {
        SetFileAttributesW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0),
        )
    }
    .map_err(|err| std::io::Error::from_raw_os_error(err.code().0 & 0xFFFF))
}

#[cfg(test)]
mod tests {
    use std::mem::ManuallyDrop;

    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::core::{GUID, PWSTR};

    use super::*;

    const COMMENT_FMTID: u128 = 0xF29F_85E0_4FF9_1068_AB91_08002B27B3D9;

    fn key(pid: u32) -> PROPERTYKEY {
        PROPERTYKEY {
            fmtid: GUID::from_u128(COMMENT_FMTID),
            pid,
        }
    }

    fn set_text(store: &IPropertyStore, pid: u32, text: &str) {
        let mut wide = arke_core::wide(text);
        // Never dropped: the variant points at `wide`, and SetValue copies the text.
        let mut value = ManuallyDrop::new(PROPVARIANT::default());
        // SAFETY: the tagged part of a zeroed variant, filled in below.
        let tagged = unsafe { &mut value.Anonymous.Anonymous };
        tagged.vt = VT_LPWSTR;
        tagged.Anonymous.pwszVal = PWSTR(wide.as_mut_ptr());
        let key = key(pid);
        // SAFETY: the store is live and `value` outlives the call.
        unsafe { store.SetValue(&raw const key, &raw const *value) }.unwrap();
    }

    fn get_text(store: &IPropertyStore, pid: u32) -> Option<String> {
        let key = key(pid);
        // SAFETY: a COM call on the store made with COM initialized.
        let value = unsafe { store.GetValue(&raw const key) }.ok()?;
        // SAFETY: a returned variant is tagged; only the string arm is read here.
        let tagged = unsafe { &value.Anonymous.Anonymous };
        if tagged.vt != VT_LPWSTR {
            return None;
        }
        // SAFETY: a NUL-terminated string owned by the returned variant, which outlives this.
        let text = unsafe { tagged.Anonymous.pwszVal.to_string() }.ok()?;
        (!text.is_empty()).then_some(text)
    }

    /// Clearing the comment removes only PID 6: the other SummaryInformation properties stay.
    #[test]
    fn clearing_the_comment_keeps_other_properties() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("remark-clear-test.txt");
        std::fs::write(&file, b"x").unwrap();
        let _com = Com::init().unwrap();
        let wide_path = arke_core::wide(file.as_os_str());
        // SAFETY: COM is initialized and the path is NUL-terminated.
        let store: IPropertyStore = unsafe {
            SHGetPropertyStoreFromParsingName(PCWSTR(wide_path.as_ptr()), None, GPS_READWRITE)
        }
        .unwrap();
        set_text(&store, 6, "remark to clear");
        set_text(&store, 2, "title to keep");
        // SAFETY: same live store.
        unsafe { store.Commit() }.unwrap();
        drop(store);

        clear_summary_comment(&file).unwrap();

        let wide_path = arke_core::wide(file.as_os_str());
        // SAFETY: COM is initialized and the path is NUL-terminated.
        let store: IPropertyStore = unsafe {
            SHGetPropertyStoreFromParsingName(PCWSTR(wide_path.as_ptr()), None, GPS_READWRITE)
        }
        .unwrap();
        assert_eq!(get_text(&store, 6), None, "the comment is gone");
        assert_eq!(
            get_text(&store, 2).as_deref(),
            Some("title to keep"),
            "the title is kept"
        );
        drop(store);

        set_summary_comment(&file, "imported remark").unwrap();

        let wide_path = arke_core::wide(file.as_os_str());
        // SAFETY: COM is initialized and the path is NUL-terminated.
        let store: IPropertyStore = unsafe {
            SHGetPropertyStoreFromParsingName(PCWSTR(wide_path.as_ptr()), None, GPS_READWRITE)
        }
        .unwrap();
        assert_eq!(
            get_text(&store, 6).as_deref(),
            Some("imported remark"),
            "the comment is written"
        );
        assert_eq!(
            get_text(&store, 2).as_deref(),
            Some("title to keep"),
            "the title is still kept after writing"
        );
    }
}
