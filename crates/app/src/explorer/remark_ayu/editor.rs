//! The remark editor: Arke's own dialog for writing a remark, in the app's look.
//!
//! The whole feature is kept in our own files. An upstream update meets it in three places:
//! `pub(crate) mod remark_editor;` and the `remark_editor` field in `explorer.rs`, the one line
//! `render_remark_editor` in `view.rs` (`render_questions`), and the one line that opens it in
//! `menu/commands.rs`. The remark itself is written by `remark_ayu.rs` (`save_comment`), which is
//! also ours.
//!
//! The dialog is the shared [`Dialog`] (veil, panel, fade, focus scope) with a text box in it, so
//! it wears Arke's theme, light or dark, and reads as one of its own windows rather than as a
//! program's own Win32 dialog. Selectors: `remark-editor`, `remark-editor-field`,
//! `remark-editor-save`, `remark-editor-cancel`, `remark-editor-clear`, `remark-editor-clear-confirm`.
//!
//! Without `remark_ayu.rs` in the tree (see `build.rs`), there is no remark to write: the editor
//! is a stand-in that says the feature is not built and draws nothing.

use std::path::PathBuf;

use gpui::{AnyElement, Context, Entity, Focusable as _, Subscription, Window, div, prelude::*};

use crate::explorer::Explorer;

#[cfg(has_remark_ayu)]
use gpui::{anchored, deferred, point, px};

#[cfg(has_remark_ayu)]
use gpui::{MouseDownEvent, MouseMoveEvent, Pixels, Point, Size};

#[cfg(has_remark_ayu)]
use crate::components::{Button, Dialog, DialogButtons, DialogWidth};
#[cfg(has_remark_ayu)]
use crate::explorer::AppEvent;
#[cfg(has_remark_ayu)]
use crate::splitter::DragEnd;
#[cfg(has_remark_ayu)]
use crate::text_input::{InputEvent, TextInput};
#[cfg(has_remark_ayu)]
use crate::theme;
#[cfg(has_remark_ayu)]
use arke_ui::dya_ui;
// `t!` comes from `crate::texts` (`#[macro_use]`): 0.15.2 replaced the old i18n macro with it.

/// The editor as the explorer holds it: one at a time, or none.
#[cfg(has_remark_ayu)]
#[derive(Default)]
pub(crate) struct RemarkEditor {
    open: Option<Open>,
}

/// The remark being written: whose they are, and the box that holds it.
#[cfg(has_remark_ayu)]
struct Open {
    /// 本次编辑的目标：单选一个，多选一次改同一段备注。
    targets: Vec<(PathBuf, bool)>,
    input: Entity<TextInput>,
    /// 打开时已有备注是否非空（多选时任意一项有备注就算）；有备注才显示“清除备注”。
    has_remark: bool,
    /// 是否正在问“确定清除吗”；确认前不改文件。
    confirming_clear: bool,
    /// 拖动：按下时的窗口坐标与当时的偏移；None 表示没在拖。
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    /// 面板相对居中位置的偏移，拖完保留。
    offset: Point<Pixels>,
    /// Enter, Escape and typing, from the box.
    _events: Vec<Subscription>,
}

/// The most rows the remark box shows before it scrolls inside itself. A remark is stored on one
/// line, so this is only about how much of it is readable at once while writing (see
/// [`TextInput::set_wrap`]).
#[cfg(has_remark_ayu)]
const REMARK_MAX_LINES: usize = 8;

