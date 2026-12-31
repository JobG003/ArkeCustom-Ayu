//! The Remark feature, gathered in one module: reading a file's or folder's remark, keeping it
//! briefly in memory, showing it in the Comment column, asking FolderNote to edit it, and
//! sorting and grouping by it.
//!
//! The whole feature lives in this module (`mod.rs` core, `editor.rs` the dialog). The rest of the
//! tree keeps only one-line calls plus the column's entries in its own tables (the column enum,
//! the settings switch, the language keys); `docs/remark-custom.md` lists every one of those,
//! which is what a rebase onto a newer Arke has to look at.
//!
//! Where a remark lives:
//! - Folders keep it in `desktop.ini` (`InfoTip`).
//! - Files keep it in the `SummaryInformation` alternate data stream written by Windows'
//!   Comment property, or in our own `FolderNoteComment` stream.
//! - When neither has one, FolderNote's fallback JSON stores are read too (media files whose
//!   property handler cannot store the comment use those).
//!
//! Drawing and measuring a row never touches the disk: the folder's remarks are read into a sheet
//! on a background thread when the listing settles, and new names are topped up in the background.
//! F5 (or a FolderNote save, which sends F5) re-lists the folder on a new generation, so the sheet
//! is read again. The short-lived per-path cache is kept only for the properties window.

pub(crate) mod editor;
pub(crate) use editor::RemarkEditor;

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arke_core::{Entry, Gen, SortColumn, SortSpec};
use gpui::{AnyElement, ClickEvent, Context, SharedString, Task, Window, div, prelude::*};
use parking_lot::Mutex;
use serde::Serialize;

use crate::a11y::A11yExt as _;

use super::confirm::ConfirmAction;
use super::scope::PanelItem;
use super::{AppEvent, Explorer, spawn_thread};
use crate::shell::{KnownFolder, PickRequest, PlaceKind};

/// How long one path's remark is kept for the properties window, which asks once when it opens.
const CACHE_TTL: Duration = Duration::from_millis(400);

/// How long a listing must hold still before its remarks are read: a folder being filled (a
/// download, a build) is read once, when it stops changing.
const SETTLE: Duration = Duration::from_millis(120);

/// Rows below the ones on screen that are read first, so a slow scroll finds them filled in.
const READ_AHEAD_ROWS: usize = 12;
/// Rows read first before the list has been measured (no height yet).
const FIRST_SCREEN_ROWS: usize = 60;
/// Entries read between two updates of the sheet; keeps a huge folder from blocking one frame.
const REMARK_BATCH: usize = 256;

/// Remark text by the entry's name as the disk spells it.
type Notes = HashMap<Arc<str>, Arc<str>>;

/// Entry names as the disk spells them.
type Names = HashSet<Arc<str>>;

/// Whether the list only shows items with a remark, only those without one, or everything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RemarkFilter {
    #[default]
    All,
    Has,
    None,
}

/// The filtered copy of one base list, kept so drawing does not rebuild it every frame.
struct FilteredView {
    base: Arc<Vec<Entry>>,
    generation: Gen,
    version: u64,
    rev: Option<u64>,
    filter: RemarkFilter,
    entries: Arc<Vec<Entry>>,
}

/// Folders larger than this don't top the sheet up when files arrive: scanning that many names
/// before every frame costs more than waiting for a refresh.
const NEWCOMERS_MAX: usize = 50_000;

/// Each path's remark for the properties window, for [`CACHE_TTL`].
static CACHE: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();

/// FolderNote's fallback notes, re-read only when their files' size or time change.
static STORE: OnceLock<Mutex<FallbackStore>> = OnceLock::new();

/// Where a readable remark came from, in the order [`read_comment`] prefers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemarkSource {
    DesktopIni,
    SummaryInformation,
    FolderNoteComment,
    FileNotesJson,
    NoteHistoryJson,
}

impl RemarkSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::DesktopIni => "desktop.ini",
            Self::SummaryInformation => "SummaryInformation",
            Self::FolderNoteComment => "FolderNoteComment",
            Self::FileNotesJson => "file-notes.json",
            Self::NoteHistoryJson => "note-history.json",
        }
    }
}

/// A path whose remark is about to be cleared, with what is backed up before anything changes.
struct ClearItem {
    path: PathBuf,
    is_dir: bool,
    remark: String,
    source: RemarkSource,
}

/// One line of a clear backup: path, kind, original remark, where it came from, and when.
#[derive(Serialize)]
struct ClearBackupEntry {
    path: String,
    kind: &'static str,
    remark: String,
    source: &'static str,
    time: String,
}

#[derive(Serialize)]
struct ClearBackup {
    version: u32,
    kind: &'static str,
    created_at: String,
    entries: Vec<ClearBackupEntry>,
}

/// The UTC time written to backups and used in their file names.
struct Stamp {
    iso: String,
    file: String,
}

struct ClearOutcome {
    cleared: usize,
    failed: usize,
    backup: Option<PathBuf>,
}

/// How an imported table treats entries whose path already has a different remark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemarkImportMode {
    /// Write every importable entry, replacing remarks that differ.
    Overwrite,
    /// Write only entries whose path has no remark yet.
    Fill,
}

/// One parsed import table checked against the paths on disk, ready for the counts dialog.
pub(crate) struct RemarkImportPreview {
    csv: PathBuf,
    entries: Vec<RemarkImportEntry>,
    added: usize,
    changed: usize,
    unchanged: usize,
    missing: usize,
}

struct RemarkImportEntry {
    path: PathBuf,
    is_dir: bool,
    remark: String,
    existing: Option<(String, RemarkSource)>,
}

struct ImportOutcome {
    written: usize,
    failed: usize,
    kept: usize,
    missing: usize,
    backup: PathBuf,
    /// Paths that were written, so the current window can update only them.
    touched: Vec<PathBuf>,
}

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
    /// Every entry of the folder has been read. A sheet filled from the visible rows first stays
    /// incomplete until the rest arrives, so filtering and sorting wait for the whole folder.
    complete: bool,
}

/// The remarks of the folder on screen, and the read filling them in
/// ([`Explorer::ensure_remarks`]).
#[derive(Default)]
pub(crate) struct Remarks {
    /// The sheet read for the folder on screen.
    sheet: Option<Sheet>,
    /// The folder a read is out for, so a second one isn't asked for.
    asking: Option<Gen>,
    /// The entry count and listing version the sheet's names were last checked against, so a
    /// folder only grows a few times a second and the names are not gone through before every frame.
    scanned: usize,
    scanned_version: Option<u64>,
    /// The tree revision the names were last checked at: expanding a folder adds its rows to
    /// the list (named by their path from this folder), and their remarks are read as well.
    scanned_tree: u64,
    /// The read of the names that arrived after the sheet, running now.
    reading: bool,
    /// Counts the sheets read: the sort records which one it used.
    rev: u64,
    /// The read running now.
    task: Option<Task<()>>,
    /// 保存/清除/导入后的局部更新单独放这里，避免覆盖正在运行的整表或补读任务。
    patch_task: Option<Task<()>>,
    /// Which remark filter is on, and the filtered list it produced for the last base list.
    filter: RemarkFilter,
    view: RefCell<Option<FilteredView>>,
    /// A parsed import table waiting for the next frame to show its counts dialog.
    import_pending: Option<Result<RemarkImportPreview, String>>,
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
            .filter(|sheet| sheet.generation == generation && sheet.complete)
            .map(|_| self.rev)
    }

    /// Cuts `base` down to the items the remark filter asks for, from the sheet in memory. The
    /// result is kept until the base list, sheet version or filter changes.
    fn filtered(
        &self,
        base: Arc<Vec<Entry>>,
        generation: Gen,
        version: u64,
        filter: RemarkFilter,
    ) -> Arc<Vec<Entry>> {
        if filter == RemarkFilter::All {
            return base;
        }
        let rev = self.rev(generation);
        if let Some(view) = self.view.borrow().as_ref()
            && view.generation == generation
            && view.version == version
            && view.rev == rev
            && view.filter == filter
            && Arc::ptr_eq(&view.base, &base)
        {
            return Arc::clone(&view.entries);
        }
        let notes = self
            .sheet
            .as_ref()
            .filter(|sheet| sheet.generation == generation && sheet.complete)
            .map(|sheet| Arc::clone(&sheet.notes));
        let entries: Vec<Entry> = match (&notes, filter) {
            (Some(notes), RemarkFilter::Has) => base
                .iter()
                .filter(|entry| notes.contains_key(&entry.name))
                .cloned()
                .collect(),
            (Some(notes), RemarkFilter::None) => base
                .iter()
                .filter(|entry| !notes.contains_key(&entry.name))
                .cloned()
                .collect(),
            // The sheet is still being read: nothing is known to have a remark yet. For "without
            // a remark" the whole list stays until the sheet says which ones have one.
            (None, RemarkFilter::Has) => Vec::new(),
            (None, RemarkFilter::None) => base.as_ref().clone(),
            (_, RemarkFilter::All) => unreachable!(),
        };
        let entries = Arc::new(entries);
        *self.view.borrow_mut() = Some(FilteredView {
            base,
            generation,
            version,
            rev,
            filter,
            entries: Arc::clone(&entries),
        });
        entries
    }
}

/// Whether the Remark feature is built (it is not when its module file is deleted).
pub(crate) const fn filter_available() -> bool {
    true
}

