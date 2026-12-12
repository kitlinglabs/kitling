//! The parts every Discover page is built from: the toolbar (the page's title, or its crumbs on a
//! page inside it), a section's heading with its caption, the trust note, the refresh banner, a
//! list row, and a skill's or plugin's page with its side panel.

use super::discover_presenters::{CardNumber, DISCOVER, Stat, crumb_label, monogram};
use super::discover_view::{DETAIL_WIDTH, DiscoverView, SourceAddress};
use desktop_ui::primitives::button::{DOWNLOAD_ICON_PATH, toolbar_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::muted_line;
use desktop_ui::tokens::PAGE_GUTTER;
use gpui::{AnyElement, App, Context, FontWeight, Role, SharedString, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, Icon, IconName, h_flex, v_flex};

const LIST_ROW_HEIGHT: f32 = 56.;
const ASIDE_WIDTH: f32 = 260.;
const MAIN_MIN_WIDTH: f32 = 320.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TileSize {
    Card,
    Page,
}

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
    pub(super) caption: Option<String>,
    pub(super) trust: Trust,
    pub(super) facts: Vec<(&'static str, String)>,
    pub(super) status: Vec<AnyElement>,
    pub(super) body: Option<AnyElement>,
}

impl DiscoverView {
    pub(super) fn tile(name: &str, size: TileSize, cx: &App) -> AnyElement {
        let theme = cx.theme();
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .map(|this| match size {
                TileSize::Card => this.size_8().rounded_lg().text_sm(),
                TileSize::Page => this.size_12().rounded_xl().text_lg(),
            })
            .bg(theme.muted)
            .text_color(theme.muted_foreground)
            .font_weight(FontWeight::SEMIBOLD)
            .child(monogram(name))
            .into_any_element()
    }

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
            .gap_2()
            .items_start()
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().flex_none().pt(px(1.)).child(Icon::new(icon).size_4()))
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

    /// "Discover", the route's level 1 heading, on its first page.
    pub(super) fn page_title() -> AnyElement {
        heading("discover-page-heading", DISCOVER, 1)
            .flex_shrink_0()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .into_any_element()
    }

    pub(super) fn row_list(
        id: &'static str,
        rows: impl IntoIterator<Item = AnyElement>,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.theme();
        v_flex()
            .id(id)
            .w_full()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .children(rows)
    }

    pub(super) fn stat(number: &CardNumber, cx: &App) -> AnyElement {
        let icon = match number.stat {
            Stat::Installs | Stat::TopSkill => Some(Icon::empty().path(DOWNLOAD_ICON_PATH)),
            Stat::Stars => Some(Icon::new(IconName::Star)),
            Stat::Plain => None,
        };
        h_flex()
            .min_w_0()
            .gap_1()
            .items_center()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .children(icon.map(|icon| div().flex_none().child(icon.size_3p5())))
            .child(div().min_w_0().truncate().child(match number.stat {
                Stat::TopSkill => format!("{} top skill", number.text),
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
        let mut fact_rows: Vec<AnyElement> = facts
            .into_iter()
            .map(|(label, value)| Self::fact_row(label, value.into_any_element(), cx))
            .collect();
        fact_rows.extend(address.map(|address| Self::source_row(address, cx)));
        let main = v_flex()
            .id("discover-detail-main")
            .test_support()
            .flex_1()
            .min_w(px(MAIN_MIN_WIDTH))
            .max_w(px(DETAIL_WIDTH))
            .gap_4()
            .child(
                h_flex()
                    .gap(px(14.))
                    .items_center()
                    .child(Self::tile(&name, TileSize::Page, cx))
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(2.))
                            .child(Self::heading(name))
                            .children(by.map(|by| muted_line("discover-detail-by", by, cx))),
                    ),
            )
            .child(div().text_sm().child(line))
            .children(status)
            .children(body);
        let aside = v_flex()
            .id("discover-detail-aside")
            .test_support()
            .role(Role::Complementary)
            .aria_label("About")
            .w(px(ASIDE_WIDTH))
            .flex_none()
            .gap_4()
            .child(v_flex().gap_2().items_start().child(control).children(
                caption.map(|caption| muted_line("discover-install-target", caption, cx)),
            ))
            .child(Self::trust_note(&trust, cx))
            .when(!fact_rows.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("discover-detail-facts")
                        .test_support()
                        .role(Role::List)
                        .aria_label("Details")
                        .gap_2()
                        .children(fact_rows),
                )
            });
        vec![
            h_flex()
                .id("discover-detail")
                .w_full()
                .flex_wrap()
                .items_start()
                .gap(px(40.))
                .child(main)
                .child(aside)
                .into_any_element(),
        ]
    }

    fn source_row(address: SourceAddress, cx: &App) -> AnyElement {
        let SourceAddress { text, page } = address;
        let value = match page {
            Some(page) => h_flex()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        // The icon says where it goes; the row has room for the rest.
                        .child(text.strip_prefix("github.com/").unwrap_or(&text).to_owned()),
                )
                .child(Self::source_link(
                    "discover-detail-address",
                    &text,
                    page,
                    cx,
                ))
                .into_any_element(),
            None => div()
                .id("discover-detail-address")
                .test_support()
                .role(Role::Label)
                .aria_label(text.clone())
                .min_w_0()
                .truncate()
                .child(text)
                .into_any_element(),
        };
        Self::fact_row("Source", value, cx)
    }

    fn fact_row(label: &'static str, value: AnyElement, cx: &App) -> AnyElement {
        h_flex()
            .id(SharedString::from(format!("discover-fact-{label}")))
            .test_support()
            .role(Role::ListItem)
            .aria_label(label)
            .min_w_0()
            .gap_4()
            .items_center()
            .justify_between()
            .text_sm()
            .child(
                div()
                    .flex_none()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(h_flex().min_w_0().justify_end().child(value))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)] // The parts every row has, in reading order.
    pub(super) fn list_item(
        &self,
        id: &str,
        key: &str,
        text: super::discover_view::RowText,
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
            .min_w_0()
            .min_h(px(LIST_ROW_HEIGHT))
            .px_4()
            .py_2()
            .gap_4()
            .items_center()
            .when(!first, |this| this.border_t_1().border_color(theme.border))
            .cursor_pointer()
            .hover(|style| style.bg(theme.list_hover))
            .focus(|style| {
                style.bg(theme.list_active).shadow(vec![gpui::BoxShadow {
                    color: theme.ring,
                    offset: gpui::point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(1.5),
                    inset: true,
                }])
            })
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
                                    .child(div().min_w_0().truncate().child(text.line))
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

#[derive(Default)]
pub(super) struct RowParts {
    pub(super) fit: Option<AnyElement>,
    pub(super) leading: Vec<AnyElement>,
    pub(super) action: Option<AnyElement>,
    pub(super) below: Option<AnyElement>,
}
