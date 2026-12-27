//! Settings → Agent access, the "Eval budget" panel, shown while "Agents can run evals" is on.
//!
//! Each row saves when Return is pressed in one of its fields or focus leaves it. A value that
//! doesn't parse, or a day smaller than one run, is not saved and says why under its row; it is
//! tried again when the other row saves, and the fields show the saved budget again only once it
//! changes elsewhere.
//!
//! Under the rows, what every agent's runs spent today, read from the open Library's spend
//! ledger again whenever its status changes (a run's spend is recorded when it ends) and on a
//! new day.

use super::agents_settings::{
    BUDGET_PER_DAY_DESCRIPTION, BUDGET_PER_DAY_LABEL, BUDGET_PER_RUN_DESCRIPTION,
    BUDGET_PER_RUN_LABEL, DOLLARS_PER_DAY, DOLLARS_PER_RUN, NO_DOLLAR_LIMIT, TOKENS_PER_DAY,
    TOKENS_PER_RUN, check_budget_order, format_dollars, format_tokens, parse_dollars, parse_tokens,
    spent_today_line,
};
use super::settings_route::SettingsRoute;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::shell::shell_state::WindowWidth;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone as StatusTone, status_line};
use gpui::{
    App, Axis, Context, Entity, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use runtime::preferences::{AgentEvalBudget, SpendLimit};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BudgetRow {
    PerRun,
    PerDay,
}

impl BudgetRow {
    const fn other(self) -> Self {
        match self {
            Self::PerRun => Self::PerDay,
            Self::PerDay => Self::PerRun,
        }
    }

    const fn limit(self, budget: &AgentEvalBudget) -> SpendLimit {
        match self {
            Self::PerRun => budget.per_run,
            Self::PerDay => budget.per_day,
        }
    }

    const fn with(self, budget: AgentEvalBudget, limit: SpendLimit) -> AgentEvalBudget {
        match self {
            Self::PerRun => AgentEvalBudget {
                per_run: limit,
                ..budget
            },
            Self::PerDay => AgentEvalBudget {
                per_day: limit,
                ..budget
            },
        }
    }
}

pub(crate) fn typed_budget(
    budget: AgentEvalBudget,
    row: BudgetRow,
    tokens: &str,
    dollars: &str,
) -> Result<AgentEvalBudget, &'static str> {
    let limit = SpendLimit {
        tokens: parse_tokens(tokens)?,
        usd_cents: parse_dollars(dollars)?,
    };
    let budget = row.with(budget, limit);
    check_budget_order(&budget)?;
    Ok(budget)
}

struct Fields {
    tokens: Entity<InputState>,
    dollars: Entity<InputState>,
}

pub(crate) struct AgentEvalBudgetView {
    settings_route: Entity<SettingsRoute>,
    fields: Option<[Fields; 2]>,
    shown: AgentEvalBudget,
    errors: [Option<SharedString>; 2],
    refused: [Option<(String, String)>; 2],
    library: Option<Entity<LibrarySessionController>>,
    spent_today: Option<u64>,
    /// The day `spent_today` was last read for.
    spend_day: chrono::NaiveDate,
    spend_read: Option<gpui::Task<()>>,
    subscriptions: Vec<Subscription>,
}

const ROWS: [BudgetRow; 2] = [BudgetRow::PerRun, BudgetRow::PerDay];

const fn index(row: BudgetRow) -> usize {
    match row {
        BudgetRow::PerRun => 0,
        BudgetRow::PerDay => 1,
    }
}

