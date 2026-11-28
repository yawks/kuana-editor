//! Extensions' panels in the bottom area (`[kuana.panels.<id>]`): what their
//! code shows there (`show-panel`), lines of text or a table, one tab per
//! panel. Showing a panel again replaces its content; `append` adds lines to
//! its text (a running program's output), keeping the last `MAX_LINES`.

use std::ops::Range;

use gpui::{
    App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, Render, SharedString, UniformListScrollHandle, Window,
    div, prelude::*, px, uniform_list,
};

use crate::{
    assets::Icon,
    extensions::ui_host::{Card, Content, Gauge, Tone},
    grid::GridTable,
    theme::Theme,
    ui::{HoverFill, tooltip_view},
};

/// How many lines of appended text a panel keeps: a program left running
/// prints without end, a panel shouldn't grow with it.
const MAX_LINES: usize = 10_000;

fn gauge_label(g: &Gauge) -> String {
    g.percent.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "Unavailable".into())
}

/// Shared by extension cards and compact status bar gauges.
pub(crate) fn render_gauge(g: &Gauge, compact: bool, theme: &Theme) -> gpui::AnyElement {
    let color = match g.tone {
        Tone::Success => theme.success,
        Tone::Warning => theme.warning,
        Tone::Error => theme.error,
        Tone::Muted => theme.text_dim,
        Tone::Normal => theme.accent,
    };
    let track = div()
        .relative()
        .h(px(if compact { 6. } else { 9. }))
        .rounded_full()
        .overflow_hidden()
        .bg(theme.border_subtle)
        .when(compact, |el| el.w(px(44.)).flex_shrink_0())
        .when(!compact, |el| el.flex_1().min_w_0())
        .children(g.percent.map(|percent| div().h_full().w(gpui::relative((percent / 100.) as f32)).rounded_full().bg(color)))
        .children(g.reference.map(|reference| {
            // Position a 2px line inside a track spanning its width minus 2px,
            // keeping both endpoint markers fully visible.
            div().absolute().inset_0().mr(px(2.)).child(
                div().absolute().top_0().bottom_0().left(gpui::relative((reference / 100.) as f32)).w(px(2.)).bg(theme.text),
            )
        }));
    div()
        .flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .text_size(px(if compact { 11. } else { 13. }))
        .child(div().when(!compact, |el| el.w(px(80.))).text_color(theme.text_muted).child(g.label.clone()))
        .child(track)
        .child(div().flex_shrink_0().text_color(color).child(gauge_label(g)))
        .into_any_element()
}

enum Body {
    Text(Vec<SharedString>),
    Table(Entity<GridTable>),
    Cards(Vec<Card>),
}

struct Tab {
    extension: String,
    panel: String,
    /// The panel's title (its manifest's).
    title: String,
    /// This content's own title, from the code.
    subtitle: Option<String>,
    body: Body,
}

pub enum ExtensionPanelsEvent {
    Close,
}

pub struct ExtensionPanels {
    focus: FocusHandle,
    tabs: Vec<Tab>,
    active: usize,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<ExtensionPanelsEvent> for ExtensionPanels {}

impl ExtensionPanels {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { focus: cx.focus_handle(), tabs: Vec::new(), active: 0, scroll: UniformListScrollHandle::new() }
    }