impl Explorer {
    /// Whether anything on screen asks for remarks: the column is shown, or the list is sorted or
    /// grouped by it.
    fn wants_remarks(&self) -> bool {
        if self.display.show_comment || self.remarks.filter != RemarkFilter::All {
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
            // Nothing on screen asks for remarks: a sheet read for another folder, or a sheet
            // still filling in, goes. A complete sheet of this folder stays for a quick return.
            self.remarks.asking = None;
            self.remarks.reading = false;
            self.remarks.scanned = 0;
            self.remarks.scanned_version = None;
            self.remarks.scanned_tree = 0;
            if self
                .remarks
                .sheet
                .as_ref()
                .is_some_and(|sheet| sheet.generation != generation || !sheet.complete)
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

    /// The entries currently on screen, plus a few below them; falls back to the first rows when
    /// the list has not been measured yet. Mirrors how read.rs picks visible rows for media columns.
    fn visible_remark_entries(&self) -> Vec<Entry> {
        let Some(view) = self.view() else {
            return Vec::new();
        };
        let rows = self.rows_on_screen(&self.scroll);
        let rows = if rows.is_empty() {
            0..FIRST_SCREEN_ROWS
        } else {
            rows.start..rows.end.saturating_add(READ_AHEAD_ROWS)
        };
        rows.filter_map(|row| self.item_at_row(row))
            .filter_map(|ix| view.get(ix).cloned())
            .collect()
    }

    /// Reads every remark of the folder at `generation`, once the listing has held still.
    /// The rows on screen are read first so their remarks show immediately; the rest of the
    /// folder follows on the background thread in small batches, and sorting, filtering and
    /// grouping only use the sheet once it is complete.
    fn ask_for_the_sheet(&mut self, cx: &mut Context<Self>, generation: Gen) {
        let Some(model) = &self.model else { return };
        let dir = model.path.clone();
        let entries = Arc::clone(&model.entries);
        let version = model.version;
        let visible = self.visible_remark_entries();
        let visible_names: HashSet<Arc<str>> = visible
            .iter()
            .map(|entry| Arc::clone(&entry.name))
            .collect();
        self.remarks.asking = Some(generation);
        self.remarks.reading = true;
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

            // Phase 1: the rows on screen, so the column fills in without waiting for a big folder.
            let (visible_notes, visible_names_read) = if visible.is_empty() {
                (HashMap::new(), HashSet::new())
            } else {
                let first_dir = dir.clone();
                cx.background_executor()
                    .spawn(async move { read_entries(&first_dir, visible.iter()) })
                    .await
            };
            let installed = this
                .update(cx, |this, cx| {
                    if this.remarks.asking != Some(generation)
                        || !this
                            .model
                            .as_ref()
                            .is_some_and(|model| model.generation == generation)
                    {
                        return false;
                    }
                    this.remarks.sheet = Some(Sheet {
                        generation,
                        names: Arc::new(visible_names_read),
                        notes: Arc::new(visible_notes),
                        complete: false,
                    });
                    this.remarks.scanned = 0;
                    this.remarks.scanned_version = None;
                    this.remarks.scanned_tree = 0;
                    this.remarks.reading = true;
                    log::info!("remark: folder {generation} visible rows ready");
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !installed {
                return;
            }

            // Phase 2: the rest, batched so a huge folder yields between chunks and the sheet fills
            // progressively; complete only after the last batch so sorts and filters don't jump.
            let skip = Arc::new(visible_names);
            let rest_entries = {
                let all = Arc::clone(&entries);
                let skip = Arc::clone(&skip);
                cx.background_executor()
                    .spawn(async move {
                        all.iter()
                            .filter(|entry| !skip.contains(&entry.name))
                            .cloned()
                            .collect::<Vec<Entry>>()
                    })
                    .await
            };
            for chunk in rest_entries.chunks(REMARK_BATCH) {
                let batch: Vec<Entry> = chunk.to_vec();
                let batch_dir = dir.clone();
                let (notes, names) = cx
                    .background_executor()
                    .spawn(async move { read_entries(&batch_dir, batch.iter()) })
                    .await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        if this.remarks.asking != Some(generation) {
                            return false;
                        }
                        if !this
                            .model
                            .as_ref()
                            .is_some_and(|model| model.generation == generation)
                        {
                            return false;
                        }
                        let Some(sheet) = this
                            .remarks
                            .sheet
                            .as_mut()
                            .filter(|sheet| sheet.generation == generation)
                        else {
                            return false;
                        };
                        Arc::make_mut(&mut sheet.notes).extend(notes);
                        let known = Arc::make_mut(&mut sheet.names);
                        for name in names {
                            known.insert(name);
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.remarks.asking != Some(generation) {
                    return;
                }
                if !this
                    .model
                    .as_ref()
                    .is_some_and(|model| model.generation == generation)
                {
                    return;
                }
                let Some(sheet) = this
                    .remarks
                    .sheet
                    .as_mut()
                    .filter(|sheet| sheet.generation == generation)
                else {
                    return;
                };
                sheet.complete = true;
                this.remarks.reading = false;
                this.remarks.asking = None;
                this.remarks.scanned = sheet.names.len();
                this.remarks.scanned_version = Some(version);
                this.remarks.rev += 1;
                log::info!(
                    "remark: folder {generation} read, {} remarks of {} names",
                    sheet.notes.len(),
                    sheet.names.len()
                );
                this.keep_only_visible_after_remark_filter();
                // Sorted or grouped by the remark: the order follows the complete sheet.
                cx.notify();
                this.ensure_sorted(cx);
            });
        }));
    }

    /// Reads the remark of each entry that arrived after the sheet was read. A file moved into the
    /// folder shows its remark without a refresh, and a folder that keeps filling (a download, an
    /// extract) costs one read per new file, not one per listing.
    fn ask_for_newcomers(&mut self, cx: &mut Context<Self>) {
        let Some(model) = &self.model else { return };
        let generation = model.generation;
        let version = model.version;
        let tree = self.tree_revision();
        // The folder's own rows: the plain listing, or the tree's nested rows when folders are
        // expanded. A nested row is named by its path from this folder (`dir.join` reads it the
        // same way), so it is looked up in the sheet and read like any other row. A filtered or
        // searched list is deliberately left out: it is only part of the folder, and dropping the
        // names it doesn't show would throw away remarks the folder still has.
        let entries = self
            .tree_view()
            .unwrap_or_else(|| Arc::clone(&model.entries));
        let count = entries.len();
        if self.remarks.reading
            || (self.remarks.scanned == count
                && self.remarks.scanned_version == Some(version)
                && self.remarks.scanned_tree == tree)
        {
            return;
        }
        let Some(known) = self
            .remarks
            .sheet
            .as_ref()
            .filter(|sheet| sheet.generation == generation && sheet.complete)
            .map(|sheet| Arc::clone(&sheet.names))
        else {
            return;
        };
        // The names are gone through once per listing version, not before every frame. Version
        // changes on a rename or replacement even when the entry count stays the same.
        self.remarks.scanned = count;
        self.remarks.scanned_version = Some(version);
        self.remarks.scanned_tree = tree;
        if count > NEWCOMERS_MAX {
            return;
        }
        let current_names: HashSet<Arc<str>> = entries
            .iter()
            .map(|entry| Arc::clone(&entry.name))
            .collect();
        let removed = known.len() != current_names.len();
        let dir = model.path.clone();
        let mut missing: Vec<(Arc<str>, bool)> = Vec::new();
        for entry in entries.iter() {
            if !known.contains(&entry.name) {
                missing.push((Arc::clone(&entry.name), entry.is_dir_like()));
            }
        }
        // Drop names that left the folder now, even if nothing new arrived.
        if removed || !missing.is_empty() {
            if let Some(sheet) = self
                .remarks
                .sheet
                .as_mut()
                .filter(|sheet| sheet.generation == generation && sheet.complete)
            {
                Arc::make_mut(&mut sheet.names).retain(|name| current_names.contains(name));
                Arc::make_mut(&mut sheet.notes).retain(|name, _| current_names.contains(name));
            }
        }
        if missing.is_empty() {
            if removed {
                self.remarks.rev += 1;
                self.keep_only_visible_after_remark_filter();
                cx.notify();
                self.ensure_sorted(cx);
            }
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
                this.keep_only_visible_after_remark_filter();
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

    /// The entry's remark, for the tip below the pointer (`hover_info.rs`), which shows the whole
    /// of what the Comment column may cut off. Read from the sheet, never from the disk.
    pub(super) fn remark_of(&self, entry: &arke_core::Entry) -> Option<SharedString> {
        let model = self.model.as_ref()?;
        let text = self.remarks.note(&entry.name, model.generation)?;
        (!text.is_empty()).then(|| SharedString::from(text.to_string()))
    }

    /// Updates only `paths` that are entries of the folder on screen after a remark was saved,
    /// cleared or imported. This replaces posting F5 to every visible Arke window: other folders
    /// read fresh remarks when they are opened or refreshed.
    pub(super) fn remarks_changed(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(model) = &self.model else { return };
        let dir = model.path.clone();
        let generation = model.generation;
        let Some(sheet) = self
            .remarks
            .sheet
            .as_ref()
            .filter(|sheet| sheet.generation == generation)
        else {
            return;
        };
        if !sheet.complete {
            // The sheet is still filling from disk: start over so it reads the just-written values.
            self.forget_remarks(cx);
            return;
        }
        let mut targets: Vec<(Arc<str>, PathBuf)> = Vec::new();
        for path in paths {
            // A row of the folder on screen: an entry of it, or a nested row of the tree, which
            // is named by its path from this folder. `dir.join(rel)` reads it the same way.
            if let Some(rel) = row_name(&path, &dir) {
                targets.push((rel, path));
            }
        }
        if targets.is_empty() {
            return;
        }
        self.remarks.patch_task = Some(cx.spawn(async move |this, cx| {
            let updates = cx
                .background_executor()
                .spawn(async move {
                    let mut found = Vec::with_capacity(targets.len());
                    for (name, path) in targets {
                        let is_dir = path.is_dir();
                        let text = read_comment(&path, is_dir).unwrap_or_default();
                        let text = if text.is_empty() {
                            None
                        } else {
                            Some(Arc::<str>::from(text))
                        };
                        found.push((name, text));
                    }
                    found
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.remarks.reading {
                    return;
                }
                let Some(sheet) = this
                    .remarks
                    .sheet
                    .as_mut()
                    .filter(|sheet| sheet.generation == generation && sheet.complete)
                else {
                    return;
                };
                let notes = Arc::make_mut(&mut sheet.notes);
                let mut changed = false;
                for (name, text) in updates {
                    let old = notes.get(&name).cloned();
                    match text {
                        Some(text) => {
                            if old.as_deref() != Some(&text) {
                                notes.insert(name, text);
                                changed = true;
                            }
                        }
                        None => {
                            if notes.remove(&name).is_some() {
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    this.remarks.rev += 1;
                    this.keep_only_visible_after_remark_filter();
                    this.ensure_sorted(cx);
                }
                cx.notify();
            });
        }));
    }

    /// Which remark filter is on (`All` when off).
    pub(super) fn remark_filter(&self) -> RemarkFilter {
        self.remarks.filter
    }

    /// Whether a remark filter is on.
    #[allow(
        dead_code,
        reason = "kept with the rest of the feature's surface; 0.15.1 has no caller yet"
    )]
    pub(super) fn remark_filter_active(&self) -> bool {
        self.remarks.filter != RemarkFilter::All
    }

    /// A view of `base` cut down by the remark filter. Drawing calls this every frame; it reads
    /// the sheet in memory and reuses the last result.
    pub(super) fn remark_filtered(&self, base: Arc<Vec<Entry>>) -> Arc<Vec<Entry>> {
        let Some(model) = &self.model else {
            return base;
        };
        self.remarks
            .filtered(base, model.generation, model.version, self.remarks.filter)
    }

    /// Whether the filter panel should offer the remark choices: not while global search results
    /// stand in for the folder list (`view` doesn't draw those).
    pub(super) fn can_filter_by_remark(&self) -> bool {
        !self.search.mode && !self.search.global
    }

    /// "Has remark" / "No remark": a toggle chip of the filter panel, mutually exclusive; clicking
    /// the one that is on turns the remark filter off. Kept here with the rest of the feature so
    /// upstream's `filters.rs` only calls it.
    pub(super) fn remark_choice(
        &self,
        choice: RemarkFilter,
        at: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.remark_filter() == choice;
        let (id, label) = match choice {
            RemarkFilter::Has => ("filter-remark-has", t!("filter.has_remark").into_owned()),
            RemarkFilter::None => ("filter-remark-none", t!("filter.no_remark").into_owned()),
            RemarkFilter::All => return div().into_any_element(),
        };
        div()
            .id(id)
            .a11y(gpui::Role::Button, label.clone())
            .aria_toggled(crate::a11y::toggled(active))
            .when(at, gpui::StatefulInteractiveElement::aria_active_descendant)
            .flex_none()
            .h(crate::theme::h_ctl_md())
            .px(crate::theme::s_12())
            .flex()
            .items_center()
            .rounded(crate::theme::r_8())
            .border_1()
            .cursor_pointer()
            .text_size(crate::theme::fs_12())
            .text_color(crate::theme::text())
            .whitespace_nowrap()
            .border_color(if active {
                crate::theme::clear()
            } else {
                crate::theme::line_strong()
            })
            .when(at, |d| d.shadow(crate::theme::focus_ring()))
            .when(active, |d| d.bg(crate::theme::signal_wash()))
            .when(!active, |d| {
                d.bg(crate::theme::wash())
                    .hover(|s| s.bg(crate::theme::wash_strong()))
            })
            .child(label)
            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                this.panel.cursor = PanelItem::Remark(choice);
                this.toggle_remark_filter(choice, cx);
            }))
            .into_any_element()
    }

    /// A new sheet or top-up can move items out of the filtered view: keep only visible items
    /// selected, as a text filter result does.
    fn keep_only_visible_after_remark_filter(&mut self) {
        if self.remarks.filter == RemarkFilter::All {
            return;
        }
        if let Some(view) = self.view() {
            self.selection.retain_visible(&view);
            self.press.on_release = None;
        }
        self.resolve_cursor();
    }

    /// Turns one remark filter on, or off when it is already the one on (`All` always turns it off).
    pub(super) fn toggle_remark_filter(&mut self, filter: RemarkFilter, cx: &mut Context<Self>) {
        let next = if filter == RemarkFilter::All || self.remarks.filter == filter {
            RemarkFilter::All
        } else {
            filter
        };
        self.set_remark_filter(next, cx);
    }

    /// Sets the remark filter and keeps only visible items selected. Never touches the disk: the
    /// sheet is asked for in the background (`ensure_remarks`), and the filtered view is rebuilt
    /// from memory once it arrives.
    pub(super) fn set_remark_filter(&mut self, filter: RemarkFilter, cx: &mut Context<Self>) {
        if self.remarks.filter == filter {
            return;
        }
        self.remarks.filter = filter;
        self.remarks.view.replace(None);
        self.ensure_remarks(cx);
        self.keep_only_visible_after_remark_filter();
        cx.notify();
    }

    /// Writes `text` as the remark of `path`, or clears it when `text` is empty: the one place the
    /// editor's save goes through. A folder's remark is its `desktop.ini` InfoTip; a file's is the
    /// Comment property in its own stream, with the fallback JSON when the file can't hold one.
    pub(super) fn save_comment(path: &Path, is_dir: bool, text: &str) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            return if is_dir {
                clear_folder_comment(path)
            } else {
                clear_file_comment(path)
            };
        }
        if is_dir {
            write_folder_comment(path, text)
        } else {
            write_file_comment(path, text).map(|_| ())
        }
    }

    /// 多选保存：后台逐项写入同一段备注，写完刷新窗口并报告成功/失败条数。
    /// 单条保存仍走原来的同步路径；这里避免多选时在界面线程逐项写盘。
    pub(crate) fn start_saving_remarks(
        &self,
        targets: Vec<(PathBuf, bool)>,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let tx = self.events_tx.clone();
        spawn_thread("remark-save", move || {
            let mut saved = 0usize;
            let mut failed = 0usize;
            let mut first_error: Option<String> = None;
            for (path, is_dir) in &targets {
                match Self::save_comment(path, *is_dir, &text) {
                    Ok(()) => saved += 1,
                    Err(error) => {
                        failed += 1;
                        if first_error.is_none() {
                            first_error = Some(format!("{}: {error}", path.display()));
                        }
                    }
                }
            }
            if saved > 0 {
                let paths: Vec<PathBuf> = targets.iter().map(|(path, _)| path.clone()).collect();
                let _ = tx.send(AppEvent::RemarksChanged { paths });
            }
            if failed > 0 {
                let error = first_error.unwrap_or_default();
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "remark.save_partial",
                    saved = saved,
                    failed = failed,
                    error = error
                )
                .into_owned())));
            } else {
                let _ = tx.send(AppEvent::Notice(Ok(
                    t!("remark.saved_many", count = saved).into_owned()
                )));
            }
        });
        cx.notify();
    }

    /// A remark was just written: the sheet on screen no longer matches the disk, so it goes and
    /// the next frame reads the folder again (`ensure_remarks`).
    pub(super) fn forget_remarks(&mut self, cx: &mut Context<Self>) {
        self.remarks.sheet = None;
        self.remarks.asking = None;
        self.remarks.scanned = 0;
        self.remarks.scanned_version = None;
        self.remarks.scanned_tree = 0;
        self.remarks.reading = false;
        self.remarks.view.replace(None);
        self.ensure_remarks(cx);
    }

    /// Asks before clearing the remarks of `targets`. The dialog runs a background clear only
    /// after its confirm button: the original remarks are backed up to a JSON file first, and
    /// only when that backup is safely on disk is anything removed. Nothing here touches the disk.
    pub(crate) fn ask_clear_remarks(
        &mut self,
        targets: &[(PathBuf, bool)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        let body = match targets {
            [(path, _)] => {
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                t!("confirm.clear_remark_one", name = name).into_owned()
            }
            many => t!(
                "confirm.clear_remark_many",
                count = arke_core::format::format_count(many.len())
            )
            .into_owned(),
        };
        self.ask(
            t!("confirm.clear_remark_title").into_owned(),
            body,
            t!("confirm.clear_remark_ok").into_owned(),
            true,
            ConfirmAction::ClearRemarks {
                targets: targets.to_vec(),
            },
            window,
            cx,
        );
    }

    /// Runs the clear on a background thread once the dialog is confirmed. The backup is written
    /// first; the folder and files are changed only if it succeeded. When any remark was removed,
    /// the current window updates only the changed paths instead of sending F5 to every window.
    pub(crate) fn start_clearing_remarks(
        &self,
        targets: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        let tx = self.events_tx.clone();
        spawn_thread("remark-clear", move || match clear_remarks(&targets) {
            Ok(outcome) => {
                if outcome.cleared > 0 {
                    let paths: Vec<PathBuf> =
                        targets.iter().map(|(path, _)| path.clone()).collect();
                    let _ = tx.send(AppEvent::RemarksChanged { paths });
                }
                let count = outcome.cleared;
                let failed = outcome.failed;
                let backup_path = outcome.backup;
                let backup = backup_path
                    .as_ref()
                    .map_or_else(String::new, |path| path.display().to_string());
                if failed > 0 {
                    let _ = tx.send(AppEvent::Notice(Err(t!(
                        "remark.clear_partial",
                        cleared = count,
                        failed = failed,
                        path = backup
                    )
                    .into_owned())));
                } else if count == 0 {
                    let _ = tx.send(AppEvent::Notice(Ok(t!("remark.none_cleared").into_owned())));
                } else if let Some(path) = backup_path {
                    let message = t!("remark.cleared", count = count, path = backup).into_owned();
                    let _ = tx.send(AppEvent::NoticeAt { message, path });
                } else {
                    let _ = tx.send(AppEvent::Notice(Ok(t!(
                        "remark.cleared",
                        count = count,
                        path = backup
                    )
                    .into_owned())));
                }
            }
            Err(error) => {
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "remark.clear_failed",
                    error = error
                )
                .into_owned())));
            }
        });
        cx.notify();
    }

    /// Exports every known remark to a CSV in Downloads (or the user profile when there is no
    /// Downloads place). The two FolderNote JSON stores are read in full on a background thread
    /// and merged with the current folder's remark sheet, which catches native remarks that were
    /// not written through FolderNote. Read-only: no remark or file property is changed.
    pub(crate) fn export_remarks_table(&self, cx: &mut Context<Self>) {
        let Some(folder) = self.preferred_output_folder() else {
            let _ = self.events_tx.send(AppEvent::Notice(Err(
                t!("remark.export_no_folder").into_owned()
            )));
            cx.notify();
            return;
        };
        let stem = match self.services.shell.local_parts(SystemTime::now()) {
            Some([year, month, day, ..]) => t!(
                "remark.export_stem_dated",
                date = format!("{year}-{month:02}-{day:02}")
            )
            .into_owned(),
            None => t!("remark.export_stem").into_owned(),
        };
        let current = self.current_remarks_snapshot();
        let tx = self.events_tx.clone();
        spawn_thread("remark-export", move || {
            match export_remarks_csv(&folder, &stem, &current) {
                Ok((count, path)) => {
                    let message = t!(
                        "remark.exported",
                        count = count,
                        path = path.display().to_string()
                    )
                    .into_owned();
                    let _ = tx.send(AppEvent::NoticeAt { message, path });
                }
                Err(error) => {
                    let _ = tx.send(AppEvent::Notice(Err(t!(
                        "remark.export_failed",
                        error = error
                    )
                    .into_owned())));
                }
            }
        });
        cx.notify();
    }

    /// The remarks already in memory for the folder on screen, as full paths. Used by the export
    /// so native remarks written outside FolderNote still make it into the table.
    fn current_remarks_snapshot(&self) -> Vec<(PathBuf, String)> {
        let Some(model) = &self.model else {
            return Vec::new();
        };
        let Some(notes) = self.comment_map() else {
            return Vec::new();
        };
        notes
            .iter()
            .filter(|(_, text)| !text.is_empty())
            .map(|(name, text)| (model.path.join(name.as_ref()), text.to_string()))
            .collect()
    }

    /// Downloads for exports and for the import picker's starting folder; the profile when there
    /// is no Downloads place.
    fn preferred_output_folder(&self) -> Option<PathBuf> {
        self.places
            .iter()
            .find(|place| matches!(place.kind, PlaceKind::Folder(KnownFolder::Downloads)))
            .or_else(|| {
                self.places
                    .iter()
                    .find(|place| matches!(place.kind, PlaceKind::Folder(KnownFolder::Profile)))
            })
            .map(|place| place.path.clone())
    }

    /// Opens the system file picker for a CSV remarks table. Once a file is chosen, it is parsed
    /// and compared with the paths on disk on a background thread; the next frame shows the
    /// counts dialog (`poll_remark_import`). Cancelling the picker does nothing.
    pub(crate) fn choose_remark_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = PickRequest {
            folders: false,
            title: t!("remark.import_pick_title").into_owned(),
            filter_name: t!("remark.import_filter").into_owned(),
            patterns: "*.csv".to_owned(),
            folder: self.preferred_output_folder(),
        };
        let shell = Arc::clone(&self.services.shell);
        let owner = Self::owner_from(window);
        let (tx, rx) = flume::bounded(1);
        spawn_thread("remark-import-pick", move || {
            let result = match shell.pick_file(&request, owner) {
                Ok(Some(path)) => prepare_remark_import(&path),
                Ok(None) => return,
                Err(error) => Err(error.to_string()),
            };
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    this.remarks.import_pending = Some(result);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Opens the import dialog once the picked table has been parsed, when no other dialog is
    /// showing. Called during render, since the dialog takes focus.
    pub(super) fn poll_remark_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.remarks.import_pending.is_none() || self.confirm_dialog.is_open() {
            return;
        }
        let Some(result) = self.remarks.import_pending.take() else {
            return;
        };
        match result {
            Ok(preview) => {
                let file = preview.csv.file_name().map_or_else(
                    || preview.csv.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                let body = t!(
                    "remark.import_body",
                    file = file,
                    added = preview.added,
                    changed = preview.changed,
                    unchanged = preview.unchanged,
                    missing = preview.missing
                )
                .into_owned();
                self.ask_with_between(
                    t!("remark.import_title").into_owned(),
                    body,
                    t!("remark.import_fill").into_owned(),
                    t!("remark.import_overwrite").into_owned(),
                    false,
                    ConfirmAction::ImportRemarks {
                        preview: Box::new(preview),
                    },
                    window,
                    cx,
                );
            }
            Err(error) => {
                let _ = self.events_tx.send(AppEvent::Notice(Err(t!(
                    "remark.import_failed",
                    error = error
                )
                .into_owned())));
                cx.notify();
            }
        }
    }

    /// Applies the import after the dialog's Overwrite or Fill button. The current remarks of the
    /// affected paths are backed up first; only then are the files, folders and fallback stores
    /// written. Runs on a background thread and updates the current window's changed paths only.
    pub(crate) fn start_importing_remarks(
        &self,
        preview: RemarkImportPreview,
        mode: RemarkImportMode,
        cx: &mut Context<Self>,
    ) {
        let tx = self.events_tx.clone();
        spawn_thread("remark-import", move || {
            match apply_remark_import(&preview, mode) {
                Ok(outcome) => {
                    if outcome.written > 0 {
                        let _ = tx.send(AppEvent::RemarksChanged {
                            paths: outcome.touched,
                        });
                    }
                    let written = outcome.written;
                    let failed = outcome.failed;
                    let kept = outcome.kept;
                    let missing = outcome.missing;
                    let backup_path = outcome.backup;
                    let backup = backup_path.display().to_string();
                    if failed > 0 {
                        let _ = tx.send(AppEvent::Notice(Err(t!(
                            "remark.import_partial",
                            written = written,
                            failed = failed,
                            kept = kept,
                            missing = missing,
                            path = backup
                        )
                        .into_owned())));
                    } else {
                        let message = t!(
                            "remark.imported",
                            written = written,
                            kept = kept,
                            missing = missing,
                            path = backup
                        )
                        .into_owned();
                        let _ = tx.send(AppEvent::NoticeAt {
                            message,
                            path: backup_path,
                        });
                    }
                }
                Err(error) => {
                    let _ = tx.send(AppEvent::Notice(Err(t!(
                        "remark.import_failed",
                        error = error
                    )
                    .into_owned())));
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

/// `path` as a row of the folder `dir` names it: an entry's own name for a direct child, or the
/// path from `dir` for a nested row of the tree (`QQ\ChatLog`), which is how the sheet keys it.
/// `None` when `path` is not inside `dir`. Compared by components first, then by text, because the
/// drive letter can be spelled in either case on Windows.
pub(super) fn row_name(path: &Path, dir: &Path) -> Option<Arc<str>> {
    if let Ok(rel) = path.strip_prefix(dir) {
        let rel = rel.to_string_lossy().into_owned();
        return (!rel.is_empty()).then(|| Arc::from(rel));
    }
    let full = path.to_string_lossy();
    let mut prefix = dir.to_string_lossy().into_owned();
    if !prefix.ends_with(std::path::MAIN_SEPARATOR) {
        prefix.push(std::path::MAIN_SEPARATOR);
    }
    if !full.get(..prefix.len())?.eq_ignore_ascii_case(&prefix) {
        return None;
    }
    let rel = full.get(prefix.len()..)?;
    (!rel.is_empty()).then(|| Arc::from(rel))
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
        // Even a burst of fresh paths stays bounded: the cache is for one properties window at a
        // time, so dropping it is cheaper than letting it grow past the cap.
        if guard.len() > 4096 {
            guard.clear();
        }
    }
    text
}

/// Drops the properties window's short cache for paths whose remark was just cleared.
fn forget_comment_cache(paths: &[PathBuf]) {
    let Some(cache) = CACHE.get() else {
        return;
    };
    let mut guard = cache.lock();
    for path in paths {
        guard.remove(&path.to_string_lossy().to_lowercase());
    }
}

/// Reads the remarks of `entries` in one folder, and the names it covered. Runs on a background
/// thread, so the sheet is ready before a row needs it.
fn read_entries<'a>(dir: &Path, entries: impl IntoIterator<Item = &'a Entry>) -> (Notes, Names) {
    let mut notes = HashMap::new();
    let mut names = HashSet::new();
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
    locate_comment(path, is_dir).map(|(text, _)| text)
}

/// The readable remark of `path` and the store it came from, in the same priority as
/// [`read_comment`].
fn locate_comment(path: &Path, is_dir: bool) -> Option<(String, RemarkSource)> {
    if is_dir {
        let value = match fs::read(path.join("desktop.ini")) {
            Ok(bytes) => parse_infotip(&decode_ini(&bytes)),
            Err(_) => String::new(),
        };
        if !value.is_empty() && looks_encoded(&value) {
            return fallback_note_with_source(path);
        }
        if !value.is_empty() {
            return Some((value, RemarkSource::DesktopIni));
        }
        return fallback_note_with_source(path);
    }
    if let Some(bytes) = read_ads(path, "\u{5}SummaryInformation")
        && let Some(comment) = parse_summary_comment(&bytes)
        && !comment.is_empty()
    {
        return Some((comment, RemarkSource::SummaryInformation));
    }
    if let Some(bytes) = read_ads(path, "FolderNoteComment")
        && let Ok(text) = String::from_utf8(bytes)
    {
        let text = text.trim_matches('\0').trim().to_owned();
        if !text.is_empty() {
            return Some((text, RemarkSource::FolderNoteComment));
        }
    }
    fallback_note_with_source(path)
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
    notes: HashMap<String, (String, RemarkSource)>,
}

/// FolderNote's two fallback stores, history first (the newer record).
fn fallback_files() -> Option<[PathBuf; 2]> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let dir = Path::new(&local).join("FolderNote");
    Some([dir.join("note-history.json"), dir.join("file-notes.json")])
}

fn fallback_note_with_source(path: &Path) -> Option<(String, RemarkSource)> {
    let files = fallback_files()?;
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
        load_note_map(&files[1], RemarkSource::FileNotesJson, &mut notes);
        load_note_map(&files[0], RemarkSource::NoteHistoryJson, &mut notes);
        guard.notes = notes;
        guard.stamp = stamp;
    }
    let key = path.to_string_lossy().to_lowercase();
    guard
        .notes
        .get(&key)
        .filter(|(text, _)| !text.is_empty())
        .cloned()
}

/// Drops the fallback store after Arke changed its files, so the next read sees the cleared
/// notes rather than the cached ones.
fn forget_fallback_cache() {
    if let Some(store) = STORE.get() {
        let mut guard = store.lock();
        guard.stamp = [None, None];
        guard.notes.clear();
    }
}

fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((meta.len(), modified))
}

fn load_note_map(
    file: &Path,
    source: RemarkSource,
    out: &mut HashMap<String, (String, RemarkSource)>,
) {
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
            out.insert(path.to_lowercase(), (note.to_owned(), source));
        }
    }
}