impl AgentEvalBudgetView {
    pub(crate) fn new(
        settings_route: Entity<SettingsRoute>,
        library: Option<Entity<LibrarySessionController>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let shown = settings_route.read(cx).preferences().agent_evals.budget;
        let mut subscriptions = Vec::new();
        if let Some(library) = &library {
            subscriptions.push(cx.subscribe(library, |this, _, event, cx| match event {
                LibrarySessionEvent::Attached(_) | LibrarySessionEvent::StatusUpdated => {
                    this.read_spent_today(cx);
                }
                LibrarySessionEvent::Detached => {
                    this.spent_today = None;
                    this.spend_read = None;
                    cx.notify();
                }
                LibrarySessionEvent::Query(_)
                | LibrarySessionEvent::ResourcePageAccepted
                | LibrarySessionEvent::ProjectAdded(_) => {}
            }));
        }
        let mut view = Self {
            settings_route,
            fields: None,
            shown,
            errors: [None, None],
            refused: [None, None],
            library,
            spent_today: None,
            spend_day: crate::features::relative_time::today(cx),
            spend_read: None,
            subscriptions,
        };
        view.read_spent_today(cx);
        view
    }

    /// Settings stays open for days: yesterday's spend is not today's.
    fn follow_the_day(&mut self, cx: &Context<Self>) {
        let today = crate::features::relative_time::today(cx);
        if self.spend_day != today {
            self.spend_day = today;
            self.spent_today = None;
            self.read_spent_today(cx);
        }
    }

    fn read_spent_today(&mut self, cx: &Context<Self>) {
        let Some(handle) = self
            .library
            .as_ref()
            .and_then(|library| library.read(cx).request_handle(cx))
        else {
            return;
        };
        let read = handle.read_agent_eval_spent_today(cx);
        self.spend_read = Some(cx.spawn(async move |this, cx| {
            let spent = read.await;
            let _ = this.update(cx, |this, cx| {
                match spent {
                    Ok(tokens) => this.spent_today = Some(tokens),
                    Err(error) => tracing::warn!(%error, "could not read today's agent eval spend"),
                }
                cx.notify();
            });
        }));
    }

    fn saved(&self, cx: &Context<Self>) -> AgentEvalBudget {
        self.settings_route
            .read(cx)
            .preferences()
            .agent_evals
            .budget
    }