    /// Shows `content` in an extension's panel, its tab made current.
    pub fn show(&mut self, extension: String, panel: String, title: String, subtitle: Option<String>, content: Content, cx: &mut Context<Self>) {
        let body = match content {
            Content::Text(lines) => Body::Text(lines.into_iter().map(SharedString::from).collect()),
            Content::Cards(cards) => Body::Cards(cards),
            Content::Table { columns, rows } => {
                let numeric = (0..columns.len())
                    .map(|c| {
                        let values: Vec<&str> = rows.iter().filter_map(|r| r.get(c).and_then(|v| v.as_deref())).collect();
                        !values.is_empty() && values.iter().all(|v| v.parse::<f64>().is_ok())
                    })
                    .collect();
                Body::Table(cx.new(|cx| GridTable::new(columns, Vec::new(), numeric, rows, cx)))
            }
        };
        let tab = Tab { extension, panel, title, subtitle, body };
        match self.tabs.iter().position(|t| t.extension == tab.extension && t.panel == tab.panel) {
            Some(ix) => {
                self.tabs[ix] = tab;
                self.active = ix;
            }
            None => {
                self.tabs.push(tab);
                self.active = self.tabs.len() - 1;
            }
        }
        self.scroll = UniformListScrollHandle::new();
        cx.notify();
    }

    /// Adds lines to the end of a panel's text (making the panel, or turning
    /// a table into text, when there's none). The view stays at the end if it
    /// was there, and where the user scrolled otherwise. True when the panel
    /// is new: the workspace brings it forward then, and only then.
    pub fn append(&mut self, extension: String, panel: String, title: String, lines: Vec<String>, cx: &mut Context<Self>) -> bool {
        let at = self.tabs.iter().position(|t| t.extension == extension && t.panel == panel);
        let new = at.is_none();
        let ix = at.unwrap_or_else(|| {
            self.tabs.push(Tab { extension, panel, title, subtitle: None, body: Body::Text(Vec::new()) });
            self.active = self.tabs.len() - 1;
            self.scroll = UniformListScrollHandle::new();
            self.tabs.len() - 1
        });
        if !matches!(self.tabs[ix].body, Body::Text(_)) {
            self.tabs[ix].body = Body::Text(Vec::new());
        }
        let Body::Text(text) = &mut self.tabs[ix].body else { return new };
        // At the end (or not scrolled at all yet): it follows the output.
        let follows = ix == self.active && {
            let handle = self.scroll.0.borrow().base_handle.clone();
            handle.max_offset().height + handle.offset().y <= px(20.)
        };
        text.extend(lines.into_iter().map(SharedString::from));
        if text.len() > MAX_LINES {
            let extra = text.len() - MAX_LINES;
            text.drain(..extra);
        }
        if follows {
            self.scroll.scroll_to_item(text.len().saturating_sub(1), gpui::ScrollStrategy::Bottom);
        }
        // A tab that isn't showing has nothing to redraw.
        if ix == self.active {
            cx.notify();
        }
        new
    }

    /// An extension went: its tabs go too.
    pub fn retain_extensions(&mut self, keep: impl Fn(&str) -> bool, cx: &mut Context<Self>) {
        let before = self.tabs.len();
        self.tabs.retain(|t| keep(&t.extension));
        if self.tabs.len() != before {
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
            cx.notify();
        }
    }

