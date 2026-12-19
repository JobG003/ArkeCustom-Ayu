//! Tooltips: plain text below the pointer, or below a toolbar control, and hidden in a window
//! while a sidebar menu is open there.

use std::rc::Rc;

use gpui::{AnyElement, App, Context, Div, SharedString, Window, div, prelude::*, px};

use crate::theme::{self, UiFont as _};

/// Plain text tooltip.
pub(crate) struct Tooltip(pub(crate) SharedString);

thread_local! {
    /// Windows with a sidebar menu open (tab, history): their tooltips stay hidden, so a
    /// button's tooltip never shows over the menu it opened on a right click.
    static MENU_OPEN: std::cell::RefCell<std::collections::HashSet<gpui::WindowId>> =
        std::cell::RefCell::default();
}

pub(super) fn note_menu_open(window: &Window, open: bool) {
    let id = window.window_handle().window_id();
    MENU_OPEN.with_borrow_mut(|set| {
        if open {
            set.insert(id);
        } else {
            set.remove(&id);
        }
    });
}

pub(crate) fn tooltips_hidden(window: &Window) -> bool {
    let id = window.window_handle().window_id();
    MENU_OPEN.with_borrow(|set| set.contains(&id))
}

/// Text tooltip that sits [`theme::tooltip_gap`] below its control instead of at the mouse, so it never
/// covers the neighbouring buttons in a toolbar. `pad` is the empty space above the card, from
/// where gpui puts tooltips (just below the mouse) down to the control's bottom edge plus the gap.
pub(crate) struct TooltipBelow {
    text: SharedString,
    pad: gpui::Pixels,
}

impl Render for TooltipBelow {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().when(!tooltips_hidden(window), |d| {
            d.pt(self.pad).child(tooltip_card(&self.text))
        })
    }
}

/// `.tooltip_below(text)` for toolbar controls: see [`TooltipBelow`].
pub(crate) trait TooltipBelowExt:
    gpui::StatefulInteractiveElement + gpui::ParentElement + Sized
{
    /// Shows `text` 8 px below this control. Adds an invisible probe child that records the
    /// control's bounds each frame (the tooltip builder only knows the mouse position); without
    /// a measurement yet it falls back to gpui's spot under the mouse.
    #[must_use]
    fn tooltip_below(self, text: impl Into<SharedString>) -> Self {
        let text: SharedString = text.into();
        let anchor: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>> =
            std::rc::Rc::default();
        let probe = Rc::clone(&anchor);
        self.child(
            gpui::canvas(
                move |bounds, _, _| probe.set(Some(bounds)),
                |_, (), _, _| {},
            )
            // Pinned to the corner: without insets an absolute child sits where it would flow
            // (after the control's content, or inside its padding).
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .tooltip(move |window, cx| {
            // gpui places the tooltip 1 px below the mouse.
            let top = window.mouse_position().y + px(1.);
            let pad = anchor.get().map_or(px(0.), |b| {
                (b.bottom() + theme::tooltip_gap() - top).max(px(0.))
            });
            let text = text.clone();
            cx.new(|_| TooltipBelow { text, pad }).into()
        })
    }
}

impl<E: gpui::StatefulInteractiveElement + gpui::ParentElement> TooltipBelowExt for E {}

/// Text tooltip for `.tooltip(...)`.
pub(crate) fn tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text: SharedString = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.clone())).into()
}

/// What a row's tooltip tells: the whole name where the view cuts it off, and the whole remark the
/// item carries.
#[derive(Clone, Default)]
pub(crate) struct RowTip {
    /// The whole name, for a row whose name the view cuts off.
    pub(crate) name: Option<SharedString>,
    /// The whole remark, though the Comment column shows only its beginning.
    pub(crate) remark: Option<SharedString>,
}

impl RowTip {
    /// Neither part: the row has no tooltip.
    pub(crate) fn is_empty(&self) -> bool {
        self.name.is_none() && self.remark.is_none()
    }
}

/// `.tooltip(...)` for a row: what [`RowTip`] tells, the remark below the name.
pub(crate) fn row_tooltip(
    tip: RowTip,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    move |_, cx| cx.new(|_| RowTooltip(tip.clone())).into()
}

struct RowTooltip(RowTip);

impl Render for RowTooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().when(!tooltips_hidden(window), |d| {
            d.pt(theme::POINTER_CLEARANCE).child(row_card(&self.0))
        })
    }
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // gpui puts a tooltip 1 px below the mouse, where the pointer's own arrow covers its
        // corner (#246). Like File Explorer's, it goes below the pointer instead.
        div().when(!tooltips_hidden(window), |d| {
            d.pt(theme::POINTER_CLEARANCE).child(tooltip_card(&self.0))
        })
    }
}

/// The tooltip bubble itself. It fades in where it is, as quickly as a context menu (it only
/// shows after the pointer rested, so nothing waits on it).
fn tooltip_card(text: &SharedString) -> AnyElement {
    // Tooltips lay out at minimum size (max_w has no effect), so long text gets an explicit width to wrap.
    let long = text.chars().count() > 48;
    let card = card_chrome()
        .when(long, |d| d.w(theme::tooltip_max_w()))
        .child(text.clone());
    faded_in(card)
}

/// A row's tooltip: the whole name, and the whole remark below it. Long remarks wrap at the
/// tooltip's width, so nothing of them is left out.
fn row_card(tip: &RowTip) -> AnyElement {
    match (&tip.remark, &tip.name) {
        (None, Some(name)) => tooltip_card(name),
        (remark, name) => {
            let card = card_chrome()
                .w(theme::tooltip_max_w())
                .flex()
                .flex_col()
                .gap(theme::s_4())
                // The name is the row's, the remark the reason to rest on it: the name is quieter.
                .when_some(name.clone(), |d, name| {
                    d.child(div().text_color(theme::text_muted()).child(name))
                })
                .when_some(remark.clone(), |d, remark| d.child(div().child(remark)));
            faded_in(card)
        }
    }
}

/// The bubble's frame: the padding, rounding, color, shadow and font every tooltip has.
fn card_chrome() -> Div {
    div()
        .debug_selector(|| "tooltip-card".to_owned())
        .px(theme::s_8())
        .py(theme::s_4())
        .rounded(theme::r_8())
        .bg(theme::overlay())
        .shadow(theme::elev_tooltip())
        .ui_font()
        .text_size(theme::fs_12())
        .text_color(theme::text())
}

/// `card`, fading in where it is while motion is on.
fn faded_in(card: Div) -> AnyElement {
    if !crate::motion::enabled() {
        return card.into_any_element();
    }
    gpui::AnimationExt::with_animation(
        card,
        "tooltip-in",
        crate::motion::menu_enter(),
        crate::motion::fade_in,
    )
    .into_any_element()
}