/// Clears the remarks of `targets`, on a background thread. Every original remark is collected
/// and written to a backup file first; nothing is removed unless that file was written whole.
fn clear_remarks(targets: &[(PathBuf, bool)]) -> Result<ClearOutcome, String> {
    let mut items = Vec::new();
    for (path, _) in targets {
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        let is_dir = meta.is_dir();
        if let Some((remark, source)) = locate_comment(path, is_dir) {
            items.push(ClearItem {
                path: path.clone(),
                is_dir,
                remark,
                source,
            });
        }
    }
    if items.is_empty() {
        return Ok(ClearOutcome {
            cleared: 0,
            failed: 0,
            backup: None,
        });
    }
    let stamp = utc_stamp(SystemTime::now());
    let backup = write_backup("remark-clear", "remark-clear", &items, &stamp)?;
    let keys: Vec<String> = items
        .iter()
        .map(|item| item.path.to_string_lossy().to_lowercase())
        .collect();
    if let Err(error) = remove_from_fallback_stores(&keys) {
        return Err(format!("{error} (backup: {})", backup.display()));
    }
    forget_fallback_cache();

    let mut cleared = 0usize;
    let mut failed = 0usize;
    let mut errors = Vec::new();
    for item in &items {
        let cleared_one = if item.is_dir {
            clear_folder_comment(&item.path)
        } else {
            clear_file_comment(&item.path)
        }
        .and_then(|()| {
            if locate_comment(&item.path, item.is_dir).is_some() {
                Err("the remark is still present after clearing".to_owned())
            } else {
                Ok(())
            }
        });
        match cleared_one {
            Ok(()) => cleared += 1,
            Err(error) => {
                failed += 1;
                errors.push(format!("{}: {error}", item.path.display()));
            }
        }
    }
    let paths: Vec<PathBuf> = items.iter().map(|item| item.path.clone()).collect();
    forget_comment_cache(&paths);
    if !errors.is_empty() {
        log::warn!("remark clear: {failed} failed: {}", errors.join("; "));
    }
    Ok(ClearOutcome {
        cleared,
        failed,
        backup: Some(backup),
    })
}

