//! Verify scenarios for the Discover route (docs/agent-verification.md). Both executors install
//! the real catalog over an always-offline transport, so Discover shows its real offline state:
//! the bundled catalog and directory, never the loading skeleton. The `picks` seed lists the
//! sandbox's picks in place of the bundled catalog's none.

use super::discover_presenters::{ADDED, NAME_IN_LIBRARY};
use crate::verify::scenario::{DiscoverLinkSeed, LIBRARY_FIXTURE, Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

/// The directory's code-review skill (mattpocock/skills), as a search result's card: the
/// fixture Library has a Code Review of its own.
const CODE_REVIEW: &str =
    "discover-result-repository-mattpocock/skills/skills/engineering/code-review";

/// A query for the element with `id`.
fn by_id(id: &str) -> Query {
    Query {
        id: Some(id.to_owned()),
        ..Query::default()
    }
}

/// The Discover route's scenarios.
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let offline = Scenario::new(ScenarioRoute::Discover, "offline", Seed::EmptyLibrary)?
        .expect(Expectation::Present(
            Query::role(RoleName::Textbox).named("Search"),
        ))
        .expect(Expectation::Absent(Query::name("Loading picks")))
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("Popular"),
        ))
        // Screen readers find the page by its heading, which is not drawn.
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("Discover"),
        ));
    let search = || Query::role(RoleName::Textbox).named("Search");
    Ok(vec![
        offline,
        // An install that cannot fetch says why on its card, as an alert, in plain words: here
        // no Library is open. Its one action is Choose Library, in Install's place: Try again
        // could not succeed.
        Scenario::new(
            ScenarioRoute::Discover,
            "install-failed",
            Seed::EmptyLibrary,
        )?
        .act(Act::Click(
            Query::role(RoleName::Button).named("Install find-skills"),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Alert)).named("Choose a Library first"),
        ))
        .expect(Expectation::Count {
            query: Query::role(RoleName::Button).named("Install find-skills"),
            count: 0,
        })
        .expect(Expectation::Count {
            query: Query::role(RoleName::Button).named("Choose Library"),
            count: 1,
        })
        .expect(Expectation::Absent(
            Query::role(RoleName::Button).named("Try again"),
        )),
        // Typing searches the offline catalog; the field offers clearing it. A heading counts the
        // results beside the filter by kind, and the sort, which orders only Popular, goes.
        Scenario::new(ScenarioRoute::Discover, "search", Seed::EmptyLibrary)?
            .act(Act::Type {
                target: search(),
                text: "review".to_owned(),
            })
            .expect(Expectation::Focused(search()))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Clear search"),
            ))
            .expect(Expectation::Present(Query {
                id: Some("discover-result-count".to_owned()),
                ..Query::role(RoleName::Native(gpui::Role::Status))
            }))
            .expect(Expectation::Absent(
                Query::role(RoleName::Button).named("Sort: Most installs"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Tab)).named("Collections"),
            )),
        // The page as a person first meets it: Kitling picks, reviewed, each with Install, above
        // Popular (below the fold at compact width).
        Scenario::new(ScenarioRoute::Discover, "picks", Seed::Picks)?
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Kitling picks"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Install Release notes"),
            )),
        // A pick the Library already installed says "Added", with its check, in Install's place;
        // the other picks keep Install.
        Scenario::new(ScenarioRoute::Discover, "added", Seed::PicksFollowed)?
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label)).named(ADDED),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Button).named("Install Release notes"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Install Meeting notes"),
            )),
        // A refresh of the picks fails: the picks stay, with an inline status and its Try
        // again, never a full-page error. Four picks, so no card's button is cut by the
        // compact window's bottom edge.
        Scenario::new(ScenarioRoute::Discover, "refresh-failed", Seed::Picks)?
            .fault(ReadFault::catalog(FaultAnswer::Fail))
            .expect(Expectation::Present(Query {
                id: Some("discover-refresh-failed".to_owned()),
                ..Query::role(RoleName::Native(gpui::Role::Status))
            }))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Try again"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Install Release notes"),
            ))
            .expect(Expectation::Absent(Query::role(RoleName::Native(
                gpui::Role::Alert,
            )))),
        // The sort menu names every order.
        Scenario::new(ScenarioRoute::Discover, "sort-menu", Seed::EmptyLibrary)?
            .act(Act::Click(
                Query::role(RoleName::Button).named("Sort: Most installs"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Menuitem),
                count: 4,
            }),
    ]
    .into_iter()
    .chain(page_scenarios()?)
    .chain(link_scenarios()?)
    .collect())
}