#[cfg(has_remark_ayu)]
impl Explorer {
    /// 打开备注编辑框：单选编辑一个目标，多选批量编辑同一段备注。
    /// 这里不读写磁盘：输入框只取内存里的备注表，真正的写入留到保存或确认清除时。
    pub(crate) fn open_remark_dialog(
        &mut self,
        targets: &[(PathBuf, bool)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        let targets = targets.to_vec();
        let (text, has_remark) = self.initial_remark_for_targets(&targets);
        let input = cx.new(|cx| {
            let mut input = TextInput::new(t!("menu.remark_placeholder").to_string(), cx);
            // Wrap a long remark onto rows, left-aligned, so the whole note is readable while it
            // is written instead of scrolling sideways in one line. Enter still saves (the text
            // stays one line); the box grows to REMARK_MAX_LINES rows, then scrolls inside.
            input.set_wrap(Some(REMARK_MAX_LINES), cx);
            input.set_wrap_start(true, cx);
            input.set_text(text, cx);
            input.select_all_text(cx);
            input
        });
        let events = vec![
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Confirm => this.submit_remark_editor(cx),
                InputEvent::Cancel => this.cancel_remark_editor(cx),
                InputEvent::Changed => cx.notify(),
            }),
        ];
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.remark_editor.open = Some(Open {
            targets,
            input,
            has_remark,
            confirming_clear: false,
            drag: None,
            offset: point(px(0.), px(0.)),
            _events: events,
        });
        cx.notify();
    }

    /// 打开编辑框时的初始备注和“有没有备注”。
    /// 单选沿用原来的单路径取值；多选只查当前目录内存备注表，不逐项读盘：
    /// 全部选中项备注相同才预填，只要有一项已有备注就允许清除。
    fn initial_remark_for_targets(&self, targets: &[(PathBuf, bool)]) -> (String, bool) {
        if let [(path, is_dir)] = targets {
            let text = super::comment_for_path(path, *is_dir);
            let has_remark = !text.trim().is_empty();
            return (text, has_remark);
        }
        let Some(model) = self.model.as_ref() else {
            return (String::new(), false);
        };
        let Some(notes) = self.comment_map() else {
            return (String::new(), false);
        };
        let mut any = false;
        let mut all_same = true;
        let mut first: Option<Option<&str>> = None;
        for (path, _) in targets {
            // A direct entry, or a nested row of the tree: the sheet keys both by the name the
            // row has in this folder (`QQ\ChatLog` for a nested row).
            let Some(name) = super::row_name(path, &model.path) else {
                return (String::new(), false);
            };
            let note = notes
                .get(name.as_ref())
                .map(|text| text.as_ref())
                .filter(|text| !text.is_empty());
            if note.is_some() {
                any = true;
            }
            match first {
                None => first = Some(note),
                Some(prev) if prev == note => {}
                Some(_) => all_same = false,
            }
        }
        let text = if all_same {
            first.flatten().unwrap_or("").to_owned()
        } else {
            String::new()
        };
        (text, any)
    }

    /// 按 Enter 或点保存：在清除确认里执行清除，在编辑状态保存输入。
    /// 已有备注被清空时先进入确认，不直接删除。
    fn submit_remark_editor(&mut self, cx: &mut Context<Self>) {
        if self
            .remark_editor
            .open
            .as_ref()
            .is_some_and(|open| open.confirming_clear)
        {
            self.clear_remark_confirmed(cx);
        } else {
            self.save_remark(cx);
        }
    }

    /// 按 Esc 或点取消：在清除确认里回到编辑框，否则关闭编辑框。
    fn cancel_remark_editor(&mut self, cx: &mut Context<Self>) {
        if self
            .remark_editor
            .open
            .as_ref()
            .is_some_and(|open| open.confirming_clear)
        {
            self.cancel_clear_remark(cx);
        } else {
            self.close_remark_dialog(cx);
        }
    }

    /// 保存输入框里的备注；已有备注被清空时先进入清除确认，确认前不改文件。
    fn save_remark(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.remark_editor.open.as_ref() else {
            return;
        };
        let text = open.input.read(cx).text().trim().to_owned();
        let targets = open.targets.clone();
        let has_remark = open.has_remark;
        if text.is_empty() {
            if has_remark {
                self.ask_clear_remark(cx);
            } else {
                self.remark_editor.open = None;
                cx.notify();
            }
            return;
        }
        if let [(path, is_dir)] = targets.as_slice() {
            match Self::save_comment(path, *is_dir, &text) {
                Ok(()) => {
                    self.remark_editor.open = None;
                    self.remarks_changed(vec![path.clone()], cx);
                }
                Err(error) => {
                    let _ = self.events_tx.send(AppEvent::Notice(Err(error)));
                }
            }
            cx.notify();
            return;
        }
        self.remark_editor.open = None;
        self.start_saving_remarks(targets, text, cx);
        cx.notify();
    }

    /// 进入清除确认状态，只显示提示，不写文件。
    fn ask_clear_remark(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.remark_editor.open.as_mut()
            && open.has_remark
        {
            open.confirming_clear = true;
            cx.notify();
        }
    }

    /// 取消清除确认，回到编辑框，原备注和输入内容都不动。
    fn cancel_clear_remark(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.remark_editor.open.as_mut()
            && open.confirming_clear
        {
            open.confirming_clear = false;
            cx.notify();
        }
    }

    /// 确认清除：关闭编辑框，走和右键菜单相同的后台备份清除流程。
    fn clear_remark_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.remark_editor.open.take() else {
            return;
        };
        if open.has_remark {
            self.start_clearing_remarks(open.targets, cx);
        } else {
            cx.notify();
        }
    }

    /// 按钮点击后把键盘焦点还给输入框，保证 Enter/Esc 仍然好使。
    fn focus_remark_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.remark_editor.open.as_ref() {
            let focus = open.input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
    }

    /// Closes the editor, writing nothing.
    pub(super) fn close_remark_dialog(&mut self, cx: &mut Context<Self>) {
        if self.remark_editor.open.take().is_some() {
            cx.notify();
        }
    }

    /// The editor over the whole window, or nothing when none is open: the window draws it above
    /// the page, with the confirmations (`view.rs`'s `render_questions`).
    pub(crate) fn render_remark_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.remark_editor.open.as_mut()?;
        let focus = open.input.read(cx).focus_handle(cx);
        let focused = focus.is_focused(window);
        let input = open.input.clone();
        let count = open.targets.len();
        let dragging = open.drag.is_some();
        let offset = open.offset;
        let target_label = if let [(path, _)] = open.targets.as_slice() {
            path.display().to_string()
        } else {
            t!(
                "remark.selected_many",
                count = arke_core::format::format_count(count)
            )
            .into_owned()
        };
        let single_name = open
            .targets
            .first()
            .and_then(|(path, _)| path.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let confirming = open.confirming_clear;
        let has_remark = open.has_remark;
        // A box tall enough to read a few lines of a remark in, on the accent's line while it has
        // the keyboard, as every other field in Arke.
        let field = div()
            .id("remark-editor-field")
            .min_h(theme::h_ctl() * 2.5)
            .w_full()
            .px(theme::s_8())
            .py(theme::s_6())
            .rounded(theme::r_8())
            .border_1()
            .when(focused, |d| {
                d.bg(theme::surface()).border_color(theme::signal_line())
            })
            .when(!focused, |d| {
                d.bg(theme::wash()).border_color(theme::line())
            })
            .child(input);
        let buttons = if confirming {
            DialogButtons::new(
                Button::new(
                    "remark-editor-cancel-clear",
                    t!("confirm.cancel").into_owned(),
                )
                .key_stop()
                .on_click(cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                    this.cancel_clear_remark(cx);
                    this.focus_remark_input(window, cx);
                })),
                Button::new(
                    "remark-editor-clear-confirm",
                    t!("confirm.clear_remark_ok").into_owned(),
                )
                .key_stop()
                .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                    this.clear_remark_confirmed(cx);
                })),
            )
            .danger(true)
        } else {
            let buttons = DialogButtons::new(
                Button::new("remark-editor-cancel", t!("confirm.cancel").into_owned())
                    .key_stop()
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                        this.close_remark_dialog(cx);
                    })),
                Button::new("remark-editor-save", t!("menu.remark_save").into_owned())
                    .key_stop()
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                        this.save_remark(cx);
                    })),
            );
            if has_remark {
                buttons.between(
                    Button::new(
                        "remark-editor-clear",
                        t!("confirm.clear_remark_ok").into_owned(),
                    )
                    .key_stop()
                    .on_click(cx.listener(
                        |this, _: &gpui::ClickEvent, window, cx| {
                            this.ask_clear_remark(cx);
                            this.focus_remark_input(window, cx);
                        },
                    )),
                )
            } else {
                buttons
            }
        };
        let title = if confirming {
            t!("confirm.clear_remark_title").into_owned()
        } else {
            t!("menu.remark").into_owned()
        };
        let hint = if confirming {
            if count == 1 {
                t!(
                    "confirm.clear_remark_one",
                    name = single_name.unwrap_or_default()
                )
                .into_owned()
            } else {
                t!(
                    "confirm.clear_remark_many",
                    count = arke_core::format::format_count(count)
                )
                .into_owned()
            }
        } else {
            t!("menu.remark_hint").into_owned()
        };
        let dialog = Dialog::new("remark-editor", title)
            .width(DialogWidth::Form)
            .viewport(window.viewport_size())
            .focus_scope(&focus)
            // 焦点在哪个按钮上都一样：Esc 走我们自己的键，关掉编辑框，不保存。
            .key_context(dya_ui::DYA_REMARK_DIALOG)
            .on_action(cx.listener(|this, _: &dya_ui::DyaRemarkEsc, _, cx| {
                this.cancel_remark_editor(cx);
            }))
            .offset(offset)
            .title_drag(
                "remark-editor-title",
                dragging,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    if let Some(open) = this.remark_editor.open.as_mut() {
                        open.drag = Some((e.position, open.offset));
                        cx.notify();
                    }
                }),
                cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                    if let Some(open) = this.remark_editor.open.as_mut()
                        && let Some((from, start)) = open.drag
                    {
                        open.offset = clamp_offset(
                            point(
                                start.x + e.position.x - from.x,
                                start.y + e.position.y - from.y,
                            ),
                            window.viewport_size(),
                        );
                        cx.notify();
                    }
                }),
                cx.listener(|this, _: &DragEnd, _, cx| {
                    if let Some(open) = this.remark_editor.open.as_mut() {
                        open.drag = None;
                        cx.notify();
                    }
                }),
            )
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                this.cancel_remark_editor(cx);
            }))
            .child(dya_ui::caption(target_label))
            .child(field)
            .child(dya_ui::hint(hint, confirming))
            .buttons(buttons);
        Some(
            deferred(anchored().position(point(px(0.), px(0.))).child(dialog))
                .with_priority(2)
                .into_any_element(),
        )
    }
}

/// 把拖动后的位置限制在窗口里：面板离中心最远到半个窗口减去一点边，别拖出去找不回来。
#[cfg(has_remark_ayu)]
fn clamp_offset(offset: Point<Pixels>, viewport: Size<Pixels>) -> Point<Pixels> {
    let lim_x = (viewport.width / 2.0 - px(160.0)).max(px(0.0));
    let lim_y = (viewport.height / 2.0 - px(120.0)).max(px(0.0));
    point(
        offset.x.clamp(-lim_x, lim_x),
        offset.y.clamp(-lim_y, lim_y),
    )
}

/// Without the remark module in the tree there is nothing to write.
#[cfg(not(has_remark_ayu))]
#[derive(Default)]
pub(crate) struct RemarkEditor;

#[cfg(not(has_remark_ayu))]
impl Explorer {
    pub(crate) fn open_remark_dialog(
        &mut self,
        _targets: &[(PathBuf, bool)],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.events_tx.send(crate::explorer::AppEvent::Notice(Err(
            "This build has no remarks: remark_ayu.rs is not in the tree".to_owned(),
        )));
        cx.notify();
    }

    pub(crate) fn render_remark_editor(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }
}