/// Writes a backup (clear or import) beside Arke's settings (`%APPDATA%\Arke\remark-backups`) and
/// reports success only after the whole file was flushed and renamed into place.
fn write_backup(
    kind: &'static str,
    prefix: &str,
    items: &[ClearItem],
    stamp: &Stamp,
) -> Result<PathBuf, String> {
    let dir = crate::paths::roaming_file("remark-backups")
        .ok_or_else(|| "no roaming folder for the remark backup".to_owned())?;
    fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let backup = unique_backup_path(&dir, prefix, &stamp.file)?;
    let entries: Vec<ClearBackupEntry> = items
        .iter()
        .map(|item| ClearBackupEntry {
            path: item.path.to_string_lossy().into_owned(),
            kind: if item.is_dir { "folder" } else { "file" },
            remark: item.remark.clone(),
            source: item.source.as_str(),
            time: stamp.iso.clone(),
        })
        .collect();
    let backup_doc = ClearBackup {
        version: 1,
        kind,
        created_at: stamp.iso.clone(),
        entries,
    };
    let bytes = serde_json::to_vec_pretty(&backup_doc)
        .map_err(|error| format!("could not encode the backup: {error}"))?;
    let tmp = backup.with_extension("json.tmp");
    if let Err(error) = arke_core::fs::replace_file(&backup, &tmp, &bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {}: {error}", backup.display()));
    }
    let written = fs::metadata(&backup)
        .map_err(|error| format!("could not verify {}: {error}", backup.display()))?;
    if written.len() == 0 {
        return Err(format!("{} is empty", backup.display()));
    }
    prune_old_backups(&dir, &backup);
    Ok(backup)
}

