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

use super::Explorer;

#[cfg(has_remark_ayu)]
use gpui::{anchored, deferred, point, px};

#[cfg(has_remark_ayu)]
use super::AppEvent;
#[cfg(has_remark_ayu)]
use crate::components::{Button, Dialog, DialogButtons, DialogWidth};
#[cfg(has_remark_ayu)]
use crate::text_input::{InputEvent, TextInput};
#[cfg(has_remark_ayu)]
use crate::theme;
#[cfg(has_remark_ayu)]
use rust_i18n::t;

/// The editor as the explorer holds it: one at a time, or none.
#[cfg(has_remark_ayu)]
#[derive(Default)]
pub(crate) struct RemarkEditor {
    open: Option<Open>,
}

/// The remark being written: whose it is, and the box that holds it.
#[cfg(has_remark_ayu)]
struct Open {
    path: PathBuf,
    is_dir: bool,
    input: Entity<TextInput>,
    /// 打开时已存在的备注是否非空；有备注才显示“清除备注”。
    has_remark: bool,
    /// 是否正在问“确定清除吗”；确认前不改文件。
    confirming_clear: bool,
    /// Enter, Escape and typing, from the box.
    _events: Vec<Subscription>,
}

#[cfg(has_remark_ayu)]
impl Explorer {
    /// Opens the editor on the remark of the first of `targets` (the first row of the selection).
    /// Nothing on the disk is read or written here: the box starts with the remark the sheet in
    /// memory holds, and only the save writes.
    pub(crate) fn open_remark_dialog(
        &mut self,
        targets: &[(PathBuf, bool)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, is_dir)) = targets.first().cloned() else {
            return;
        };
        let text = super::remark_ayu::comment_for_path(&path, is_dir);
        let has_remark = !text.trim().is_empty();
        let input = cx.new(|cx| {
            let mut input = TextInput::new(String::default(), cx);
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
            path,
            is_dir,
            input,
            has_remark,
            confirming_clear: false,
            _events: events,
        });
        cx.notify();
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
        let (path, is_dir, has_remark) = (open.path.clone(), open.is_dir, open.has_remark);
        if text.is_empty() {
            if has_remark {
                self.ask_clear_remark(cx);
            } else {
                self.remark_editor.open = None;
                cx.notify();
            }
            return;
        }
        match Self::save_comment(&path, is_dir, &text) {
            Ok(()) => {
                self.remark_editor.open = None;
                self.forget_remarks(cx);
            }
            Err(error) => {
                let _ = self.events_tx.send(AppEvent::Notice(Err(error)));
            }
        }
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
            self.start_clearing_remarks(vec![(open.path, open.is_dir)], cx);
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
    pub(super) fn render_remark_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.remark_editor.open.as_mut()?;
        let focus = open.input.read(cx).focus_handle(cx);
        let focused = focus.is_focused(window);
        let input = open.input.clone();
        let path = open.path.display().to_string();
        let confirming = open.confirming_clear;
        let has_remark = open.has_remark;
        let name = open.path.file_name().map_or_else(
            || open.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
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
            t!("confirm.clear_remark_one", name = name).into_owned()
        } else {
            t!("menu.remark_hint").into_owned()
        };
        let dialog = Dialog::new("remark-editor", title)
            .width(DialogWidth::Form)
            .viewport(window.viewport_size())
            .focus_scope(&focus)
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                this.cancel_remark_editor(cx);
            }))
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .truncate()
                    .child(path),
            )
            .child(field)
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(if confirming {
                        theme::danger()
                    } else {
                        theme::text_muted()
                    })
                    .child(hint),
            )
            .buttons(buttons);
        Some(
            deferred(anchored().position(point(px(0.), px(0.))).child(dialog))
                .with_priority(2)
                .into_any_element(),
        )
    }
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
        let _ = self.events_tx.send(super::AppEvent::Notice(Err(
            "This build has no remarks: remark_ayu.rs is not in the tree".to_owned(),
        )));
        cx.notify();
    }

    pub(super) fn render_remark_editor(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }
}
