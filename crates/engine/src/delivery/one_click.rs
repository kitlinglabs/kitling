//! A one-click install of a new source: what the person chose when adding it, the member
//! reviews that carry those choices, and the questions a preview asks before installing.
//!
//! Permissions are decided once, when a person adds a source: every permission question of
//! every member is answered Allow or Don't allow by [`InstallChoices::allow_permissions`], so a
//! fresh install leaves nothing waiting. A member whose name the Library already uses takes
//! that Resource over when it holds the same content everywhere; otherwise the person answers
//! once ([`InstallChoices::names`]): keep theirs (the member is skipped), or replace it, so the
//! Library's Resource follows the source with the incoming files as its newest version and
//! keeps its earlier ones. Nothing installs under another name and no clash is left to answer.

use std::collections::BTreeMap;

use domain::{resource::ResourceKind, trust::FileApproval, upstream::UpstreamPath};

use crate::install_preview::{
    InstallDecision, InstallPreview, InstallRefusal, NotReplaceable, Permission, PermissionsAsk,
    ReviewedInstall,
};
use crate::upstream::{MemberChoice, ReviewedMember, UpstreamInstallPreview};

/// What the person chose when adding a source. The default allows nothing and answers no name:
/// every permission is declined, and every taken name takes its automatic choice.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InstallChoices {
    /// Allow every permission the members ask for; otherwise every one is declined. Either way
    /// nothing waits.
    pub allow_permissions: bool,
    /// The person's answer for each member (by upstream path) whose name is taken. The app
    /// answers every name it asks; a taken name left unanswered takes
    /// [`MemberChoice::automatic`].
    pub names: BTreeMap<Option<UpstreamPath>, NameAnswer>,
}

/// The answer to "You already have a skill with this name".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameAnswer {
    /// The person keeps their own Resource: the member is skipped.
    KeepYours,
    /// The person's Resource becomes this member: it follows the source and takes the incoming
    /// files as its newest version. Its earlier versions stay, so the person can go back.
    Replace,
}

/// Why a one-click install cannot be built.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OneClickRefusal {
    /// A member cannot be installed: a source installs whole.
    #[error("{0}")]
    Member(InstallRefusal),
    /// Every member is skipped (the person kept their own of each): there is nothing to add.
    #[error("Nothing to add")]
    NothingToAdd,
}

/// One member of a one-click install.
///
/// It is bound to its previewed digest and scope. Every permission question is allowed when
/// `choices` allow permissions and declined otherwise, so none waits. A taken name answered
/// Keep yours is skipped. One answered Replace replaces the Resource that has the name, or is
/// skipped when that Resource cannot become this member: it never installs under another
/// name. Any other member takes [`MemberChoice::automatic`].
#[must_use]
pub fn one_click_member(
    upstream_path: Option<UpstreamPath>,
    preview: &InstallPreview,
    choices: &InstallChoices,
) -> ReviewedMember {
    let answers: Vec<FileApproval> = preview
        .decisions
        .iter()
        .filter_map(InstallDecision::permissions_approval)
        .collect();
    let (allowed, declined) = if choices.allow_permissions {
        (answers, Vec::new())
    } else {
        (Vec::new(), answers)
    };
    let answer = choices
        .names
        .get(&upstream_path)
        .filter(|_| preview.name_taken);
    let choice = match (answer, preview.replaceable_id()) {
        (Some(NameAnswer::KeepYours), _) | (Some(NameAnswer::Replace), None) => MemberChoice::Skip,
        (Some(NameAnswer::Replace), Some(resource_id)) => {
            MemberChoice::Replace(resource_id.clone())
        }
        (None, _) => MemberChoice::automatic(preview),
    };
    ReviewedMember {
        upstream_path,
        review: ReviewedInstall {
            bundle_digest: Some(preview.bundle_digest.clone()),
            allowed,
            declined,
            project_id: preview.project_id.clone(),
            ..ReviewedInstall::default()
        },
        choice,
    }
}