/// 备份写完并确认成功后才清理：只保留最近 50 份清除/导入备份，超过的按时间从旧到新删。
/// 和备份在同一个后台线程里跑；删除失败只记日志，不影响本次备份。
fn prune_old_backups(dir: &Path, keep_path: &Path) {
    const KEEP: usize = 50;
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, std::time::SystemTime, String)> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("remark-clear-") || name.starts_with("remark-import-"))
                || !name.ends_with(".json")
                || !entry.file_type().ok()?.is_file()
            {
                return None;
            }
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Some((entry.path(), modified, name))
        })
        .collect();
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
    let mut kept = 0usize;
    for (path, _, _) in files {
        if kept < KEEP || path == keep_path {
            kept += 1;
        } else if let Err(error) = fs::remove_file(&path) {
            log::warn!("remark backup prune: {}: {error}", path.display());
        }
    }
}

fn unique_backup_path(dir: &Path, prefix: &str, stamp: &str) -> Result<PathBuf, String> {
    for n in 0..1000 {
        let name = if n == 0 {
            format!("{prefix}-{stamp}.json")
        } else {
            format!("{prefix}-{stamp}-{n}.json")
        };
        let path = dir.join(name);
        if !path.exists() {
            return Ok(path);
        }
    }
    Err("could not pick a free remark backup file name".to_owned())
}

/// Removes the fallback entries of the cleared paths from both of FolderNote's JSON stores. A
/// store that isn't there is skipped; a damaged one stops the clear before any file is touched.
fn remove_from_fallback_stores(keys: &[String]) -> Result<bool, String> {
    let Some(files) = fallback_files() else {
        return Ok(false);
    };
    let keys: HashSet<String> = keys.iter().cloned().collect();
    let mut changed = false;
    for file in &files {
        if remove_keys_from_store(file, &keys)? {
            changed = true;
        }
    }
    Ok(changed)
}

fn remove_keys_from_store(file: &Path, keys: &HashSet<String>) -> Result<bool, String> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("{}: {error}", file.display())),
    };
    let bytes = bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(bytes.as_slice());
    let text = std::str::from_utf8(bytes)
        .map_err(|error| format!("{} is not UTF-8: {error}", file.display()))?;
    if text.trim().is_empty() {
        return Ok(false);
    }
    let mut value: serde_json::Value = serde_json::from_str(text)
        .map_err(|error| format!("{} is not valid JSON: {error}", file.display()))?;
    let Some(map) = value.as_object_mut() else {
        return Err(format!("{} is not a JSON object", file.display()));
    };
    let before = map.len();
    map.retain(|key, _| !keys.contains(&key.to_lowercase()));
    if map.len() == before {
        return Ok(false);
    }
    let json = serde_json::to_vec(&value)
        .map_err(|error| format!("could not encode {}: {error}", file.display()))?;
    let tmp = file.with_extension("json.ayu.tmp");
    if let Err(error) = arke_core::fs::replace_file(file, &tmp, json) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {}: {error}", file.display()));
    }
    Ok(true)
}