    fn copy(&self, cx: &mut App) {
        match self.tabs.get(self.active).map(|t| &t.body) {
            Some(Body::Text(lines)) => cx.write_to_clipboard(ClipboardItem::new_string(lines.iter().map(|l| l.as_ref()).collect::<Vec<_>>().join("\n"))),
            Some(Body::Table(table)) => GridTable::copy_all(&table.clone(), cx),
            Some(Body::Cards(cards)) => cx.write_to_clipboard(ClipboardItem::new_string(
                cards
                    .iter()
                    .map(|card| {
                        let mut lines = vec![card.title.clone()];
                        lines.extend(card.detail.clone());
                        lines.extend(card.gauges.iter().map(|g| format!("{}: {} {}", g.label, gauge_label(g), g.detail.as_deref().unwrap_or_default())));
                        lines.join("\n")
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            )),
            None => {}
        }
    }
}

impl Focusable for ExtensionPanels {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ExtensionPanels {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let tabs = div().flex().items_center().gap_0p5().min_w_0().overflow_hidden().children(self.tabs.iter().enumerate().map(|(ix, tab)| {
            let on = ix == self.active;
            div()
                .id(("ext-panel-tab", ix))
                .flex()
                .flex_shrink_0()
                .items_center()
                .h(px(24.))
                .px_2()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(if on { theme.text } else { theme.text_muted })
                .child(tab.title.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.active = ix;
                    this.scroll = UniformListScrollHandle::new();
                    cx.notify();
                }))
                .hover_fill(
                    if on { gpui::Hsla::from(theme.active) } else { gpui::Hsla::from(theme.hover).alpha(0.) },
                    if on { theme.active } else { theme.hover },
                )
        }));
        let subtitle = self.tabs.get(self.active).and_then(|t| t.subtitle.clone());
        let header = crate::ui::panel_header()
            .child(tabs)
            .children(subtitle.map(|s| div().min_w_0().truncate().text_size(px(12.)).text_color(theme.text_dim).child(s)))
            .child(div().flex_1())
            .when(!self.tabs.is_empty(), |el| {
                el.child(
                    crate::ui::icon_button("ext-panel-copy", Icon::Copy, theme.text_dim.into(), cx)
                        .tooltip(|_, cx| tooltip_view("Copy All", cx))
                        .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                )
            })
            .child(crate::ui::panel_close_button("close-ext-panel", cx).on_click(cx.listener(|_, _, _, cx| cx.emit(ExtensionPanelsEvent::Close))));
        let body = match self.tabs.get(self.active).map(|t| &t.body) {
            None => div().p_3().text_color(theme.text_dim).child("Extensions show their output here.").into_any_element(),
            Some(Body::Table(table)) => div().flex_1().min_h_0().child(table.clone()).into_any_element(),
            Some(Body::Cards(cards)) => div()
                .id("extension-cards")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .child(div().flex().flex_wrap().gap_3().children(cards.iter().map(|card| {
                    div()
                        .flex()
                        .flex_col()
                        .flex_basis(px(360.))
                        .flex_grow()
                        .min_w_0()
                        .max_w_full()
                        .gap_3()
                        .p_4()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(if card.highlighted { theme.accent } else { theme.border })
                        .bg(theme.panel)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_color(theme.text)
                                .child(div().flex_1().min_w_0().truncate().child(card.title.clone()))
                                .when(card.highlighted, |el| el.child(div().text_size(px(11.)).text_color(theme.accent).child("Active"))),
                        )
                        .children(card.detail.as_ref().map(|detail| div().text_size(px(12.)).text_color(theme.text_dim).child(detail.clone())))
                        .children(card.gauges.iter().map(|g| {
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(render_gauge(g, false, &theme))
                                .children(g.detail.as_ref().map(|detail| div().text_size(px(12.)).text_color(theme.text_dim).child(detail.clone())))
                        }))
                })))
                .into_any_element(),
            Some(Body::Text(lines)) => {
                let count = lines.len();
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list(
                            "ext-panel-lines",
                            count,
                            cx.processor(move |this, range: Range<usize>, _, cx| {
                                let theme = Theme::get(cx);
                                let Some(Body::Text(lines)) = this.tabs.get(this.active).map(|t| &t.body) else { return Vec::new() };
                                range
                                    .filter(|&i| i < lines.len())
                                    .map(|i| {
                                        div()
                                            .id(("ext-line", i))
                                            .w_full()
                                            .h(px(20.))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .font_family(theme.mono_font.clone())
                                            .text_size(px(12.))
                                            .text_color(theme.text)
                                            .child(div().truncate().child(lines[i].clone()))
                                            .into_any_element()
                                    })
                                    .collect()
                            }),
                        )
                        .track_scroll(self.scroll.clone())
                        .size_full()
                        .py_1(),
                    )
                    .child(crate::ui::list_scrollbar("ext-panel-scrollbar", &self.scroll, cx))
                    .into_any_element()
            }
        };
        div()
            .key_context("ExtensionPanels")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .child(body)
    }
}