/// The pages inside Discover, and its empty search.
/// The app opened from a Discover link while it showed the Library (`kitling://discover/…`, the
/// website's Open in Kitling): the page the link names, where Install is the user's to press; or,
/// for a repository the directory doesn't list, Discover's list and a notice saying so.
fn link_scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let back = || Query::role(RoleName::Button).named("Back to Discover");
    Ok(vec![
        Scenario::new(
            ScenarioRoute::Resources,
            "discover-link-skill",
            Seed::DiscoverLink(DiscoverLinkSeed::Skill),
        )?
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("grill-me"),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Button).named("Install grill-me"),
        ))
        .expect(Expectation::Present(by_id("discover-trust")))
        .expect(Expectation::Present(back())),
        Scenario::new(
            ScenarioRoute::Resources,
            "discover-link-collection",
            Seed::DiscoverLink(DiscoverLinkSeed::Collection),
        )?
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("heygen-com/hyperframes"),
        ))
        .expect(Expectation::Present(by_id("discover-bundle-install")))
        .expect(Expectation::Present(back())),
        Scenario::new(
            ScenarioRoute::Resources,
            "discover-link-missing",
            Seed::DiscoverLink(DiscoverLinkSeed::Missing),
        )?
        // The notice (`NOT_IN_DIRECTORY`) is a toast, which the accessibility tree doesn't
        // hold, so the shot shows it; the page stays on Discover's lists.
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("Popular"),
        ))
        .expect(Expectation::Absent(back())),
    ])
}

fn page_scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let search = || Query::role(RoleName::Textbox).named("Search");
    Ok(vec![
        // A skill's card opens its page: crumbs back to Discover in the toolbar beside the
        // search field, its name, and a side panel with Install, where it goes, the trust note, and its facts.
        Scenario::new(ScenarioRoute::Discover, "skill", Seed::EmptyLibrary)?
            .act(Act::Click(by_id(
                "discover-result-repository-vercel-labs/skills/skills/find-skills-open",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Back to Discover"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("find-skills"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Install find-skills"),
            ))
            .expect(Expectation::Present(by_id("discover-trust")))
            .expect(Expectation::Present(by_id("discover-fact-Installs")))
            .expect(Expectation::Present(search())),
        // A collection's card opens its page: Install all lives there, with the trust note, over
        // its skills in a list. Seven skills: the whole list fits the window.
        Scenario::new(ScenarioRoute::Discover, "collection", Seed::EmptyLibrary)?
            .act(Act::Click(by_id(
                "discover-result-bundle-heygen-com/hyperframes-open",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("heygen-com/hyperframes"),
            ))
            .expect(Expectation::Present(by_id("discover-bundle-install")))
            .expect(Expectation::Present(by_id("discover-trust")))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Back to Discover"),
            )),
        // The Library has a skill named code-review (adopted, followed from no source): a search
        // finds the directory's code-review as "In your Library", with no Install on its card.
        Scenario::new(
            ScenarioRoute::Discover,
            "in-your-library",
            Seed::Fixture(LIBRARY_FIXTURE.to_owned()),
        )?
        .act(Act::Type {
            target: search(),
            text: "code-review".to_owned(),
        })
        .expect(Expectation::Present(by_id(&format!(
            "{CODE_REVIEW}-in-library"
        ))))
        .expect(Expectation::Absent(
            Query::role(RoleName::Button).named("Install code-review"),
        )),
        // Its page leads with Open in Library; Install stays, and says it asks Keep yours or
        // Replace before anything is added.
        Scenario::new(
            ScenarioRoute::Discover,
            "in-your-library-page",
            Seed::Fixture(LIBRARY_FIXTURE.to_owned()),
        )?
        .act(Act::Type {
            target: search(),
            text: "code-review".to_owned(),
        })
        .act(Act::Click(by_id(&format!("{CODE_REVIEW}-open"))))
        .expect(Expectation::Present(
            Query::role(RoleName::Button).named("Open in Library"),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Button).named("Install code-review"),
        ))
        .expect(Expectation::Present(Query::name(NAME_IN_LIBRARY))),
        // A search that finds nothing says so in the middle of the page, with Clear search.
        Scenario::new(ScenarioRoute::Discover, "no-matches", Seed::EmptyLibrary)?
            .act(Act::Type {
                target: search(),
                text: "zzzzqqqq".to_owned(),
            })
            .expect(Expectation::Present(by_id("discover-no-matches")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Button).named("Clear search"),
                count: 2,
            }),
    ])
}
