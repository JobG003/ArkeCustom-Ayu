//! The Comment column: the remark of a file or folder.
//!
//! Folders keep it in `desktop.ini` (`InfoTip`), files in the `SummaryInformation`
//! alternate data stream written by Windows' Comment property (or in the
//! `FolderNoteComment` stream of our own handler). Reading the stream directly also
//! works for extensions Windows has no property handler for, and means every
//! redraw shows the remark that is on disk now instead of a cached copy.

use std::fs;
use std::path::Path;

use gpui::SharedString;

use super::Explorer;

impl Explorer {
    pub(super) fn comment_text(&self, entry: &arke_core::Entry) -> SharedString {
        let Some(dir) = self.current_path() else {
            return "".into();
        };
        let path = dir.join(&*entry.name);
        let is_dir = path.is_dir();
        read_comment(&path, is_dir).unwrap_or_default().into()
    }
}

fn read_comment(path: &Path, is_dir: bool) -> Option<String> {
    if is_dir {
        let bytes = fs::read(path.join("desktop.ini")).ok()?;
        let text = decode_ini(&bytes);
        for line in text.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("InfoTip=") {
                let value = value.trim().trim_matches('"').trim();
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
        return None;
    }
    if let Some(bytes) = read_ads(path, "\u{5}SummaryInformation")
        && let Some(comment) = parse_summary_comment(&bytes)
        && !comment.is_empty()
    {
        return Some(comment);
    }
    if let Some(bytes) = read_ads(path, "FolderNoteComment") {
        if let Ok(text) = String::from_utf8(bytes) {
            let text = text.trim_matches('\0').trim().to_owned();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

fn read_ads(path: &Path, stream: &str) -> Option<Vec<u8>> {
    arke_platform::windows::streams::read_ads(path, stream)
}

fn decode_ini(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if !bytes.is_ascii()
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        return text.to_owned();
    }
    arke_platform::windows::text::decode(bytes, 0)
}

/// The Comment (`PIDSI_COMMENT`, id 6) of an OLE summary-information stream.
fn parse_summary_comment(bytes: &[u8]) -> Option<String> {
    fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
    }
    fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    }
    if u16_at(bytes, 0)? != 0xFFFE {
        return None;
    }
    if u32_at(bytes, 24)? == 0 {
        return None;
    }
    let section = usize::try_from(u32_at(bytes, 44)?).ok()?;
    let count = usize::try_from(u32_at(bytes, section + 4)?).ok()?;
    for i in 0..count {
        let entry = section + 8 + i * 8;
        let id = u32_at(bytes, entry)?;
        if id != 6 {
            continue;
        }
        let at = section + usize::try_from(u32_at(bytes, entry + 4)?).ok()?;
        let vt = u32_at(bytes, at)?;
        if vt == 30 {
            let len = usize::try_from(u32_at(bytes, at + 4)?).ok()?;
            let start = at + 8;
            let raw = bytes.get(start..start + len)?;
            return Some(
                arke_platform::windows::text::decode(raw, 0)
                    .trim_matches('\0')
                    .trim()
                    .to_owned(),
            );
        }
        if vt == 31 {
            let chars = usize::try_from(u32_at(bytes, at + 4)?).ok()?;
            let start = at + 8;
            let bytes_needed = chars.checked_mul(2)?;
            let raw = bytes.get(start..start + bytes_needed)?;
            let units: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_le_bytes(pair))
                .collect();
            return Some(
                String::from_utf16_lossy(&units)
                    .trim_matches('\0')
                    .trim()
                    .to_owned(),
            );
        }
        return None;
    }
    None
}
