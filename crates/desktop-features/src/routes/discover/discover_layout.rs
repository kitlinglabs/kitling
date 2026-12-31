//! The parts every Discover page is built from.

use super::discover_presenters::{CardNumber, DISCOVER, Stat, crumb_label, facts_line};
use super::discover_view::{DiscoverView, RowText, SourceAddress};
use crate::features::document_canvas::{canvas_divider, row_hairline};
use desktop_ui::primitives::button::{
    CHIP_HEIGHT, DOWNLOAD_ICON_PATH, external_link, toolbar_button,
};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::selectable_surface::focus_band;
use desktop_ui::primitives::status::muted_line;
use desktop_ui::tokens::PAGE_GUTTER;
use gpui::{AnyElement, App, Context, FontWeight, Role, SharedString, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};

const LIST_ROW_HEIGHT: f32 = 56.;

pub(super) enum Trust {
    Reviewed,
    Unreviewed(&'static str),
}

pub(super) struct DetailPage {
    pub(super) name: String,
    pub(super) by: Option<String>,
    pub(super) line: String,
    pub(super) address: Option<SourceAddress>,
    pub(super) control: AnyElement,
    /// What to know before installing it, such as a skill of its name in the Library.
    pub(super) caption: Option<&'static str>,
    /// `None` once it is installed: the advice is about installing.
    pub(super) trust: Option<Trust>,
    pub(super) facts: Vec<(&'static str, String)>,
    pub(super) status: Vec<AnyElement>,
    pub(super) body: Option<AnyElement>,
}

impl DiscoverView {
    pub(super) fn section_header(
        id: &'static str,
        heading: &'static str,
        caption: (&'static str, &'static str),
        controls: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let (caption_id, caption) = caption;
        h_flex()
            .id(id)
            .test_support()
            .flex_wrap()
            .gap(px(12.))
            .items_end()
            .justify_between()
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(Self::section_heading(heading, heading))
                    .child(muted_line(caption_id, caption, cx).role(Role::Note)),
            )
            .child(h_flex().gap(px(8.)).items_center().children(controls))
            .into_any_element()
    }

    pub(super) fn trust_note(trust: &Trust, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (icon, text) = match trust {
            Trust::Reviewed => (IconName::CircleCheck, "Reviewed by Kitling."),
            Trust::Unreviewed(note) => (IconName::Info, *note),
        };
        h_flex()
            .id("discover-trust")
            .test_support()
            .role(Role::Note)
            .aria_label(text)
            .gap_1p5()
            .items_start()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .flex_none()
                    .pt(px(1.))
                    .child(Icon::new(icon).size_3p5()),
            )
            .child(div().flex_1().min_w_0().child(text))
            .into_any_element()
    }

