//! The Remark feature, gathered in one file: reading a file's or folder's remark, keeping it
//! briefly in memory, showing it in the Comment column, asking FolderNote to edit it, and
//! sorting and grouping by it.
//!
//! Everything the Remark feature does lives here. The rest of the tree keeps only one-line
//! calls plus the column's entries in its own tables (the column enum, the settings switch, the
//! language keys); `docs/remark-custom.md` lists every one of those, which is what a rebase onto
//! a newer Arke has to look at.
//!
//! Where a remark lives:
//! - Folders keep it in `desktop.ini` (`InfoTip`).
//! - Files keep it in the `SummaryInformation` alternate data stream written by Windows'
//!   Comment property, or in our own `FolderNoteComment` stream.
//! - When neither has one, FolderNote's fallback JSON stores are read too (media files whose
//!   property handler cannot store the comment use those).
//!
//! Results are cached briefly so drawing and measuring a row does not touch the disk on every
//! frame; F5 or a FolderNote save makes the cell read the fresh value.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use arke_core::{Entry, Gen, SortColumn, SortSpec};
use gpui::{Context, SharedString, Task};
use parking_lot::Mutex;
use rust_i18n::t;

use super::{AppEvent, Explorer, spawn_thread};

/// How long one path's remark is kept for the properties window, which asks once when it opens.
const CACHE_TTL: Duration = Duration::from_millis(400);

/// How long a listing must hold still before its remarks are read: a folder being filled (a
/// download, a build) is read once, when it stops changing.
const SETTLE: Duration = Duration::from_millis(120);

/// Remark text by the entry's name as the disk spells it.
type Notes = HashMap<Arc<str>, Arc<str>>;

/// Entry names as the disk spells them.
type Names = HashSet<Arc<str>>;

/// Folders larger than this don't top the sheet up when files arrive: scanning that many names
/// before every frame costs more than waiting for a refresh.
const NEWCOMERS_MAX: usize = 50_000;

/// Every remark in one folder, read on a background thread.
struct Sheet {
    /// The listing generation it was read for: one folder as it was opened. A re-sort, a size
    /// arriving or a file appearing bumps the listing's version but not its generation, so the
    /// remark sheet stays valid through all of them.
    generation: Gen,
    /// Every name the sheet covers, remarked or not: a name missing here arrived after the read
    /// and has its remark read on its own ([`Explorer::ask_for_newcomers`]).
    names: Arc<Names>,
    /// Remark text by the entry's name as the disk spells it; empty remarks are left out.
    notes: Arc<Notes>,
}

/// The remarks of the folder on screen, and the read filling them in
/// ([`Explorer::ensure_remarks`]).
#[derive(Default)]
pub(crate) struct Remarks {
    /// The sheet read for the folder on screen.
    sheet: Option<Sheet>,
    /// The folder a read is out for, so a second one isn't asked for.
    asking: Option<Gen>,
    /// The entry count the sheet's names were last compared with, so a folder only grows a few
    /// times a second and the names are not gone through before every frame.
    scanned: usize,
    /// The read of the names that arrived after the sheet, running now.
    reading: bool,
    /// Counts the sheets read: the sort records which one it used.
    rev: u64,
    /// The read running now.
    task: Option<Task<()>>,
}

impl Remarks {
    /// One entry's remark, if the sheet is the one this folder was read for.
    fn note(&self, name: &str, generation: Gen) -> Option<Arc<str>> {
        let sheet = self
            .sheet
            .as_ref()
            .filter(|sheet| sheet.generation == generation)?;
        sheet.notes.get(name).cloned()
    }

    /// Every remark of the folder on screen, if the sheet is the one it read.
    fn notes(&self, generation: Gen) -> Option<Arc<Notes>> {
        self.sheet
            .as_ref()
            .filter(|sheet| sheet.generation == generation)
            .map(|sheet| Arc::clone(&sheet.notes))
    }