fn clear_folder_comment(folder: &Path) -> Result<(), String> {
    let ini = folder.join("desktop.ini");
    let bytes = match fs::read(&ini) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("desktop.ini: {error}")),
    };
    let (lines, changed) = remove_infotip_from_ini(&decode_ini(&bytes));
    if !changed {
        return Ok(());
    }
    if lines.is_empty() {
        #[cfg(windows)]
        arke_platform::windows::streams::make_writable(&ini)
            .map_err(|error| format!("desktop.ini: {error}"))?;
        match fs::remove_file(&ini) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("desktop.ini: {error}")),
        }
        return Ok(());
    }
    let mut body = lines.join("\r\n");
    body.push_str("\r\n");
    let mut encoded = Vec::with_capacity(2 + body.len() * 2);
    encoded.extend_from_slice(&[0xFF, 0xFE]);
    for unit in body.encode_utf16() {
        encoded.extend_from_slice(&unit.to_le_bytes());
    }
    #[cfg(windows)]
    arke_platform::windows::streams::make_writable(&ini)
        .map_err(|error| format!("desktop.ini: {error}"))?;
    let tmp = ini.with_file_name("desktop.ini.ayu.tmp");
    if let Err(error) = arke_core::fs::replace_file(&ini, &tmp, &encoded) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("desktop.ini: {error}"));
    }
    #[cfg(windows)]
    arke_platform::windows::streams::set_hidden_system(&ini)
        .map_err(|error| format!("desktop.ini: {error}"))?;
    Ok(())
}

/// Removes every `InfoTip` line from a `desktop.ini`, keeping every other key, section and note.
/// Returns the remaining lines and whether anything was removed.
fn remove_infotip_from_ini(text: &str) -> (Vec<String>, bool) {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut root: Vec<String> = Vec::new();
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<usize> = None;
    for line in normalized.split('\n') {
        let trimmed = line.trim();
        if trimmed.len() >= 2 && trimmed.starts_with('[') && trimmed.ends_with(']') {
            sections.push((trimmed[1..trimmed.len() - 1].trim().to_owned(), Vec::new()));
            current = Some(sections.len() - 1);
            continue;
        }
        match current {
            Some(ix) => sections[ix].1.push(line.to_owned()),
            None => root.push(line.to_owned()),
        }
    }
    let mut changed = false;
    {
        let mut strip = |lines: &mut Vec<String>| {
            let before = lines.len();
            lines.retain(|line| !is_infotip_line(line));
            if lines.len() != before {
                changed = true;
            }
        };
        strip(&mut root);
        for (_, lines) in &mut sections {
            strip(lines);
        }
    }
    if !changed {
        return (Vec::new(), false);
    }
    sections.retain(|(_, lines)| has_ini_content(lines));
    let mut out: Vec<String> = root
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .collect();
    for (name, lines) in sections {
        out.push(format!("[{name}]"));
        out.extend(lines);
    }
    while out.last().is_some_and(|line| line.trim().is_empty()) {
        out.pop();
    }
    (out, true)
}

fn is_infotip_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.starts_with(';') || trimmed.starts_with('#') {
        return false;
    }
    let Some((key, _)) = trimmed.split_once('=') else {
        return false;
    };
    key.trim().eq_ignore_ascii_case("InfoTip")
}

fn has_ini_content(lines: &[String]) -> bool {
    lines.iter().any(|line| {
        let trimmed = line.trim();
        !trimmed.is_empty() && !trimmed.starts_with(';') && !trimmed.starts_with('#')
    })
}

fn clear_file_comment(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        if read_ads(path, "\u{5}SummaryInformation").is_some() {
            arke_platform::windows::streams::clear_summary_comment(path)
                .map_err(|error| format!("SummaryInformation: {error}"))?;
        }
        arke_platform::windows::streams::remove_ads(path, "FolderNoteComment")
            .map_err(|error| format!("FolderNoteComment: {error}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("file remarks are cleared through Windows only".to_owned())
    }
}

/// The UTC time for a backup entry and its file name, without pulling in a date library.
fn utc_stamp(now: SystemTime) -> Stamp {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let millis = since.subsec_millis();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    Stamp {
        iso: format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
        ),
        file: format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{millis:03}"),
    }
}

/// Days since 1970-01-01 to a civil (year, month, day), by Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

/// The exported table's fixed header, `路径,备注`, spelled as escapes so no UI text is hard-coded
/// in the source; the format stays the same in every language.
const CSV_HEADER: &str = "\u{8DEF}\u{5F84},\u{5907}\u{6CE8}";

/// Writes the table to a uniquely named CSV under `folder`. `current` holds the folder on screen,
/// which wins over the stored records for the same path.
fn export_remarks_csv(
    folder: &Path,
    stem: &str,
    current: &[(PathBuf, String)],
) -> Result<(usize, PathBuf), String> {
    let entries = collect_export_entries(current)?;
    let bytes = render_remarks_csv(&entries);
    let name = arke_core::path::unique_file_name(stem, "csv", |name| folder.join(name).exists());
    let path = folder.join(name);
    let tmp = path.with_extension("csv.ayu.tmp");
    if let Err(error) = arke_core::fs::replace_file(&path, &tmp, &bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {error}", path.display()));
    }
    Ok((entries.len(), path))
}

/// Merges both FolderNote stores (history over file-notes) and the current folder's remarks into
/// one case-insensitively deduplicated list, sorted by path.
fn collect_export_entries(current: &[(PathBuf, String)]) -> Result<Vec<(String, String)>, String> {
    let mut by_key: HashMap<String, (String, String)> = HashMap::new();
    if let Some(files) = fallback_files() {
        load_export_map(&files[1], &mut by_key)?;
        load_export_map(&files[0], &mut by_key)?;
    }
    for (path, remark) in current {
        if remark.is_empty() {
            continue;
        }
        let path = path.to_string_lossy().into_owned();
        by_key.insert(path.to_lowercase(), (path, remark.clone()));
    }
    let mut entries: Vec<(String, String)> = by_key.into_values().collect();
    entries.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    Ok(entries)
}

/// Reads one fallback JSON store into the export map. Missing stores are skipped; a damaged one
/// stops the export so the table is never silently short.
fn load_export_map(file: &Path, out: &mut HashMap<String, (String, String)>) -> Result<(), String> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{}: {error}", file.display())),
    };
    let bytes = bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(bytes.as_slice());
    let text = std::str::from_utf8(bytes)
        .map_err(|error| format!("{} is not UTF-8: {error}", file.display()))?;
    if text.trim().is_empty() {
        return Ok(());
    }
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|error| format!("{} is not valid JSON: {error}", file.display()))?;
    let Some(map) = value.as_object() else {
        return Err(format!("{} is not a JSON object", file.display()));
    };
    for (path, note) in map {
        if let Some(note) = note.as_str()
            && !note.is_empty()
        {
            out.insert(path.to_lowercase(), (path.clone(), note.to_owned()));
        }
    }
    Ok(())
}

