//! The Comment column: the remark of a file or folder.
//!
//! Folders keep it in `desktop.ini` (`InfoTip`), files in the `SummaryInformation`
//! alternate data stream written by Windows' Comment property (or in the
//! `FolderNoteComment` stream of our own handler). When neither stream has a remark,
//! FolderNote's fallback JSON stores are read too (media files whose property handler
//! cannot store the comment use those). Results are cached briefly so drawing and
//! measuring a row does not touch the disk on every frame; F5 or a FolderNote save
//! makes the cell read the fresh value.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::SharedString;

use super::Explorer;

const CACHE_TTL: Duration = Duration::from_millis(400);

impl Explorer {
    pub(super) fn comment_text(&self, entry: &arke_core::Entry) -> SharedString {
        let Some(dir) = self.current_path() else {
            return "".into();
        };
        let path = dir.join(&*entry.name);
        let is_dir = path.is_dir();
        cached_comment(&path, is_dir).into()
    }

    /// Every entry's non-empty remark, keyed by name, for sorting by the Comment column.
    pub(super) fn comment_map(
        &self,
        entries: &[arke_core::Entry],
    ) -> HashMap<Arc<str>, Arc<str>> {
        let Some(dir) = self.current_path() else {
            return HashMap::new();
        };
        let mut map = HashMap::new();
        for entry in entries {
            let path = dir.join(&*entry.name);
            let text = cached_comment(&path, path.is_dir());
            if !text.is_empty() {
                map.insert(entry.name.clone(), Arc::from(text));
            }
        }
        map
    }
}

/// One path's current remark, for the properties window.
pub(crate) fn comment_for_path(path: &Path, is_dir: bool) -> String {
    cached_comment(path, is_dir)
}

fn cached_comment(path: &Path, is_dir: bool) -> String {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = path.to_string_lossy().to_lowercase();
    let now = Instant::now();
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, text)) = guard.get(&key)
            && now.duration_since(*at) < CACHE_TTL
        {
            return text.clone();
        }
    }
    let text = read_comment(path, is_dir).unwrap_or_default();
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(key, (now, text.clone()));
    if guard.len() > 4096 {
        guard.retain(|_, (at, _)| now.duration_since(*at) < Duration::from_secs(10));
    }
    text
}

fn read_comment(path: &Path, is_dir: bool) -> Option<String> {
    if is_dir {
        let value = fs::read(path.join("desktop.ini"))
            .ok()
            .map(|bytes| parse_infotip(&decode_ini(&bytes)))
            .unwrap_or_default();
        if !value.is_empty() {
            if looks_encoded(&value) {
                return fallback_note(path);
            }
            return Some(value);
        }
        return fallback_note(path);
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
    fallback_note(path)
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
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_be_bytes(pair))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    // UTF-16LE without a byte-order mark: every other byte of the ASCII parts is zero.
    if bytes.len() >= 4
        && bytes.len() % 2 == 0
        && bytes.iter().skip(1).step_by(2).any(|&b| b == 0)
    {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    arke_platform::windows::text::decode(bytes, 0)
}

/// The folder's `InfoTip`: `[.ShellClassInfo]` wins over any other section.
fn parse_infotip(text: &str) -> String {
    let mut section = "";
    let mut primary = String::new();
    let mut other = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.len() >= 2 && line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("InfoTip") {
            continue;
        }
        let value = value.trim().trim_matches('"').trim();
        if value.is_empty() {
            continue;
        }
        if section.eq_ignore_ascii_case(".ShellClassInfo") {
            if primary.is_empty() {
                primary = value.to_owned();
            }
        } else if other.is_empty() {
            other = value.to_owned();
        }
    }
    if primary.is_empty() { other } else { primary }
}

/// Ours or Windows' encoded InfoTip (for example `+UqBsuQ-`): plain ASCII tokens with `+` and a
/// trailing `-`. Those are not the user's text; FolderNote's history has the readable remark.
fn looks_encoded(value: &str) -> bool {
    value.len() >= 4
        && value.is_ascii()
        && !value.chars().any(|c| c.is_whitespace())
        && value.contains('+')
        && value.ends_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'=' | b'_'))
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

/// Fallback notes kept by FolderNote in `%LOCALAPPDATA%\FolderNote` for files whose
/// Windows property store cannot hold a remark (for example MP3/WAV). The files are
/// re-read only when their size or modification time changes.
struct FallbackStore {
    stamp: [Option<(u64, u128)>; 2],
    notes: HashMap<String, String>,
}

fn fallback_note(path: &Path) -> Option<String> {
    static STORE: OnceLock<Mutex<FallbackStore>> = OnceLock::new();
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return None;
    };
    let dir = Path::new(&local).join("FolderNote");
    let files = [dir.join("note-history.json"), dir.join("file-notes.json")];
    let stamp = [file_stamp(&files[0]), file_stamp(&files[1])];
    let store = STORE.get_or_init(|| {
        Mutex::new(FallbackStore {
            stamp: [None, None],
            notes: HashMap::new(),
        })
    });
    let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
    if guard.stamp != stamp {
        let mut notes = HashMap::new();
        // file-notes first, history second: history is the newer record.
        for file in [&files[1], &files[0]] {
            load_note_map(file, &mut notes);
        }
        guard.notes = notes;
        guard.stamp = stamp;
    }
    let key = path.to_string_lossy().to_lowercase();
    guard
        .notes
        .get(&key)
        .filter(|text| !text.is_empty())
        .cloned()
}

fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((meta.len(), modified))
}

fn load_note_map(file: &Path, out: &mut HashMap<String, String>) {
    let Ok(text) = fs::read_to_string(file) else {
        return;
    };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    for (path, note) in map {
        if let Some(note) = note.as_str()
            && !note.is_empty()
        {
            out.insert(path.to_lowercase(), note.to_owned());
        }
    }
}