    /// The version of the sheet the sort may use (`None` before the first read, or while the sheet
    /// on screen is for another folder).
    pub(super) fn rev(&self, generation: Gen) -> Option<u64> {
        self.sheet
            .as_ref()
            .filter(|sheet| sheet.generation == generation)
            .map(|_| self.rev)
    }
}

impl Explorer {
    /// Whether anything on screen asks for remarks: the column is shown, or the list is sorted or
    /// grouped by it.
    fn wants_remarks(&self) -> bool {
        if self.display.show_comment {
            return true;
        }
        let sort = self.list_sort();
        sort.column == SortColumn::Comment
            || sort.group.is_some_and(|g| g.column == SortColumn::Comment)
    }

    /// Reads the folder's remarks on a background thread when the sheet on screen is for another
    /// folder, and reads the files that arrived after it (`ask_for_newcomers`). Drawing a row only
    /// looks a remark up in that sheet: the disk is never touched while the list is drawn or
    /// measured. The sheet belongs to the folder's listing generation, so the re-sorts and deltas
    /// after it arrives keep it.
    pub(super) fn ensure_remarks(&mut self, cx: &mut Context<Self>) {
        let Some(model) = &self.model else { return };
        let generation = model.generation;
        if !self.wants_remarks() {
            // Nothing on screen asks for remarks: a sheet read for another folder goes.
            self.remarks.asking = None;
            self.remarks.reading = false;
            self.remarks.scanned = 0;
            if self
                .remarks
                .sheet
                .as_ref()
                .is_some_and(|sheet| sheet.generation != generation)
            {
                self.remarks.sheet = None;
            }
            return;
        }
        let covered = self
            .remarks
            .sheet
            .as_ref()
            .is_some_and(|sheet| sheet.generation == generation);
        if covered {
            self.ask_for_newcomers(cx);
        } else if self.remarks.asking != Some(generation) {
            self.ask_for_the_sheet(cx, generation);
        }
    }

    /// Reads every remark of the folder at `generation`, once the listing has held still.
    fn ask_for_the_sheet(&mut self, cx: &mut Context<Self>, generation: Gen) {
        let Some(model) = &self.model else { return };
        let dir = model.path.clone();
        let entries = Arc::clone(&model.entries);
        self.remarks.asking = Some(generation);
        self.remarks.reading = false;
        self.remarks.task = Some(cx.spawn(async move |this, cx| {
            // A folder that keeps changing (a download, a build, a copy) is read once it settles:
            // reading it on every listing would read it back to back, row after row.
            cx.background_executor().timer(SETTLE).await;
            let settled = this
                .update(cx, |this, _| this.remarks.asking == Some(generation))
                .unwrap_or(false);
            if !settled {
                return;
            }
            let (notes, names) = cx
                .background_executor()
                .spawn(async move { read_sheet(&dir, &entries) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.remarks.asking == Some(generation) {
                    this.remarks.asking = None;
                }
                // The user moved on meanwhile: the sheet belongs to the folder it was read in.
                if this
                    .model
                    .as_ref()
                    .is_some_and(|model| model.generation == generation)
                {
                    log::info!(
                        "remark: folder {generation} read, {} remarks of {} names",
                        notes.len(),
                        names.len()
                    );
                    this.remarks.rev += 1;
                    this.remarks.scanned = names.len();
                    this.remarks.sheet = Some(Sheet {
                        generation,
                        names: Arc::new(names),
                        notes: Arc::new(notes),
                    });
                    // Sorted or grouped by the remark: the order follows the sheet.
                    cx.notify();
                    this.ensure_sorted(cx);
                }
            });
        }));
    }