/// UTF-8 BOM, then `路径,备注`, then one CRLF row per remark. Fields with commas, quotes, line
/// breaks or edge whitespace are quoted as RFC 4180 asks.
fn render_remarks_csv(entries: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    out.extend_from_slice(CSV_HEADER.as_bytes());
    out.extend_from_slice(b"\r\n");
    for (path, remark) in entries {
        out.extend_from_slice(csv_field(path).as_bytes());
        out.push(b',');
        out.extend_from_slice(csv_field(remark).as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn csv_field(text: &str) -> String {
    let needs_quotes = text.contains(',')
        || text.contains('"')
        || text.contains('\n')
        || text.contains('\r')
        || text.starts_with(' ')
        || text.starts_with('\t')
        || text.ends_with(' ')
        || text.ends_with('\t');
    if !needs_quotes {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// The fixed column names of the remarks table; kept as escapes for the same reason as the
/// header. Extra columns after these are ignored when importing.
const CSV_PATH_COL: &str = "\u{8DEF}\u{5F84}";
const CSV_REMARK_COL: &str = "\u{5907}\u{6CE8}";

/// Reads a CSV table and checks every path on disk, counting what importing it would add, change,
/// leave the same, or miss. Runs on a background thread.
fn prepare_remark_import(csv: &Path) -> Result<RemarkImportPreview, String> {
    let bytes = fs::read(csv).map_err(|error| format!("{}: {error}", csv.display()))?;
    let text = decode_import_text(&bytes)?;
    let rows = parse_import_rows(&text)?;
    let mut by_key: HashMap<String, (String, String)> = HashMap::new();
    for (path, remark) in rows {
        by_key.insert(path.to_lowercase(), (path, remark));
    }
    if by_key.is_empty() {
        return Err("the table has no remarks to import".to_owned());
    }
    let mut ordered: Vec<(String, String)> = by_key.into_values().collect();
    ordered.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut entries = Vec::new();
    let mut added = 0usize;
    let mut changed = 0usize;
    let mut unchanged = 0usize;
    let mut missing = 0usize;
    for (path, remark) in ordered {
        let path = PathBuf::from(path);
        let Ok(meta) = fs::metadata(&path) else {
            missing += 1;
            continue;
        };
        let is_dir = meta.is_dir();
        let existing = locate_comment(&path, is_dir);
        match &existing {
            None => added += 1,
            Some((text, _)) if text == &remark => unchanged += 1,
            Some(_) => changed += 1,
        }
        entries.push(RemarkImportEntry {
            path,
            is_dir,
            remark,
            existing,
        });
    }
    if entries.is_empty() {
        return Err(format!(
            "no paths in the table exist on disk ({missing} missing)"
        ));
    }
    Ok(RemarkImportPreview {
        csv: csv.to_path_buf(),
        entries,
        added,
        changed,
        unchanged,
        missing,
    })
}

fn decode_import_text(bytes: &[u8]) -> Result<String, String> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Err("the CSV must be UTF-8, not UTF-16".to_owned());
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|error| format!("the CSV is not UTF-8: {error}"))
}

fn parse_import_rows(text: &str) -> Result<Vec<(String, String)>, String> {
    let rows = parse_csv_records(text)?;
    let Some(header) = rows.first() else {
        return Err("the CSV is empty".to_owned());
    };
    let path_col = header
        .iter()
        .position(|name| name.trim() == CSV_PATH_COL)
        .ok_or_else(|| format!("the CSV header has no {CSV_PATH_COL} column"))?;
    let remark_col = header
        .iter()
        .position(|name| name.trim() == CSV_REMARK_COL)
        .ok_or_else(|| format!("the CSV header has no {CSV_REMARK_COL} column"))?;
    let mut out = Vec::new();
    for row in rows.iter().skip(1) {
        if row.iter().all(|field| field.trim().is_empty()) {
            continue;
        }
        let Some(path) = row.get(path_col).map(|field| field.trim()) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let remark = row.get(remark_col).map(|field| field.trim()).unwrap_or("");
        if remark.is_empty() {
            continue;
        }
        out.push((path.to_owned(), remark.to_owned()));
    }
    Ok(out)
}

/// RFC 4180 rows: quoted fields may hold commas, newlines and doubled quotes; CRLF and LF both
/// end a row.
fn parse_csv_records(text: &str) -> Result<Vec<Vec<String>>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        match ch {
            '"' if field.is_empty() && !quoted => {
                in_quotes = true;
                quoted = true;
            }
            ',' => {
                row.push(std::mem::take(&mut field));
                quoted = false;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                quoted = false;
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                quoted = false;
            }
            _ => field.push(ch),
        }
    }
    if in_quotes {
        return Err("the CSV has an unterminated quoted field".to_owned());
    }
    if !field.is_empty() || !row.is_empty() || quoted {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

/// Applies a checked import. The current remarks of the affected paths are backed up first, then
/// the selected entries are written (Overwrite: every differing entry; Fill: only ones without a
/// remark), the fallback stores are synced, and every written path is read back to confirm it.
fn apply_remark_import(
    preview: &RemarkImportPreview,
    mode: RemarkImportMode,
) -> Result<ImportOutcome, String> {
    // Re-read just before backing up: the dialog may have stayed open while remarks changed.
    let mut fresh = Vec::new();
    let mut extra_missing = 0usize;
    for entry in &preview.entries {
        let Ok(meta) = fs::metadata(&entry.path) else {
            extra_missing += 1;
            continue;
        };
        let is_dir = meta.is_dir();
        let existing = locate_comment(&entry.path, is_dir);
        fresh.push(RemarkImportEntry {
            path: entry.path.clone(),
            is_dir,
            remark: entry.remark.clone(),
            existing,
        });
    }
    let backup_items: Vec<ClearItem> = fresh
        .iter()
        .filter_map(|entry| {
            entry.existing.as_ref().map(|(remark, source)| ClearItem {
                path: entry.path.clone(),
                is_dir: entry.is_dir,
                remark: remark.clone(),
                source: *source,
            })
        })
        .collect();
    let stamp = utc_stamp(SystemTime::now());
    let backup = write_backup("remark-import", "remark-import", &backup_items, &stamp)?;

    let mut to_write: Vec<&RemarkImportEntry> = Vec::new();
    let mut kept = 0usize;
    for entry in &fresh {
        let differs = entry
            .existing
            .as_ref()
            .is_none_or(|(text, _)| text != &entry.remark);
        match mode {
            RemarkImportMode::Overwrite => {
                if differs {
                    to_write.push(entry);
                } else {
                    kept += 1;
                }
            }
            RemarkImportMode::Fill => {
                if entry.existing.is_none() {
                    to_write.push(entry);
                } else {
                    kept += 1;
                }
            }
        }
    }

    let mut history_changes: HashMap<String, (String, String)> = HashMap::new();
    let mut file_notes_changes: HashMap<String, (String, String)> = HashMap::new();
    let mut written_ok: Vec<&RemarkImportEntry> = Vec::new();
    let mut failed = 0usize;
    for entry in to_write {
        let path_text = entry.path.to_string_lossy().into_owned();
        let key = path_text.to_lowercase();
        let result = if entry.is_dir {
            write_folder_comment(&entry.path, &entry.remark).map(|()| None)
        } else {
            match write_file_comment(&entry.path, &entry.remark) {
                Ok(native) => {
                    if native {
                        Ok(Some((key.clone(), (path_text.clone(), String::new()))))
                    } else {
                        Ok(Some((
                            key.clone(),
                            (path_text.clone(), entry.remark.clone()),
                        )))
                    }
                }
                Err(error) => Err(error),
            }
        };
        match result {
            Ok(file_note) => {
                if let Some((note_key, change)) = file_note {
                    file_notes_changes.insert(note_key, change);
                }
                history_changes.insert(key, (path_text, entry.remark.clone()));
                written_ok.push(entry);
            }
            Err(error) => {
                failed += 1;
                log::warn!("remark import: {}: {error}", entry.path.display());
            }
        }
    }

    if let Some(files) = fallback_files()
        && (!history_changes.is_empty() || !file_notes_changes.is_empty())
    {
        if !history_changes.is_empty() {
            update_store(&files[0], &history_changes).map_err(|error| {
                format!(
                    "{error} (written {}, backup: {})",
                    written_ok.len(),
                    backup.display()
                )
            })?;
        }
        if !file_notes_changes.is_empty() {
            update_store(&files[1], &file_notes_changes).map_err(|error| {
                format!(
                    "{error} (written {}, backup: {})",
                    written_ok.len(),
                    backup.display()
                )
            })?;
        }
        forget_fallback_cache();
    }

    let mut written = 0usize;
    let mut touched = Vec::new();
    for entry in written_ok {
        touched.push(entry.path.clone());
        match locate_comment(&entry.path, entry.is_dir) {
            Some((text, _)) if text == entry.remark => written += 1,
            _ => {
                failed += 1;
                log::warn!(
                    "remark import: {} did not read back as written",
                    entry.path.display()
                );
            }
        }
    }
    forget_comment_cache(&touched);
    Ok(ImportOutcome {
        written,
        failed,
        kept,
        missing: preview.missing + extra_missing,
        backup,
        touched,
    })
}

/// Writes `text` as a folder's InfoTip in `desktop.ini`, keeping every other key and section.
fn write_folder_comment(folder: &Path, text: &str) -> Result<(), String> {
    let ini = folder.join("desktop.ini");
    let bytes = match fs::read(&ini) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(format!("desktop.ini: {error}")),
    };
    let note = text
        .replace("\r\n", " ")
        .replace('\n', " ")
        .replace('\r', " ")
        .trim()
        .to_owned();
    let lines = set_infotip_in_ini(&decode_ini(&bytes), &note);
    let mut body = lines.join("\r\n");
    if !body.is_empty() {
        body.push_str("\r\n");
    }
    let mut encoded = Vec::with_capacity(2 + body.len() * 2);
    encoded.extend_from_slice(&[0xFF, 0xFE]);
    for unit in body.encode_utf16() {
        encoded.extend_from_slice(&unit.to_le_bytes());
    }
    #[cfg(windows)]
    if ini.exists() {
        arke_platform::windows::streams::make_writable(&ini)
            .map_err(|error| format!("desktop.ini: {error}"))?;
    }
    let tmp = ini.with_file_name("desktop.ini.ayu.tmp");
    if let Err(error) = arke_core::fs::replace_file(&ini, &tmp, &encoded) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("desktop.ini: {error}"));
    }
    #[cfg(windows)]
    arke_platform::windows::streams::set_hidden_system(&ini)
        .map_err(|error| format!("desktop.ini: {error}"))?;
    Ok(())
}

/// Replaces every InfoTip in `desktop.ini` with `note` under `[.ShellClassInfo]`, keeping all
/// other keys and sections. Returns the lines to write.
fn set_infotip_in_ini(text: &str, note: &str) -> Vec<String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut root: Vec<String> = Vec::new();
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<usize> = None;
    for line in normalized.split('\n') {
        let trimmed = line.trim();
        if trimmed.len() >= 2 && trimmed.starts_with('[') && trimmed.ends_with(']') {
            sections.push((trimmed[1..trimmed.len() - 1].trim().to_owned(), Vec::new()));
            current = Some(sections.len() - 1);
            continue;
        }
        match current {
            Some(ix) => sections[ix].1.push(line.to_owned()),
            None => root.push(line.to_owned()),
        }
    }
    root.retain(|line| !is_infotip_line(line));
    for (_, lines) in &mut sections {
        lines.retain(|line| !is_infotip_line(line));
    }
    sections.retain(|(_, lines)| has_ini_content(lines));
    if !note.is_empty() {
        if let Some((_, lines)) = sections
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(".ShellClassInfo"))
        {
            lines.push(format!("InfoTip={note}"));
        } else {
            sections.insert(
                0,
                (
                    ".ShellClassInfo".to_owned(),
                    vec![format!("InfoTip={note}")],
                ),
            );
        }
    }
    let mut out: Vec<String> = root
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .collect();
    for (name, lines) in sections {
        out.push(format!("[{name}]"));
        out.extend(lines);
    }
    while out.last().is_some_and(|line| line.trim().is_empty()) {
        out.pop();
    }
    out
}