/// Every member of `preview` installed in one click ([`one_click_member`]).
///
/// # Errors
///
/// Returns [`OneClickRefusal::Member`] for a member that cannot be installed (a source installs
/// whole), and [`OneClickRefusal::NothingToAdd`] when every member is skipped.
pub fn one_click_members(
    preview: &UpstreamInstallPreview,
    choices: &InstallChoices,
) -> Result<Vec<ReviewedMember>, OneClickRefusal> {
    let members = preview
        .members
        .iter()
        .map(|member| {
            member
                .preview
                .as_ref()
                .map(|incoming| one_click_member(member.upstream_path.clone(), incoming, choices))
                .map_err(|refusal| OneClickRefusal::Member(refusal.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if members
        .iter()
        .all(|member| member.choice == MemberChoice::Skip)
    {
        return Err(OneClickRefusal::NothingToAdd);
    }
    Ok(members)
}

/// Whether `preview` can be added at all, before anyone is asked anything: every member's files
/// can be installed. A taken name is not a refusal; the Add dialog asks Keep yours or Replace.
///
/// # Errors
///
/// Returns [`OneClickRefusal::Member`] for the first member that cannot be installed (a source
/// installs whole).
pub fn installable(preview: &UpstreamInstallPreview) -> Result<(), OneClickRefusal> {
    preview
        .members
        .iter()
        .find_map(|member| member.preview.as_ref().err())
        .map_or(Ok(()), |refusal| {
            Err(OneClickRefusal::Member(refusal.clone()))
        })
}

/// One permission the members of a source ask for: a tool field's are one tool each.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AskedPermission {
    /// The capability field and its value as shown. Untrusted text.
    pub permission: Permission,
    /// How many members ask for it.
    pub members: usize,
}

/// A member whose name a Library Resource of its kind already has.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemberClash {
    pub upstream_path: Option<UpstreamPath>,
    /// The name both want. Untrusted text.
    pub name: String,
    pub kind: ResourceKind,
    /// What the person may answer, if anything.
    pub options: ClashOptions,
}

/// What a member whose name is taken lets the person answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClashOptions {
    /// The Library's Resource holds the same content everywhere, so the member takes it over
    /// without asking ([`MemberChoice::automatic`]): nothing of the person's is lost.
    TakesOver,
    /// Keep yours, or Replace it with this one.
    KeepOrReplace,
    /// Only Keep yours, for the reason given: the Library's Resource cannot become this one.
    KeepYoursOnly(NotReplaceable),
}

/// What adding a source asks the person before installing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InstallQuestions {
    /// Each distinct permission asked across the members, in the order first asked.
    pub permissions: Vec<AskedPermission>,
    /// How many members have a file whose permissions cannot be read: allowing delivers it as
    /// it is, declining keeps it from harnesses.
    pub unreadable_permissions: usize,
    /// The members whose name is taken, in member order.
    pub clashes: Vec<MemberClash>,
}

impl InstallQuestions {
    /// Whether any member asks for a permission, so Allow or Don't allow is a question.
    #[must_use]
    pub const fn asks_permissions(&self) -> bool {
        !self.permissions.is_empty() || self.unreadable_permissions > 0
    }

    /// The clashes the person answers: those not taken over without asking.
    pub fn name_questions(&self) -> impl Iterator<Item = &MemberClash> {
        self.clashes
            .iter()
            .filter(|clash| clash.options != ClashOptions::TakesOver)
    }
}

/// The questions adding `preview` asks: the permissions its members ask for, and the members
/// whose name is taken. A member that cannot be installed asks nothing.
#[must_use]
pub fn install_questions(preview: &UpstreamInstallPreview) -> InstallQuestions {
    let mut questions = InstallQuestions::default();
    for member in &preview.members {
        let Ok(incoming) = &member.preview else {
            continue;
        };
        let mut asked: Vec<Permission> = Vec::new();
        let mut unreadable = false;
        for ask in incoming
            .decisions
            .iter()
            .filter_map(|decision| decision.permissions.as_ref())
        {
            match ask {
                PermissionsAsk::Fields(fields) => {
                    for permission in fields.iter().flat_map(one_by_one) {
                        if !asked.contains(&permission) {
                            asked.push(permission);
                        }
                    }
                }
                PermissionsAsk::Unreadable => unreadable = true,
            }
        }
        for permission in asked {
            match questions
                .permissions
                .iter_mut()
                .find(|known| known.permission == permission)
            {
                Some(known) => known.members += 1,
                None => questions.permissions.push(AskedPermission {
                    permission,
                    members: 1,
                }),
            }
        }
        questions.unreadable_permissions += usize::from(unreadable);
        if incoming.name_taken {
            questions.clashes.push(MemberClash {
                upstream_path: member.upstream_path.clone(),
                name: incoming.name.clone(),
                kind: incoming.kind,
                options: clash_options(incoming),
            });
        }
    }
    questions
}