    /// Reads the remark of each entry that arrived after the sheet was read. A file moved into the
    /// folder shows its remark without a refresh, and a folder that keeps filling (a download, an
    /// extract) costs one read per new file, not one per listing.
    fn ask_for_newcomers(&mut self, cx: &mut Context<Self>) {
        let Some(model) = &self.model else { return };
        let generation = model.generation;
        let count = model.entries.len();
        if self.remarks.reading || self.remarks.scanned == count {
            return;
        }
        let Some(known) = self
            .remarks
            .sheet
            .as_ref()
            .filter(|sheet| sheet.generation == generation)
            .map(|sheet| Arc::clone(&sheet.names))
        else {
            return;
        };
        if known.len() == count {
            return;
        }
        // The names are gone through once per change of count, not before every frame.
        self.remarks.scanned = count;
        if count > NEWCOMERS_MAX {
            return;
        }
        let dir = model.path.clone();
        let mut missing: Vec<(Arc<str>, bool)> = Vec::new();
        for entry in model.entries.iter() {
            if !known.contains(&entry.name) {
                missing.push((Arc::clone(&entry.name), entry.is_dir_like()));
            }
        }
        if missing.is_empty() {
            return;
        }
        self.remarks.reading = true;
        let newcomers = missing.len();
        let names: Vec<Arc<str>> = missing.iter().map(|(name, _)| Arc::clone(name)).collect();
        let missing = Arc::new(missing);
        self.remarks.task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    let mut notes = HashMap::new();
                    for (name, is_dir) in missing.iter() {
                        let path = dir.join(&**name);
                        if let Some(text) = read_comment(&path, *is_dir) && !text.is_empty() {
                            notes.insert(Arc::clone(name), Arc::from(text));
                        }
                    }
                    notes
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.remarks.reading = false;
                // The user moved on: these remarks belong to a folder no longer on screen.
                let Some(sheet) = this
                    .remarks
                    .sheet
                    .as_mut()
                    .filter(|sheet| sheet.generation == generation)
                else {
                    return;
                };
                let read = found.len();
                Arc::make_mut(&mut sheet.notes).extend(found);
                let known = Arc::make_mut(&mut sheet.names);
                for name in names {
                    known.insert(name);
                }
                log::info!(
                    "remark: folder {generation} topped up, {read} of {newcomers} newcomers have one"
                );
                this.remarks.rev += 1;
                cx.notify();
                this.ensure_sorted(cx);
            });
        }));
    }

    /// The remark shown in one row of the Comment column: from the sheet, never from the disk.
    pub(super) fn comment_text(&self, entry: &arke_core::Entry) -> SharedString {
        let Some(model) = &self.model else {
            return SharedString::default();
        };
        self.remarks
            .note(&entry.name, model.generation)
            .map_or_else(String::new, |text| text.to_string())
            .into()
    }

    /// Every remark of the folder on screen, for sorting and grouping by the Comment column.
    pub(super) fn comment_map(&self) -> Option<Arc<Notes>> {
        let model = self.model.as_ref()?;
        self.remarks.notes(model.generation)
    }

    /// Opens FolderNote for the selected files and folders. Once it closes, Arke's windows are
    /// refreshed so the Comment column reads the remarks that were just saved.
    pub(crate) fn open_remark_dialog(&self, targets: &[(PathBuf, bool)], cx: &mut Context<Self>) {
        let exe = folder_note_exe();
        let Some(exe) = exe else {
            let _ = self.events_tx.send(AppEvent::Notice(Err(
                "FolderNote.exe not found (put it beside Arke or set FOLDERNOTE_EXE)".to_owned(),
            )));
            cx.notify();
            return;
        };
        let paths: Vec<PathBuf> = targets.iter().map(|(p, _)| p.clone()).collect();
        let tx = self.events_tx.clone();
        spawn_thread("remark", move || {
            let mut command = std::process::Command::new(&exe);
            for path in &paths {
                command.arg(path);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000);
            }
            match command.spawn() {
                Ok(mut child) => {
                    let _ = child.wait();
                    refresh_arke_windows();
                }
                Err(error) => {
                    let _ = tx.send(AppEvent::Notice(Err(format!(
                        "FolderNote failed to start: {error}"
                    ))));
                }
            }
        });
        cx.notify();
    }
}

/// One path's current remark, for the properties window.
pub(crate) fn comment_for_path(path: &Path, is_dir: bool) -> String {
    cached_comment(path, is_dir)
}