/// Writes a file's remark: native SummaryInformation PID 6 first (keeps other properties), and
/// only when Windows' property store refuses that, asks for the fallback JSON path (`Ok(false)`).
fn write_file_comment(path: &Path, text: &str) -> Result<bool, String> {
    #[cfg(windows)]
    {
        match arke_platform::windows::streams::set_summary_comment(path, text) {
            Ok(()) => {
                let _ = arke_platform::windows::streams::remove_ads(path, "FolderNoteComment");
                Ok(true)
            }
            Err(error) => {
                log::warn!(
                    "remark import: SummaryInformation for {}: {error}; using fallback JSON",
                    path.display()
                );
                Ok(false)
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, text);
        Err("file remarks are written through Windows only".to_owned())
    }
}

/// Sets or removes keys in one of FolderNote's JSON stores, keeping every other path. An empty
/// remark in `changes` removes the key.
fn update_store(file: &Path, changes: &HashMap<String, (String, String)>) -> Result<(), String> {
    let mut value = match fs::read(file) {
        Ok(bytes) => {
            let bytes = bytes
                .strip_prefix(&[0xEF, 0xBB, 0xBF])
                .unwrap_or(bytes.as_slice());
            let text = std::str::from_utf8(bytes)
                .map_err(|error| format!("{} is not UTF-8: {error}", file.display()))?;
            if text.trim().is_empty() {
                serde_json::Value::Object(serde_json::Map::new())
            } else {
                serde_json::from_str::<serde_json::Value>(text)
                    .map_err(|error| format!("{} is not valid JSON: {error}", file.display()))?
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            serde_json::Value::Object(serde_json::Map::new())
        }
        Err(error) => return Err(format!("{}: {error}", file.display())),
    };
    let Some(map) = value.as_object_mut() else {
        return Err(format!("{} is not a JSON object", file.display()));
    };
    for (key, (path, remark)) in changes {
        map.retain(|existing, _| existing.to_lowercase() != *key);
        if !remark.is_empty() {
            map.insert(path.clone(), serde_json::Value::String(remark.clone()));
        }
    }
    let json = serde_json::to_vec(&value)
        .map_err(|error| format!("could not encode {}: {error}", file.display()))?;
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let tmp = file.with_extension("json.ayu.tmp");
    if let Err(error) = arke_core::fs::replace_file(file, &tmp, json) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {}: {error}", file.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_infotip_keeps_other_ini_keys() {
        let ini = "[.ShellClassInfo]\r\nInfoTip=old note\r\nIconResource=shell32.dll,3\r\n\
                   [ViewState]\r\nInfoTip=stray note\r\nMode=1\r\n";
        let (lines, changed) = remove_infotip_from_ini(ini);
        assert!(changed);
        let text = lines.join("\n");
        assert!(!text.contains("InfoTip"), "{text}");
        assert!(text.contains("IconResource=shell32.dll,3"), "{text}");
        assert!(text.contains("Mode=1"), "{text}");

        let (_, unchanged) = remove_infotip_from_ini("[ViewState]\nMode=1\n");
        assert!(!unchanged);
    }

    #[test]
    fn removing_infotip_drops_a_file_with_only_that_key() {
        let (lines, changed) = remove_infotip_from_ini("[.ShellClassInfo]\nInfoTip=only\n");
        assert!(changed);
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn clearing_fallback_keys_keeps_other_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note-history.json");
        std::fs::write(
            &file,
            r#"{"C:\\keep\\a.txt":"keep","C:\\gone\\b.txt":"gone"}"#,
        )
        .unwrap();
        let keys = HashSet::from(["c:\\gone\\b.txt".to_owned()]);
        assert!(remove_keys_from_store(&file, &keys).unwrap());
        let left: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(left["C:\\keep\\a.txt"], "keep");
        assert!(left.get("C:\\gone\\b.txt").is_none());
    }

    #[test]
    fn stamps_are_utc() {
        let stamp = utc_stamp(UNIX_EPOCH);
        assert_eq!(stamp.iso, "1970-01-01T00:00:00.000Z");
        assert_eq!(stamp.file, "19700101-000000-000");
    }

    #[test]
    fn csv_export_has_bom_header_and_escaped_fields() {
        let entries = vec![
            (r"C:\a,b.txt".to_owned(), "line one\n\"quoted\"".to_owned()),
            (r"C:\plain.txt".to_owned(), "simple".to_owned()),
        ];
        let bytes = render_remarks_csv(&entries);
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        let text = std::str::from_utf8(&bytes[3..]).unwrap();
        assert!(text.starts_with(&format!("{CSV_HEADER}\r\n")));
        assert!(
            text.contains("\"C:\\a,b.txt\",\"line one\n\"\"quoted\"\"\"\r\n"),
            "{text:?}"
        );
        assert!(text.ends_with("C:\\plain.txt,simple\r\n"));
    }

    #[test]
    fn csv_field_quotes_edge_whitespace_and_quotes() {
        assert_eq!(csv_field(" a "), "\" a \"");
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_field("plain"), "plain");
    }

    #[test]
    fn export_map_reads_a_store() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note-history.json");
        std::fs::write(&file, r#"{"C:\\a\\x.txt":"stored","C:\\b\\y.txt":""}"#).unwrap();
        let mut map = HashMap::new();
        load_export_map(&file, &mut map).unwrap();
        assert_eq!(map.get("c:\\a\\x.txt").unwrap().1, "stored");
        assert!(
            !map.contains_key("c:\\b\\y.txt"),
            "empty remarks are left out"
        );
    }

    #[test]
    fn import_csv_reads_quotes_newlines_and_extra_columns() {
        let csv = format!(
            "{},{},extra\r\n\"C:\\a,b.txt\",\"line1\n\"\"quoted\"\"\",x\r\nC:\\plain.txt,simple,extra\r\n",
            CSV_PATH_COL, CSV_REMARK_COL
        );
        let rows = parse_import_rows(&csv).unwrap();
        assert_eq!(
            rows,
            vec![
                (r"C:\a,b.txt".to_owned(), "line1\n\"quoted\"".to_owned()),
                (r"C:\plain.txt".to_owned(), "simple".to_owned()),
            ]
        );
    }

    #[test]
    fn import_csv_needs_both_columns() {
        let csv = format!("{},other\nC:\\a.txt,x\n", CSV_PATH_COL);
        assert!(parse_import_rows(&csv).is_err());
        assert!(parse_csv_records("\"unterminated").is_err());
    }

    #[test]
    fn setting_infotip_keeps_other_keys() {
        let ini = "[.ShellClassInfo]\r\nInfoTip=old\r\nIconResource=shell32.dll,3\r\n\
                   [ViewState]\r\nMode=1\r\n";
        let updated = set_infotip_in_ini(ini, "new note");
        let text = updated.join("\n");
        assert!(text.contains("InfoTip=new note"), "{text}");
        assert!(!text.contains("InfoTip=old"), "{text}");
        assert!(text.contains("IconResource=shell32.dll,3"), "{text}");
        assert!(text.contains("Mode=1"), "{text}");
        assert_eq!(text.matches("InfoTip=").count(), 1, "{text}");
    }

    #[test]
    fn folder_comment_round_trips_through_desktop_ini() {
        let dir = tempfile::tempdir().unwrap();
        write_folder_comment(dir.path(), "folder note").unwrap();
        let (text, source) = locate_comment(dir.path(), true).unwrap();
        assert_eq!(text, "folder note");
        assert_eq!(source, RemarkSource::DesktopIni);
        write_folder_comment(dir.path(), "second note").unwrap();
        let (text, _) = locate_comment(dir.path(), true).unwrap();
        assert_eq!(text, "second note");
    }

    #[test]
    fn old_remark_backups_are_pruned_to_50() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..55 {
            let name = format!("remark-clear-20260101-000000-{i:03}.json");
            std::fs::write(dir.path().join(name), b"{}").unwrap();
        }
        std::fs::write(dir.path().join("unrelated.json"), b"{}").unwrap();
        let newest = dir.path().join("remark-clear-20991231-235959-999.json");
        std::fs::write(&newest, b"{}").unwrap();
        prune_old_backups(dir.path(), &newest);
        let left: HashSet<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            left.iter()
                .filter(|name| name.starts_with("remark-clear-"))
                .count(),
            50,
            "{left:?}"
        );
        assert!(left.contains("unrelated.json"), "{left:?}");
        assert!(
            left.contains("remark-clear-20991231-235959-999.json"),
            "{left:?}"
        );
    }

    #[test]
    fn update_store_sets_and_removes_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note-history.json");
        std::fs::write(&file, r#"{"C:\\keep.txt":"keep","C:\\old.txt":"old"}"#).unwrap();
        let set = HashMap::from([(
            "c:\\old.txt".to_owned(),
            (r"C:\old.txt".to_owned(), "new".to_owned()),
        )]);
        update_store(&file, &set).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(value["C:\\old.txt"], "new");
        assert_eq!(value["C:\\keep.txt"], "keep");

        let remove = HashMap::from([(
            "c:\\old.txt".to_owned(),
            (r"C:\old.txt".to_owned(), String::new()),
        )]);
        update_store(&file, &remove).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert!(value.get("C:\\old.txt").is_none());
        assert_eq!(value["C:\\keep.txt"], "keep");
    }
}
