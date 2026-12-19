use super::{ApprovalLink, ApprovalLinkError};
use crate::identifiers::ResourceId;

fn resource(id: &str) -> ResourceId {
    ResourceId::new(id)
}

#[test]
fn each_link_round_trips_through_its_url() {
    let links = [
        ApprovalLink::Permissions("proposal-6f1c2d3e-0000-4000-8000-000000000001".to_owned()),
        ApprovalLink::ModelInvocation(resource("resource:skill_1")),
        ApprovalLink::EvalBudget,
    ];
    for link in links {
        assert_eq!(
            ApprovalLink::parse(&link.url()),
            Ok(link.clone()),
            "{link:?}"
        );
    }
}

#[test]
fn urls_name_the_kind_and_the_stable_id() {
    assert_eq!(
        ApprovalLink::Permissions("proposal-1".to_owned()).url(),
        "kitling://approval/permissions.proposal-1"
    );
    assert_eq!(
        ApprovalLink::ModelInvocation(resource("resource-1")).url(),
        "kitling://approval/model-invocation.resource-1"
    );
    assert_eq!(
        ApprovalLink::EvalBudget.url(),
        "kitling://approval/eval-budget"
    );
}

#[test]
fn the_scheme_is_case_insensitive_and_nothing_else_is() {
    assert_eq!(
        ApprovalLink::parse("KITLING://approval/eval-budget"),
        Ok(ApprovalLink::EvalBudget)
    );
    assert_eq!(
        ApprovalLink::parse("kitling://Approval/eval-budget"),
        Err(ApprovalLinkError::NotAnApproval)
    );
    assert_eq!(
        ApprovalLink::parse("kitling://approval/Eval-Budget"),
        Err(ApprovalLinkError::Malformed)
    );
}

#[test]
fn other_schemes_are_not_kitling_links() {
    for url in [
        "https://approval/eval-budget",
        "http://kitling/approval/eval-budget",
        "file:///approval/eval-budget",
        "kitlingx://approval/eval-budget",
        "kitling:approval/eval-budget",
        "kitling:/approval/eval-budget",
        "",
    ] {
        assert_eq!(
            ApprovalLink::parse(url),
            Err(ApprovalLinkError::NotKitling),
            "{url}"
        );
    }
}

#[test]
fn a_kitling_link_to_anything_but_an_approval_is_refused() {
    for url in [
        "kitling://skill/review",
        "kitling://approvals/eval-budget",
        "kitling://approval",
        "kitling://user@approval/eval-budget",
        "kitling://approval:80/eval-budget",
    ] {
        assert_eq!(
            ApprovalLink::parse(url),
            Err(ApprovalLinkError::NotAnApproval),
            "{url}"
        );
    }
}

#[track_caller]
fn assert_malformed(urls: &[&str]) {
    for url in urls {
        assert_eq!(
            ApprovalLink::parse(url),
            Err(ApprovalLinkError::Malformed),
            "{url}"
        );
    }
}

#[test]
fn a_link_needs_exactly_one_path_segment() {
    assert_malformed(&[
        "kitling://approval/",
        "kitling://approval/eval-budget/",
        "kitling://approval/eval-budget/allow",
        "kitling://approval/permissions.proposal-1/allow",
        "kitling://approval//eval-budget",
        "kitling://approval/../eval-budget",
    ]);
}

/// They carry nothing a decision needs, and could carry a crafted one.
#[test]
fn a_link_with_a_query_or_fragment_is_malformed() {
    assert_malformed(&[
        "kitling://approval/eval-budget?allow=true",
        "kitling://approval/eval-budget#allow",
    ]);
}

#[test]
fn percent_encoded_characters_are_never_decoded() {
    assert_malformed(&[
        "kitling://approval/eval%2Dbudget",
        "kitling://approval/permissions.proposal%2F1",
        "kitling://approval/permissions.proposal-1%00",
    ]);
}

#[test]
fn spaces_and_characters_outside_the_id_alphabet_are_malformed() {
    assert_malformed(&[
        "kitling://approval/eval budget",
        "kitling://approval/permissions.proposal 1",
        "kitling://approval/model-invocation.résumé",
    ]);
}

#[test]
fn unknown_kinds_and_missing_or_stray_ids_are_malformed() {
    assert_malformed(&[
        "kitling://approval/allow-everything",
        "kitling://approval/trust.proposal-1",
        "kitling://approval/permissions",
        "kitling://approval/permissions.",
        "kitling://approval/model-invocation.",
        "kitling://approval/eval-budget.today",
        "kitling://approval/permissions.a.b",
    ]);
}

#[test]
fn an_overlong_id_is_refused() {
    let long = format!("kitling://approval/permissions.{}", "a".repeat(129));
    assert_eq!(
        ApprovalLink::parse(&long),
        Err(ApprovalLinkError::Malformed)
    );
    let longest = format!("kitling://approval/permissions.{}", "a".repeat(128));
    assert_eq!(
        ApprovalLink::parse(&longest),
        Ok(ApprovalLink::Permissions("a".repeat(128)))
    );
}