    fn fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.fields.is_some() {
            return;
        }
        let budget = self.shown;
        let fields = ROWS.map(|row| {
            let limit = row.limit(&budget);
            let tokens =
                cx.new(|cx| InputState::new(window, cx).default_value(format_tokens(limit.tokens)));
            let dollars = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(NO_DOLLAR_LIMIT)
                    .default_value(format_dollars(limit.usd_cents))
            });
            for input in [&tokens, &dollars] {
                // Typing clears the row's error; Return or leaving the field saves the row.
                self.subscriptions.push(cx.subscribe_in(
                    input,
                    window,
                    move |this, _, event, window, cx| match event {
                        InputEvent::Change => this.clear_error_if_edited(row, cx),
                        InputEvent::PressEnter { .. } | InputEvent::Blur => {
                            this.save(row, window, cx);
                        }
                        InputEvent::Focus => {}
                    },
                ));
            }
            Fields { tokens, dollars }
        });
        // A budget saved elsewhere (another window) refills the fields.
        self.subscriptions.push(cx.observe_in(
            &self.settings_route,
            window,
            |this, _, window, cx| {
                let saved = this.saved(cx);
                if saved != this.shown {
                    this.show(saved, window, cx);
                }
            },
        ));
        self.fields = Some(fields);
    }

    fn show(&mut self, budget: AgentEvalBudget, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = budget;
        self.errors = [None, None];
        self.refused = [None, None];
        for row in ROWS {
            self.fill(row, window, cx);
        }
        cx.notify();
    }

    fn fill(&self, row: BudgetRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = self.fields.as_ref().map(|fields| &fields[index(row)]) else {
            return;
        };
        let limit = row.limit(&self.shown);
        fields.tokens.update(cx, |state, cx| {
            state.set_value(format_tokens(limit.tokens), window, cx);
        });
        fields.dollars.update(cx, |state, cx| {
            state.set_value(format_dollars(limit.usd_cents), window, cx);
        });
    }

    fn typed(&self, row: BudgetRow, cx: &App) -> Option<(String, String)> {
        self.fields.as_ref().map(|fields| {
            let fields = &fields[index(row)];
            (
                fields.tokens.read(cx).value().to_string(),
                fields.dollars.read(cx).value().to_string(),
            )
        })
    }

    /// Clears `row`'s error once its fields differ from what was refused. An input reports a
    /// change on Return too, which must not clear the error Return just showed.
    fn clear_error_if_edited(&mut self, row: BudgetRow, cx: &mut Context<Self>) {
        if self.errors[index(row)].is_some() && self.typed(row, cx) != self.refused[index(row)] {
            self.errors[index(row)] = None;
            self.refused[index(row)] = None;
            cx.notify();
        }
    }

    fn save(&mut self, row: BudgetRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tokens, dollars)) = self.typed(row, cx) else {
            return;
        };
        let saved = self.saved(cx);
        match typed_budget(saved, row, &tokens, &dollars) {
            Err(problem) => {
                self.errors[index(row)] = Some(problem.into());
                self.refused[index(row)] = Some((tokens, dollars));
                cx.notify();
            }
            Ok(budget) => {
                self.errors[index(row)] = None;
                self.refused[index(row)] = None;
                if budget != saved {
                    self.settings_route.update(cx, |settings, cx| {
                        let evals = settings.preferences().agent_evals;
                        settings.set_agent_evals(
                            runtime::preferences::AgentEvalSettings { budget, ..evals },
                            cx,
                        );
                    });
                }
                // Shows the value as stored: `2000000` becomes `2,000,000`.
                self.shown = budget;
                self.fill(row, window, cx);
                cx.notify();
                // What was refused in the other row may fit beside this one.
                let other = row.other();
                if self.refused[index(other)].is_some() {
                    self.save(other, window, cx);
                }
            }
        }
    }

    fn render_row(&self, row: BudgetRow, layout: Axis, cx: &Context<Self>) -> impl IntoElement {
        let (id, title, description, tokens_label, dollars_label) = match row {
            BudgetRow::PerRun => (
                "agent-eval-budget-run",
                BUDGET_PER_RUN_LABEL,
                BUDGET_PER_RUN_DESCRIPTION,
                TOKENS_PER_RUN,
                DOLLARS_PER_RUN,
            ),
            BudgetRow::PerDay => (
                "agent-eval-budget-day",
                BUDGET_PER_DAY_LABEL,
                BUDGET_PER_DAY_DESCRIPTION,
                TOKENS_PER_DAY,
                DOLLARS_PER_DAY,
            ),
        };
        let unit = |text: &'static str| {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let field = self.fields.as_ref().map(|fields| {
            let fields = &fields[index(row)];
            h_flex()
                .id(SharedString::from(format!("{id}-fields")))
                .test_support()
                .gap_2()
                .child(
                    Input::new(&fields.tokens)
                        .aria_label(tokens_label)
                        .suffix(unit("tokens"))
                        .w(px(180.))
                        .small(),
                )
                .child(
                    Input::new(&fields.dollars)
                        .aria_label(dollars_label)
                        .prefix(unit("$"))
                        .w(px(100.))
                        .small(),
                )
        });
        let error = self.errors[index(row)].clone().map(|message| {
            status_line(
                SharedString::from(format!("{id}-error")),
                message,
                StatusTone::Error,
                IconName::TriangleAlert,
                cx,
            )
        });
        v_flex()
            .gap_2()
            .child(
                crate::features::settings_layout::settings_row(
                    id,
                    title,
                    description,
                    div().children(field),
                )
                .layout(layout),
            )
            .children(error)
    }
}