/// What the person may answer for `incoming`, whose name is taken.
fn clash_options(incoming: &InstallPreview) -> ClashOptions {
    if matches!(
        MemberChoice::automatic(incoming),
        MemberChoice::Link(_) | MemberChoice::Replace(_)
    ) {
        return ClashOptions::TakesOver;
    }
    // A taken name always says whether it can be replaced.
    match incoming.replaceable {
        Some(Err(reason)) => ClashOptions::KeepYoursOnly(reason),
        Some(Ok(_)) | None => ClashOptions::KeepOrReplace,
    }
}

/// `permission` as the person is asked about it: a tool field tool by tool, since one value
/// often lists many (`allowed-tools: "Read, Grep"`) and members overlap; any other field whole.
fn one_by_one(permission: &Permission) -> Vec<Permission> {
    if !permission.is_tool_field() || permission.entries.is_empty() {
        return vec![permission.clone()];
    }
    permission
        .entries
        .iter()
        .map(|entry| entry.trim())
        .filter(|entry| !entry.is_empty())
        .map(|entry| Permission {
            field: permission.field.clone(),
            value: entry.to_owned(),
            entries: vec![entry.to_owned()],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_id;
    use crate::upstream::UpstreamMemberPreview;
    use domain::harness::HarnessId;
    use domain::trust::ApprovalKind;
    use domain::upstream::{CommitId, UpstreamPin, UpstreamSourceKind};

    fn path(value: &str) -> Option<UpstreamPath> {
        UpstreamPath::parse(value).ok()
    }

    fn fields(values: &[(&str, &str)]) -> PermissionsAsk {
        PermissionsAsk::Fields(
            values
                .iter()
                .map(|(field, value)| Permission {
                    field: (*field).into(),
                    value: (*value).into(),
                    entries: vec![(*value).into()],
                })
                .collect(),
        )
    }

    fn preview(name: &str, permissions: Vec<Option<PermissionsAsk>>) -> InstallPreview {
        InstallPreview {
            address: "github.com/acme/skills".into(),
            commit: None,
            kind: ResourceKind::Skill,
            name: name.into(),
            description: String::new(),
            name_taken: false,
            linkable: None,
            replaceable: None,
            same_files: false,
            keep_both_slug: None,
            bundle_digest: test_id(format!("sha256:{}", "a".repeat(64))),
            files: Vec::new(),
            skipped: Vec::new(),
            targets: Vec::new(),
            project_name: None,
            project_id: None,
            flags: Vec::new(),
            decisions: permissions
                .into_iter()
                .enumerate()
                .map(|(index, permissions)| InstallDecision {
                    path: format!("file-{index}.md"),
                    digest: format!("d{index}"),
                    permissions,
                })
                .collect(),
            licence: None,
        }
    }

    /// `preview` whose name the Library has: linkable with the same files, or replaceable.
    fn taken(mut preview: InstallPreview, same_files: bool) -> InstallPreview {
        preview.name_taken = true;
        preview.linkable = Some(test_id("resource-mine"));
        preview.replaceable = Some(Ok(test_id("resource-mine")));
        preview.same_files = same_files;
        preview
    }

    fn source(members: Vec<(&str, InstallPreview)>) -> UpstreamInstallPreview {
        UpstreamInstallPreview {
            kind: UpstreamSourceKind::Git {
                url: domain::upstream::SourceUrl::parse("https://github.com/acme/skills")
                    .unwrap_or_else(|error| panic!("{error}")),
                path: None,
                reference: None,
            },
            pin: UpstreamPin {
                commit: CommitId::parse(&"a".repeat(40)).unwrap_or_else(|error| panic!("{error}")),
                upstream_digest: test_id(format!("sha256:{}", "b".repeat(64))),
            },
            members: members
                .into_iter()
                .map(|(at, preview)| UpstreamMemberPreview {
                    upstream_path: path(at),
                    preview: Ok(preview),
                })
                .collect(),
            yours: Vec::new(),
        }
    }

    fn approval(index: usize) -> FileApproval {
        FileApproval {
            path: format!("file-{index}.md"),
            digest: format!("d{index}"),
            kind: ApprovalKind::Permissions,
        }
    }

    /// Every permission question is answered one way, so none waits; the review still matches
    /// its preview.
    #[test]
    fn every_permission_is_answered_by_the_one_choice() {
        let incoming = preview(
            "deploy",
            vec![Some(fields(&[("allowed-tools", "Bash")])), None],
        );
        let declined = one_click_member(None, &incoming, &InstallChoices::default());
        assert!(declined.review.allowed.is_empty());
        assert_eq!(declined.review.declined, [approval(0)]);
        assert_eq!(declined.review.check(&incoming), Ok(()));
        assert_eq!(declined.choice, MemberChoice::Install);
        let allowed = one_click_member(
            None,
            &incoming,
            &InstallChoices {
                allow_permissions: true,
                ..InstallChoices::default()
            },
        );
        assert_eq!(allowed.review.allowed, [approval(0)]);
        assert!(allowed.review.declined.is_empty());
        assert_eq!(allowed.review.check(&incoming), Ok(()));
    }

    /// Keep yours skips a taken name; a free name answered still installs, and a taken name
    /// left unanswered is skipped: nothing installs under another name.
    #[test]
    fn keep_yours_skips_only_a_taken_name() {
        let choices = InstallChoices {
            names: [
                (path("notes"), NameAnswer::KeepYours),
                (path("free"), NameAnswer::KeepYours),
            ]
            .into_iter()
            .collect(),
            ..InstallChoices::default()
        };
        let notes = taken(preview("notes", Vec::new()), false);
        let review = taken(preview("review", Vec::new()), false);
        let free = preview("free", Vec::new());
        let members = one_click_members(
            &source(vec![("notes", notes), ("review", review), ("free", free)]),
            &choices,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            members
                .iter()
                .map(|member| member.choice.clone())
                .collect::<Vec<_>>(),
            [
                MemberChoice::Skip,
                MemberChoice::Skip,
                MemberChoice::Install
            ]
        );
    }

    /// Replace makes the Library's Resource of that name follow the source with the incoming
    /// files; a taken name whose Resource cannot become this one keeps yours instead of
    /// installing under another name, and a free name answered Replace still installs.
    #[test]
    fn replace_makes_a_taken_name_replace_its_resource() {
        let choices = InstallChoices {
            names: [
                (path("notes"), NameAnswer::Replace),
                (path("review"), NameAnswer::Replace),
                (path("free"), NameAnswer::Replace),
            ]
            .into_iter()
            .collect(),
            ..InstallChoices::default()
        };
        let notes = taken(preview("notes", Vec::new()), false);
        let mut review = taken(preview("review", Vec::new()), false);
        review.replaceable = Some(Err(NotReplaceable::EditedIn(HarnessId::Codex)));
        let free = preview("free", Vec::new());
        let members = one_click_members(
            &source(vec![("notes", notes), ("review", review), ("free", free)]),
            &choices,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            members
                .iter()
                .map(|member| member.choice.clone())
                .collect::<Vec<_>>(),
            [
                MemberChoice::Replace(test_id("resource-mine")),
                MemberChoice::Skip,
                MemberChoice::Install
            ]
        );
    }

    /// Keeping yours of every member leaves nothing to add, said before anything is submitted.
    #[test]
    fn keeping_every_member_is_nothing_to_add() {
        let choices = InstallChoices {
            names: BTreeMap::from([(path("notes"), NameAnswer::KeepYours)]),
            ..InstallChoices::default()
        };
        let notes = taken(preview("notes", Vec::new()), false);
        assert_eq!(
            one_click_members(&source(vec![("notes", notes)]), &choices),
            Err(OneClickRefusal::NothingToAdd)
        );
        let mut refused = source(Vec::new());
        refused.members.push(UpstreamMemberPreview {
            upstream_path: None,
            preview: Err(InstallRefusal::NothingToInstall),
        });
        assert_eq!(
            one_click_members(&refused, &InstallChoices::default()),
            Err(OneClickRefusal::Member(InstallRefusal::NothingToInstall))
        );
    }

    /// A source whose only member's name is taken can still be added: the Add dialog asks Keep
    /// yours or Replace, so reading it refuses only a member that cannot be installed.
    #[test]
    fn a_taken_name_is_asked_about_not_refused() {
        let notes = taken(preview("notes", Vec::new()), false);
        assert_eq!(installable(&source(vec![("notes", notes)])), Ok(()));
        let mut refused = source(Vec::new());
        refused.members.push(UpstreamMemberPreview {
            upstream_path: None,
            preview: Err(InstallRefusal::NothingToInstall),
        });
        assert_eq!(
            installable(&refused),
            Err(OneClickRefusal::Member(InstallRefusal::NothingToInstall))
        );
    }

    /// A tool field's value is often one comma-separated string per member, and members overlap:
    /// the questions name each tool once, with how many members ask for it, whatever the
    /// shortened display value says.
    #[test]
    fn tool_values_are_asked_tool_by_tool() {
        let tools = |entries: &[&str]| {
            PermissionsAsk::Fields(vec![Permission {
                field: "allowed-tools".into(),
                value: entries.join(", ").chars().take(30).collect(),
                entries: entries.iter().map(|entry| (*entry).to_owned()).collect(),
            }])
        };
        let search = preview(
            "search",
            vec![Some(tools(&[
                "mcp__grepika__search",
                "mcp__grepika__refs",
                "Bash(git push:*)",
            ]))],
        );
        let study = preview(
            "study",
            vec![Some(tools(&[
                "mcp__grepika__refs",
                "mcp__grepika__outline",
                "mcp__grepika__search",
            ]))],
        );
        let questions = install_questions(&source(vec![("search", search), ("study", study)]));
        assert_eq!(
            questions
                .permissions
                .iter()
                .map(|asked| (asked.permission.value.as_str(), asked.members))
                .collect::<Vec<_>>(),
            [
                ("mcp__grepika__search", 2),
                ("mcp__grepika__refs", 2),
                ("Bash(git push:*)", 1),
                ("mcp__grepika__outline", 1)
            ]
        );
    }

    /// The questions name each distinct permission once with how many members ask, and every
    /// taken name, of which only those that do not link need an answer: keep yours or replace,
    /// or only keep yours when the Library's Resource cannot become this one.
    #[test]
    fn the_questions_summarise_permissions_and_clashes() {
        let notes = preview(
            "notes",
            vec![
                Some(fields(&[
                    ("allowed-tools", "Bash(git push:*)"),
                    ("model", "opus"),
                ])),
                Some(fields(&[("allowed-tools", "Bash(git push:*)")])),
            ],
        );
        let review = taken(
            preview(
                "review",
                vec![
                    Some(fields(&[("allowed-tools", "Read")])),
                    Some(PermissionsAsk::Unreadable),
                ],
            ),
            false,
        );
        let lint = taken(
            preview(
                "lint",
                vec![Some(fields(&[("allowed-tools", "Bash(git push:*)")]))],
            ),
            true,
        );
        let mut agent = taken(preview("reviewer", Vec::new()), false);
        agent.replaceable = Some(Err(NotReplaceable::EditedIn(HarnessId::Codex)));
        let questions = install_questions(&source(vec![
            ("notes", notes),
            ("review", review),
            ("lint", lint),
            ("reviewer", agent),
        ]));
        assert!(questions.asks_permissions());
        assert_eq!(
            questions
                .permissions
                .iter()
                .map(|asked| (asked.permission.value.as_str(), asked.members))
                .collect::<Vec<_>>(),
            [("Bash(git push:*)", 2), ("opus", 1), ("Read", 1)]
        );
        assert_eq!(questions.unreadable_permissions, 1);
        assert_eq!(
            questions
                .clashes
                .iter()
                .map(|clash| (clash.name.as_str(), clash.options))
                .collect::<Vec<_>>(),
            [
                ("review", ClashOptions::KeepOrReplace),
                ("lint", ClashOptions::TakesOver),
                (
                    "reviewer",
                    ClashOptions::KeepYoursOnly(NotReplaceable::EditedIn(HarnessId::Codex))
                )
            ]
        );
        assert_eq!(
            questions
                .name_questions()
                .map(|clash| clash.upstream_path.clone())
                .collect::<Vec<_>>(),
            [path("review"), path("reviewer")]
        );
        assert!(
            !install_questions(&source(vec![("x", preview("x", Vec::new()))])).asks_permissions()
        );
    }
    /// A taken name whose Resource holds the same content but has harness copies (so it cannot
    /// link) is taken over without asking: the install replaces it, which loses nothing.
    #[test]
    fn the_same_content_with_harness_copies_is_taken_over_without_asking() {
        let mut search = taken(preview("search", Vec::new()), true);
        search.linkable = None;
        assert_eq!(
            MemberChoice::automatic(&search),
            MemberChoice::Replace(test_id("resource-mine"))
        );
        let questions = install_questions(&source(vec![("search", search.clone())]));
        assert_eq!(
            questions
                .clashes
                .iter()
                .map(|clash| clash.options)
                .collect::<Vec<_>>(),
            [ClashOptions::TakesOver]
        );
        assert_eq!(questions.name_questions().count(), 0);
        let members = one_click_members(
            &source(vec![("search", search.clone())]),
            &InstallChoices::default(),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            members[0].choice,
            MemberChoice::Replace(test_id("resource-mine"))
        );

        // Other content, or a copy that cannot leave, is never taken over unasked.
        search.same_files = false;
        assert_eq!(MemberChoice::automatic(&search), MemberChoice::Skip);
        search.same_files = true;
        search.replaceable = Some(Err(NotReplaceable::EditedIn(HarnessId::Cursor)));
        assert_eq!(MemberChoice::automatic(&search), MemberChoice::Skip);
    }
}
