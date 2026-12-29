//! What is left of the Remark interface when `remark_ayu/mod.rs` is not in the tree.
//!
//! `build.rs` compiles the real module (`remark_ayu/mod.rs`) only while that file exists. With the
//! file gone this stand-in keeps the same small surface, so the rest of Arke builds and every
//! remark reads as empty. The Comment column stays registered, the way the other columns do, but
//! shows nothing; the Remark menu command reports that the feature is not built.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use arke_core::{Entry, Gen, SortSpec};
use gpui::{Context, SharedString, Window};

use super::{AppEvent, Explorer};

/// Whether the list only shows items with a remark, only those without one, or everything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RemarkFilter {
    #[default]
    All,
    Has,
    None,
}

/// Without remarks the filter is not offered.
pub(crate) const fn filter_available() -> bool {
    false
}

/// Stand-in types so the confirmation dialog compiles when the Remark module is missing.
pub(crate) struct RemarkImportPreview;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemarkImportMode {
    Overwrite,
    Fill,
}

/// No remark sheet is ever read.
#[derive(Default)]
pub(crate) struct Remarks;

impl Remarks {
    pub(super) fn rev(&self, _generation: Gen) -> Option<u64> {
        None
    }
}

impl Explorer {
    pub(super) fn remark_filter(&self) -> RemarkFilter {
        RemarkFilter::All
    }

    #[allow(dead_code, reason = "same surface as the real module")]
    pub(super) fn remark_filter_active(&self) -> bool {
        false
    }

    pub(super) fn remark_filtered(&self, base: Arc<Vec<Entry>>) -> Arc<Vec<Entry>> {
        base
    }

    pub(super) fn can_filter_by_remark(&self) -> bool {
        false
    }

    pub(super) fn toggle_remark_filter(&mut self, _filter: RemarkFilter, _cx: &mut Context<Self>) {}

    pub(super) fn set_remark_filter(&mut self, _filter: RemarkFilter, _cx: &mut Context<Self>) {}
}

impl Explorer {
    pub(super) fn ensure_remarks(&mut self, _cx: &mut Context<Self>) {}

    pub(super) fn comment_text(&self, _entry: &Entry) -> SharedString {
        SharedString::default()
    }

    pub(super) fn comment_map(&self) -> Option<Arc<HashMap<Arc<str>, Arc<str>>>> {
        None
    }

    /// No remark: the tip shows none.
    pub(super) fn remark_of(&self, _entry: &Entry) -> Option<SharedString> {
        None
    }

    /// The filter's rows are never offered.
    pub(super) fn remark_choice(
        &self,
        _choice: RemarkFilter,
        _at: bool,
        _cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        gpui::div().into_any_element()
    }

    pub(super) fn remarks_changed(&mut self, _paths: Vec<PathBuf>, _cx: &mut Context<Self>) {}

    pub(crate) fn open_remark_dialog(
        &self,
        _targets: &[(PathBuf, bool)],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.events_tx.send(AppEvent::Notice(Err(
            "Remark feature is not built: explorer/remark_ayu/mod.rs is missing".to_owned(),
        )));
        cx.notify();
    }

    pub(crate) fn ask_clear_remarks(
        &mut self,
        _targets: &[(PathBuf, bool)],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.events_tx.send(AppEvent::Notice(Err(
            "Remark feature is not built: explorer/remark_ayu/mod.rs is missing".to_owned(),
        )));
        cx.notify();
    }

    pub(crate) fn start_clearing_remarks(
        &self,
        _targets: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        let _ = self.events_tx.send(AppEvent::Notice(Err(
            "Remark feature is not built: explorer/remark_ayu/mod.rs is missing".to_owned(),
        )));
        cx.notify();
    }

    pub(crate) fn export_remarks_table(&self, cx: &mut Context<Self>) {
        let _ = self.events_tx.send(AppEvent::Notice(Err(
            "Remark feature is not built: explorer/remark_ayu/mod.rs is missing".to_owned(),
        )));
        cx.notify();
    }

    pub(crate) fn choose_remark_import(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.events_tx.send(AppEvent::Notice(Err(
            "Remark feature is not built: explorer/remark_ayu/mod.rs is missing".to_owned(),
        )));
        cx.notify();
    }

    pub(super) fn poll_remark_import(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    pub(crate) fn start_importing_remarks(
        &self,
        _preview: RemarkImportPreview,
        _mode: RemarkImportMode,
        cx: &mut Context<Self>,
    ) {
        let _ = self.events_tx.send(AppEvent::Notice(Err(
            "Remark feature is not built: explorer/remark_ayu/mod.rs is missing".to_owned(),
        )));
        cx.notify();
    }
}

/// No remark for a properties row.
pub(crate) fn comment_for_path(_path: &std::path::Path, _is_dir: bool) -> String {
    String::new()
}

/// Without remarks this is the ordinary name order.
pub(crate) fn sort_entries_by_comment(
    entries: &[Entry],
    spec: SortSpec,
    _comments: &HashMap<Arc<str>, Arc<str>>,
) -> Vec<Entry> {
    arke_core::service::resort(entries, spec)
}

/// Every entry is in the "no remark" group.
pub(crate) fn group_label(
    _name: &Arc<str>,
    _comments: Option<&HashMap<Arc<str>, Arc<str>>>,
) -> String {
    t!("group.no_comment").into_owned()
}