impl Render for AgentEvalBudgetView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.fields(window, cx);
        self.follow_the_day(cx);
        // Beside the Settings sidebar a narrow window's panel cannot hold the description and
        // both fields in one row.
        let layout = match WindowWidth::of(window.viewport_size().width) {
            WindowWidth::Narrow => Axis::Vertical,
            WindowWidth::Wide => Axis::Horizontal,
        };
        let spent = self.spent_today.map(|tokens| {
            let line = spent_today_line(tokens, self.saved(cx).per_day.tokens);
            div()
                .id("agent-eval-spent-today")
                .test_support()
                .role(gpui::Role::Status)
                .aria_label(SharedString::from(line.clone()))
                .child(announce("agent-eval-spent-today", line.clone()))
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(line)
        });
        v_flex()
            .gap_4()
            .child(self.render_row(BudgetRow::PerRun, layout, cx))
            .child(self.render_row(BudgetRow::PerDay, layout, cx))
            .children(spent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::settings::agents_settings::{
        DAY_UNDER_RUN, DOLLARS_PROBLEM, TOKENS_PROBLEM,
    };

    #[test]
    fn a_row_replaces_its_own_limit_or_says_why_it_cant() {
        let budget = AgentEvalBudget::DEFAULT;
        assert_eq!(
            typed_budget(budget, BudgetRow::PerRun, "500,000", "2.50"),
            Ok(AgentEvalBudget {
                per_run: SpendLimit {
                    tokens: 500_000,
                    usd_cents: Some(250),
                },
                ..budget
            })
        );
        assert_eq!(
            typed_budget(budget, BudgetRow::PerDay, "3000000", ""),
            Ok(AgentEvalBudget {
                per_day: SpendLimit {
                    tokens: 3_000_000,
                    usd_cents: None,
                },
                ..budget
            })
        );
        for (row, tokens, dollars, problem) in [
            (BudgetRow::PerRun, "", "", TOKENS_PROBLEM),
            (BudgetRow::PerRun, "lots", "", TOKENS_PROBLEM),
            (BudgetRow::PerDay, "3000000", "free", DOLLARS_PROBLEM),
            (BudgetRow::PerRun, "20,000,000", "", DAY_UNDER_RUN),
            (BudgetRow::PerDay, "1,000", "", DAY_UNDER_RUN),
        ] {
            assert_eq!(
                typed_budget(budget, row, tokens, dollars),
                Err(problem),
                "{row:?} {tokens:?} {dollars:?}"
            );
        }
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;
    use crate::routes::settings::agents_settings::{DAY_UNDER_RUN, TOKENS_PROBLEM};
    use desktop_app::account_session::AccountRuntime;
    use desktop_app::preference_writer::current_agent_evals;

    fn type_into(
        view: &Entity<AgentEvalBudgetView>,
        row: BudgetRow,
        tokens: &str,
        dollars: &str,
        cx: &mut gpui::VisualTestContext,
    ) {
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                let Some(fields) = &view.fields else {
                    panic!("the fields are built on first render");
                };
                let fields = &fields[index(row)];
                let (tokens_field, dollars_field) = (fields.tokens.clone(), fields.dollars.clone());
                tokens_field.update(cx, |state, cx| state.set_value(tokens, window, cx));
                dollars_field.update(cx, |state, cx| state.set_value(dollars, window, cx));
                view.save(row, window, cx);
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn yesterdays_spend_is_not_shown_as_todays(cx: &mut gpui::TestAppContext) {
        use crate::features::relative_time::{PinnedClock, VERIFY_NOW_MS};
        const HOUR_MS: i64 = 60 * 60_000;
        cx.update(gpui_component::init);
        cx.set_global(PinnedClock(VERIFY_NOW_MS));
        let (view, cx) = cx.add_window_view(|_, cx| {
            let route = cx.new(|cx| SettingsRoute::new(AccountRuntime::shared(cx), cx));
            AgentEvalBudgetView::new(route, None, cx)
        });
        view.update(cx, |view, _| view.spent_today = Some(1_500));
        for (hours, shown) in [(0, true), (1, true), (24, false)] {
            cx.set_global(PinnedClock(VERIFY_NOW_MS + hours * HOUR_MS));
            assert_eq!(
                crate::test_harness::drawn("agent-eval-spent-today", cx),
                shown,
                "{hours} hours later"
            );
        }
    }

    #[gpui::test]
    fn a_refused_row_is_saved_once_the_other_makes_room(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let route = cx.new(|cx| SettingsRoute::new(AccountRuntime::shared(cx), cx));
            AgentEvalBudgetView::new(route, None, cx)
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let per_run = |cx: &mut gpui::VisualTestContext| {
            let shown = view.read_with(cx, |view, cx| {
                let shown = view.typed(BudgetRow::PerRun, cx).map(|(tokens, _)| tokens);
                (shown, view.errors[index(BudgetRow::PerRun)].clone())
            });
            let saved = cx.update(|_, cx| current_agent_evals(cx).0.budget.per_run.tokens);
            (shown, saved)
        };
        let default = AgentEvalBudget::DEFAULT.per_run.tokens;

        type_into(&view, BudgetRow::PerRun, "20000000", "", cx);
        let refused = (Some("20000000".to_owned()), Some(DAY_UNDER_RUN.into()));
        assert_eq!(per_run(cx), (refused.clone(), default));
        type_into(&view, BudgetRow::PerDay, "15000000", "", cx);
        assert_eq!(per_run(cx), (refused, default), "still more than a day");
        type_into(&view, BudgetRow::PerDay, "30000000", "", cx);
        assert_eq!(
            per_run(cx),
            ((Some("20,000,000".to_owned()), None), 20_000_000)
        );
    }

    #[gpui::test]
    fn saving_a_row_stores_the_budget_or_says_why_not(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let route = cx.new(|cx| SettingsRoute::new(AccountRuntime::shared(cx), cx));
            AgentEvalBudgetView::new(route, None, cx)
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        type_into(&view, BudgetRow::PerRun, "500000", "$2.5", cx);
        cx.update(|_, cx| {
            let (settings, error) = current_agent_evals(cx);
            assert_eq!(error, None);
            assert_eq!(
                settings.budget.per_run,
                SpendLimit {
                    tokens: 500_000,
                    usd_cents: Some(250),
                }
            );
            assert_eq!(settings.budget.per_day, AgentEvalBudget::DEFAULT.per_day);
        });
        view.read_with(cx, |view, cx| {
            let Some(fields) = &view.fields else {
                panic!("fields");
            };
            assert_eq!(fields[0].tokens.read(cx).value().as_ref(), "500,000");
            assert_eq!(fields[0].dollars.read(cx).value().as_ref(), "2.50");
            assert_eq!(view.errors, [None, None]);
        });

        type_into(&view, BudgetRow::PerDay, "lots", "", cx);
        cx.update(|_, cx| {
            assert_eq!(
                current_agent_evals(cx).0.budget.per_day,
                AgentEvalBudget::DEFAULT.per_day,
                "nothing is saved"
            );
        });
        view.read_with(cx, |view, _| {
            assert_eq!(view.errors, [None, Some(TOKENS_PROBLEM.into())]);
        });
        let shown = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "agent-eval-budget-day-error")
                .label()
                .map(ToOwned::to_owned)
        });
        assert_eq!(shown.as_deref(), Some(TOKENS_PROBLEM));
    }
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;
    use desktop_app::account_session::AccountRuntime;

    #[gpui::test]
    fn return_saves_the_row_and_its_error_stays_until_an_edit(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let route = cx.new(|cx| SettingsRoute::new(AccountRuntime::shared(cx), cx));
            AgentEvalBudgetView::new(route, None, cx)
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let input = view.read(cx).fields.as_ref().map(|f| f[1].tokens.clone());
            let Some(input) = input else {
                panic!("the fields are built on first render");
            };
            input.update(cx, |state, cx| state.focus(window, cx));
        });
        cx.simulate_input("x");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.errors[1].as_deref(),
                Some(super::super::agents_settings::TOKENS_PROBLEM)
            );
        });
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.errors[1], None));
    }
}