    pub(super) fn banner(content: AnyElement, cx: &App) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .id("discover-banner")
            .flex_none()
            .gap_2()
            .items_center()
            .px(px(PAGE_GUTTER))
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .text_color(theme.muted_foreground)
            .child(Icon::new(IconName::Info).size_4())
            .child(div().flex_1().min_w_0().child(content))
            .into_any_element()
    }

    pub(super) fn crumbs(trail: Vec<String>, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let last = trail.len().saturating_sub(1);
        let mut row = h_flex()
            .id("discover-crumbs")
            .test_support()
            .role(Role::Navigation)
            .aria_label("Breadcrumb")
            .min_w_0()
            .gap_1()
            .items_center();
        for (index, name) in trail.into_iter().enumerate() {
            if index > 0 {
                row = row.child(
                    Icon::new(IconName::ChevronRight)
                        .size_3p5()
                        .text_color(theme.muted_foreground),
                );
            }
            row = if index == last {
                row.child(
                    div()
                        .id("discover-crumb-current")
                        .test_support()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .role(Role::Label)
                        .aria_label(name.clone())
                        .child(name),
                )
            } else {
                let steps = last - index;
                row.child(
                    toolbar_button(SharedString::from(format!("discover-crumb-{index}")), cx)
                        .label(name.clone())
                        .accessibility_label(crumb_label(&name))
                        // Its words, not its padding, start at the gutter.
                        .when(index == 0, gpui::Styled::ml_neg_2)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.go_back(steps, window, cx);
                        })),
                )
            };
        }
        row.into_any_element()
    }

    /// Leaves `steps` pages, as Escape does once for each.
    fn go_back(&mut self, steps: usize, window: &mut Window, cx: &mut Context<Self>) {
        for _ in 0..steps {
            self.escape(window, cx);
        }
    }

    pub(super) fn page_title() -> AnyElement {
        heading("discover-page-heading", DISCOVER, 1)
            .flex_shrink_0()
            .text_base()
            .font_weight(FontWeight::SEMIBOLD)
            .into_any_element()
    }

    /// Rows as the Library's: no box around them, a hairline between, and a hover that reaches
    /// the page's edges while the words keep its gutter.
    pub(super) fn row_list(
        id: &'static str,
        rows: impl IntoIterator<Item = AnyElement>,
    ) -> gpui::Stateful<gpui::Div> {
        v_flex().id(id).mx(px(-PAGE_GUTTER)).children(rows)
    }

    pub(super) fn stat(number: &CardNumber, cx: &App) -> AnyElement {
        let icon = match number.stat {
            Stat::Installs => Some(Icon::empty().path(DOWNLOAD_ICON_PATH)),
            Stat::Stars => Some(Icon::new(IconName::Star)),
            // Says "installs" itself.
            Stat::TopSkill | Stat::Plain => None,
        };
        h_flex()
            .min_w_0()
            .gap_1()
            .items_center()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .children(icon.map(|icon| div().flex_none().child(icon.size_3p5())))
            .child(div().min_w_0().truncate().child(match number.stat {
                Stat::TopSkill => format!("Top skill: {} installs", number.text),
                _ => number.text.clone(),
            }))
            .into_any_element()
    }

    pub(super) fn chevron(cx: &App) -> AnyElement {
        Icon::new(IconName::ChevronRight)
            .size_4()
            .text_color(cx.theme().muted_foreground)
            .into_any_element()
    }

    /// An item's own page: its name with Install beside it, one line of facts, what it does,
    /// then its instructions.
    pub(super) fn detail(page: DetailPage, cx: &Context<Self>) -> Vec<AnyElement> {
        let DetailPage {
            name,
            by,
            line,
            address,
            control,
            caption,
            trust,
            facts,
            status,
            body,
        } = page;
        // The address already starts with the owner of a repository.
        let by = by.filter(|by| {
            address
                .as_ref()
                .is_none_or(|address| !address.text.contains(by.as_str()))
        });
        let facts = facts_line(&facts);
        let summary = h_flex()
            .id("discover-detail-facts")
            .test_support()
            .role(Role::Group)
            .aria_label("Details")
            .flex_wrap()
            .items_center()
            .gap_x_4()
            .min_h(px(CHIP_HEIGHT))
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .children(by.map(|by| muted_line("discover-detail-by", by, cx)))
            .children(address.map(Self::source_address))
            .children(
                (!facts.is_empty()).then(|| muted_line("discover-detail-numbers", facts, cx)),
            );
        vec![
            v_flex()
                .id("discover-detail")
                .w_full()
                .child(
                    h_flex()
                        .id("discover-detail-title")
                        .min_h(px(DETAIL_TITLE_HEIGHT))
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(div().flex_1().min_w_0().child(Self::heading(name)))
                        .child(div().flex_none().child(control)),
                )
                .child(summary)
                .children(
                    caption
                        .map(|caption| muted_line("discover-install-target", caption, cx).pt_2()),
                )
                .child(div().pt_3().text_sm().child(line))
                .when(trust.is_some() || !status.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .pt_3()
                            .gap_2()
                            .children(status)
                            .children(trust.map(|trust| Self::trust_note(&trust, cx))),
                    )
                })
                .children(body.map(|body| {
                    v_flex()
                        .pt_4()
                        .gap_4()
                        .child(canvas_divider(cx))
                        .child(body)
                }))
                .into_any_element(),
        ]
    }

    fn source_address(address: SourceAddress) -> AnyElement {
        let SourceAddress { text, page } = address;
        let shown = text.strip_prefix("github.com/").unwrap_or(&text).to_owned();
        match page {
            Some(page) => external_link("discover-detail-address", shown, page.clone())
                .xsmall()
                .px_0()
                .on_click(move |_, _, cx| cx.open_url(&page))
                .into_any_element(),
            None => div()
                .id("discover-detail-address")
                .test_support()
                .role(Role::Label)
                .aria_label(text)
                .min_w_0()
                .truncate()
                .child(shown)
                .into_any_element(),
        }
    }

    #[allow(clippy::too_many_arguments)] // The parts every row has, in reading order.
    pub(super) fn list_item(
        &self,
        id: &str,
        key: &str,
        text: RowText,
        first: bool,
        parts: RowParts,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let RowParts {
            fit,
            leading,
            action,
            below,
        } = parts;
        let focus = self.item_focus.get(key).cloned();
        h_flex()
            .id(SharedString::from(format!("{id}-open")))
            .test_support()
            // It opens the item's page, so assistive technology announces it as a link, not a
            // plain group; its Install stays a button of its own.
            .role(Role::Link)
            .aria_label(text.label)
            .when_some(focus, |this, focus| this.track_focus(&focus.tab_stop(true)))
            .relative()
            .min_w_0()
            .min_h(px(LIST_ROW_HEIGHT))
            .px(px(PAGE_GUTTER))
            .py_2()
            .gap_4()
            .items_center()
            .when(!first, |this| this.child(row_hairline(cx)))
            .cursor_pointer()
            .hover(|style| style.bg(theme.list_hover))
            .focus(|style| style.bg(theme.list_active).shadow(focus_band(cx)))
            .on_click(cx.listener(move |this, _, window, cx| open(this, window, cx)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(text.name),
                            )
                            .children(text.sub.map(|sub| {
                                div()
                                    .flex_shrink(1.)
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(sub)
                            }))
                            .children(
                                leading
                                    .into_iter()
                                    .map(|pill| div().flex_shrink_0().child(pill)),
                            ),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .map(|this| match below {
                                Some(below) => this.child(below),
                                None => this
                                    .when(!text.line.is_empty(), |this| {
                                        this.child(div().min_w_0().truncate().child(text.line))
                                    })
                                    .children(fit),
                            }),
                    ),
            )
            .children(
                text.meta
                    .map(|meta| div().flex_none().child(Self::stat(&meta, cx))),
            )
            .children(action.map(|action| {
                // A control does only its own thing: its press never reaches the row.
                div()
                    .flex_shrink_0()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(action)
            }))
            .into_any_element()
    }
}

/// As tall as a compact document page's title row.
const DETAIL_TITLE_HEIGHT: f32 = 36.;

#[derive(Default)]
pub(super) struct RowParts {
    pub(super) fit: Option<AnyElement>,
    pub(super) leading: Vec<AnyElement>,
    pub(super) action: Option<AnyElement>,
    pub(super) below: Option<AnyElement>,
}