/// Sorts by the remark column: remarks without text come last in either direction, then the
/// case-insensitive text, then the name as a tiebreaker; folders keep their usual block.
pub(crate) fn sort_entries_by_comment(
    entries: &[Entry],
    spec: SortSpec,
    comments: &HashMap<Arc<str>, Arc<str>>,
) -> Vec<Entry> {
    let mut sorted = entries.to_vec();
    let group_by_comment = spec.group.is_some_and(|g| g.column == SortColumn::Comment);
    let comment_ascending = if group_by_comment {
        spec.group.is_none_or(|g| g.ascending)
    } else {
        spec.ascending
    };
    let folders_join = spec.group.is_some_and(|g| g.folders_join());
    let name_ascending = if group_by_comment {
        true
    } else {
        spec.ascending
    };
    let text_cmp = |a: &str, b: &str| {
        a.chars()
            .flat_map(char::to_lowercase)
            .cmp(b.chars().flat_map(char::to_lowercase))
    };
    sorted.sort_by(|a, b| {
        if !spec.mixed && !folders_join {
            let lead = spec.always_first || spec.ascending;
            match (a.is_dir_like(), b.is_dir_like()) {
                (true, false) => {
                    return if lead {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    };
                }
                (false, true) => {
                    return if lead {
                        Ordering::Greater
                    } else {
                        Ordering::Less
                    };
                }
                _ => {}
            }
        }
        let remark_a = comments.get(&a.name).map_or("", |s| s.as_ref());
        let remark_b = comments.get(&b.name).map_or("", |s| s.as_ref());
        let (blank_a, blank_b) = (remark_a.is_empty(), remark_b.is_empty());
        if blank_a != blank_b {
            return if blank_a {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        let mut ord = text_cmp(remark_a, remark_b);
        if !comment_ascending {
            ord = ord.reverse();
        }
        if ord != Ordering::Equal {
            return ord;
        }
        let mut by_name = a.sort_key.cmp(&b.sort_key);
        if !name_ascending {
            by_name = by_name.reverse();
        }
        by_name
    });
    sorted
}

/// Section label for the Comment column: "has a remark" or "no remark".
pub(crate) fn group_label(
    name: &Arc<str>,
    comments: Option<&HashMap<Arc<str>, Arc<str>>>,
) -> String {
    comments
        .and_then(|map| map.get(name))
        .filter(|text| !text.is_empty())
        .map_or_else(
            || t!("group.no_comment").into_owned(),
            |_| t!("group.has_comment").into_owned(),
        )
}

fn cached_comment(path: &Path, is_dir: bool) -> String {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = path.to_string_lossy().to_lowercase();
    let now = Instant::now();
    {
        let guard = cache.lock();
        if let Some((at, text)) = guard.get(&key)
            && now.duration_since(*at) < CACHE_TTL
        {
            return text.clone();
        }
    }
    let text = read_comment(path, is_dir).unwrap_or_default();
    let mut guard = cache.lock();
    guard.insert(key, (now, text.clone()));
    if guard.len() > 4096 {
        guard.retain(|_, (at, _)| now.duration_since(*at) < Duration::from_secs(10));
    }
    text
}

/// Reads every remark of one folder, and the names it covered. Runs on a background thread, so the
/// sheet is ready before a row needs it.
fn read_sheet(dir: &Path, entries: &[Entry]) -> (Notes, Names) {
    let mut notes = HashMap::new();
    let mut names = HashSet::with_capacity(entries.len());
    for entry in entries {
        names.insert(Arc::clone(&entry.name));
        let path = dir.join(&*entry.name);
        // Straight from the disk: the short-lived cache below would hand back the remark as it was
        // before a FolderNote save.
        if let Some(text) = read_comment(&path, entry.is_dir_like())
            && !text.is_empty()
        {
            notes.insert(Arc::clone(&entry.name), Arc::from(text));
        }
    }
    (notes, names)
}

fn read_comment(path: &Path, is_dir: bool) -> Option<String> {
    if is_dir {
        let value = match fs::read(path.join("desktop.ini")) {
            Ok(bytes) => parse_infotip(&decode_ini(&bytes)),
            Err(_) => String::new(),
        };
        if !value.is_empty() && looks_encoded(&value) {
            return fallback_note(path);
        }
        if !value.is_empty() {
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
    if let Some(bytes) = read_ads(path, "FolderNoteComment")
        && let Ok(text) = String::from_utf8(bytes)
    {
        let text = text.trim_matches('\0').trim().to_owned();
        if !text.is_empty() {
            return Some(text);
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
        && bytes.len().is_multiple_of(2)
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
                value.clone_into(&mut primary);
            }
        } else if other.is_empty() {
            value.clone_into(&mut other);
        }
    }
    if primary.is_empty() { other } else { primary }
}

/// Ours or Windows' encoded InfoTip (for example `+UqBsuQ-`): plain ASCII tokens with `+` and a
/// trailing `-`. Those are not the user's text; FolderNote's history has the readable remark.
fn looks_encoded(value: &str) -> bool {
    value.len() >= 4
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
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

/// Fallback notes kept by FolderNote in `%LOCALAPPDATA%\FolderNote` for files whose Windows
/// property store cannot hold a remark (for example MP3/WAV). The files are re-read only when
/// their size or modification time changes.
struct FallbackStore {
    stamp: [Option<(u64, u128)>; 2],
    notes: HashMap<String, String>,
}

fn fallback_note(path: &Path) -> Option<String> {
    static STORE: OnceLock<Mutex<FallbackStore>> = OnceLock::new();
    let local = std::env::var_os("LOCALAPPDATA")?;
    let dir = Path::new(&local).join("FolderNote");
    let files = [dir.join("note-history.json"), dir.join("file-notes.json")];
    let stamp = [file_stamp(&files[0]), file_stamp(&files[1])];
    let store = STORE.get_or_init(|| {
        Mutex::new(FallbackStore {
            stamp: [None, None],
            notes: HashMap::new(),
        })
    });
    let mut guard = store.lock();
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
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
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

/// Finds FolderNote without storing a personal path in the source: `FOLDERNOTE_EXE`, then
/// beside Arke (`FolderNote.exe` or in a `FolderNote` folder).
fn folder_note_exe() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("FOLDERNOTE_EXE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let base = std::env::current_exe().ok()?.parent()?.to_path_buf();
    [
        "FolderNote.exe",
        "FolderNote\\FolderNote.exe",
        "folder-note\\FolderNote.exe",
    ]
    .into_iter()
    .map(|rel| base.join(rel))
    .find(|path| path.is_file())
}

/// Refreshes the visible Arke windows without closing or replacing them: F5 re-lists the
/// folder, and the Comment column reads each remark from disk again while drawing.
#[cfg(windows)]
fn refresh_arke_windows() {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, IsWindowVisible, PostMessageW, WM_KEYDOWN, WM_KEYUP,
    };
    use windows::core::BOOL;
    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `EnumWindows` hands back the pointer given as its `lparam`, which is the
        // `Vec<HWND>` that stays alive for the whole enumeration.
        let found: &mut Vec<HWND> = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        let mut buf = [0u16; 512];
        // SAFETY: `buf` is ours and the call writes no more than its length.
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if len > 0 {
            let title = String::from_utf16_lossy(&buf[..len as usize]);
            if title.contains("Arke") {
                found.push(hwnd);
            }
        }
        BOOL(1)
    }
    let mut found: Vec<HWND> = Vec::new();
    // SAFETY: `found` outlives the call, and the callback runs only during it.
    unsafe {
        let _ = EnumWindows(Some(callback), LPARAM(&raw mut found as isize));
    }
    for hwnd in found {
        // SAFETY: the handle comes from `EnumWindows` and is only asked whether it is visible.
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            // SAFETY: same handle; the key messages carry no pointer.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(0x74), LPARAM(0));
            }
            // SAFETY: same handle; the key messages carry no pointer.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(0x74), LPARAM(0));
            }
        }
    }
}

/// Nothing to refresh away from Windows.
#[cfg(not(windows))]
fn refresh_arke_windows() {}
