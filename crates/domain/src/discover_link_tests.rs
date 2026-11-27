use super::{DiscoverLink, DiscoverLinkError};

fn link(owner: &str, repository: &str, skill: Option<&str>) -> DiscoverLink {
    DiscoverLink::new(owner, repository, skill).unwrap_or_else(|error| panic!("{error}"))
}

#[test]
fn each_link_round_trips_through_its_url() {
    for link in [
        link("mattpocock", "skills", None),
        link("mattpocock", "skills", Some("grill-me")),
        link("affaan-m", "ECC", None),
        link("acme", "kit.v2", Some("skill_one")),
    ] {
        assert_eq!(
            DiscoverLink::parse(&link.url()),
            Ok(link.clone()),
            "{link:?}"
        );
    }
}

/// The path is kitling.ai/skills' own, so the website links to the app by its start alone.
#[test]
fn urls_follow_the_websites_paths() {
    assert_eq!(
        link("mattpocock", "skills", None).url(),
        "kitling://discover/mattpocock/skills"
    );
    assert_eq!(
        link("mattpocock", "skills", Some("grill-me")).url(),
        "kitling://discover/mattpocock/skills/grill-me"
    );
}

#[test]
fn the_scheme_is_case_insensitive_and_names_keep_their_case() {
    assert_eq!(
        DiscoverLink::parse("KITLING://discover/Acme/Kit"),
        Ok(link("Acme", "Kit", None))
    );
    assert_eq!(
        DiscoverLink::parse("kitling://Discover/acme/kit"),
        Err(DiscoverLinkError::NotDiscover)
    );
}

#[test]
fn other_urls_are_not_discover_links() {
    let cases = [
        ("https://discover/acme/kit", DiscoverLinkError::NotKitling),
        ("kitling-discover/acme/kit", DiscoverLinkError::NotKitling),
        (
            "kitling://approval/eval-budget",
            DiscoverLinkError::NotDiscover,
        ),
        (
            "kitling://discoverx/acme/kit",
            DiscoverLinkError::NotDiscover,
        ),
        ("kitling://discover", DiscoverLinkError::NotDiscover),
    ];
    for (url, error) in cases {
        assert_eq!(DiscoverLink::parse(url), Err(error), "{url}");
    }
}

/// A link names one entry exactly: anything that could mean something else is refused, never
/// trimmed or decoded into a different name.
#[test]
fn anything_but_two_or_three_plain_segments_is_malformed() {
    for url in [
        "kitling://discover/",
        "kitling://discover/acme",
        "kitling://discover/acme/",
        "kitling://discover//kit",
        "kitling://discover/acme/kit/",
        "kitling://discover/acme/kit/skill/more",
        "kitling://discover/acme/kit?install=1",
        "kitling://discover/acme/kit#top",
        "kitling://discover/acme/k%69t",
        "kitling://discover/acme/kit name",
        "kitling://discover/../kit",
        "kitling://discover/acme/./skill",
        "kitling://discover/acme/kit/..",
        "kitling://discover/acme/kit\\skill",
    ] {
        assert_eq!(
            DiscoverLink::parse(url),
            Err(DiscoverLinkError::Malformed),
            "{url}"
        );
    }
    let long = "a".repeat(101);
    assert_eq!(
        DiscoverLink::parse(&format!("kitling://discover/acme/{long}")),
        Err(DiscoverLinkError::Malformed)
    );
    assert_eq!(
        DiscoverLink::parse(&format!("kitling://discover/acme/{}", "a".repeat(100))),
        Ok(link("acme", &"a".repeat(100), None))
    );
}
