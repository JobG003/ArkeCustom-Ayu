//! 豆芽的界面小件（dya_ui）：我们自己这一边加在界面上的东西都放这里。
//!
//! 这里只放不认文件和设置的东西（样式小件、按键）。上游代码只在 `lib.rs` 加一行
//! `pub mod dya_ui;`；要用的地方写 `arke_ui::dya_ui::...`，不改上游的界面代码。

use gpui::{App, Div, KeyBinding, SharedString, actions, div, prelude::*};

use crate::theme;

actions!(
    dya_ui,
    [
        /// 备注编辑框里的 Esc：关掉编辑框（清除确认里是退回编辑框），不保存。
        DyaRemarkEsc
    ]
);

/// 备注编辑框的键上下文：挂在 Dialog 上，Esc 就落到 [`DyaRemarkEsc`]，不会被后边的文件列表抢走。
pub const DYA_REMARK_DIALOG: &str = "DyaRemarkDialog";

/// 注册豆芽的按键：app 启动时和 confirm、net_dialog 的绑定一起调一次。
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        "escape",
        DyaRemarkEsc,
        Some(DYA_REMARK_DIALOG),
    )]);
}

/// 弹窗里第二层的说明字（如“备注属于哪个文件”）：12 号灰字，一行，太长省略不换行。
pub fn caption(text: impl Into<SharedString>) -> Div {
    let text: SharedString = text.into();
    div()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .truncate()
        .child(text)
}

/// 弹窗里的小字提示：12 号，平时灰色，`danger` 时用警告色（如“确定要清除吗”）。
pub fn hint(text: impl Into<SharedString>, danger: bool) -> Div {
    let text: SharedString = text.into();
    div()
        .text_size(theme::fs_12())
        .text_color(if danger {
            theme::danger()
        } else {
            theme::text_muted()
        })
        .child(text)
}
