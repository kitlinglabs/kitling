use super::*;
use gpui::{AppContext as _, TestAppContext};
use runtime::git::GitError;

fn fetch(
    sheet: &mut AddFromGitSheet,
    url: &str,
    reference: &str,
    path: &str,
    cx: &mut Context<AddFromGitSheet>,
) -> FetchToken {
    sheet
        .begin(url, reference, path, cx)
        .unwrap_or_else(|| panic!("a valid source fetches"))
        .token
}

#[gpui::test]
fn hostile_fields_are_refused_before_fetching(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| AddFromGitSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(None, cx);
        assert_eq!(sheet.take_focus(), Some(FieldFocus::Url));
        for (url, reference, expected) in [
            ("ssh://-oProxyCommand=x/y", "", NOT_A_LINK),
            ("file:///etc", "", NOT_A_LINK),
            (
                "https://user:token@github.com/acme/skills",
                "",
                "Remove the password or token",
            ),
            (
                "https://github.com/acme/skills",
                "-u",
                "Not a branch or tag name",
            ),
        ] {
            assert!(sheet.begin(url, reference, "", cx).is_none(), "{url}");
            assert!(sheet.is_shown() && !sheet.is_fetching());
            assert_eq!(
                sheet.error().map(|error| error.message.as_str()),
                Some(expected)
            );
        }
        let Begun { source, token, .. } = sheet
            .begin("https://github.com/acme/skills", "main", " skills ", cx)
            .unwrap_or_else(|| panic!("a valid source fetches"));
        assert_eq!(
            source.path.map(|path| path.to_string()),
            Some("skills".to_owned())
        );
        assert!(sheet.is_fetching());
        sheet.close(cx);
        assert!(token.is_cancelled(), "Cancel stops the fetch");
        assert!(!sheet.is_shown());
    });
}

#[gpui::test]
fn only_the_current_fetch_answers(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| AddFromGitSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(None, cx);
        let old = fetch(sheet, "https://github.com/acme/skills", "", "", cx);
        sheet.close(cx);
        assert!(old.is_cancelled());
        sheet.open(None, cx);
        let new = fetch(sheet, "https://github.com/acme/tools", "", "", cx);
        assert!(!sheet.is_current(&old) && sheet.is_current(&new));
        assert!(!sheet.failed(&old, &SourceError::Git(GitError::Cancelled), cx));
        assert!(!sheet.finished(&old, cx));
        assert!(!sheet.set_received(&old, 12_000_000, cx));
        sheet.show_spinner(&old, cx);
        assert!(sheet.is_fetching() && !sheet.shows_spinner());
        assert_eq!(sheet.error(), None);
        assert_eq!(sheet.received(), None);
        assert!(sheet.finished(&new, cx));
        assert!(!sheet.is_shown());
    });
}

#[gpui::test]
fn fetch_errors_offer_one_recovery(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| AddFromGitSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(None, cx);
        let _ = sheet.take_focus();
        for (error, message, recovery) in [
            (
                SourceError::Marketplace,
                "A plugin without a marketplace",
                Recovery::ChooseFolder,
            ),
            (
                SourceError::Git(GitError::RepositoryNotFound {
                    excerpt: String::new(),
                }),
                "Repository not found or private",
                Recovery::ChangeUrl,
            ),
            (
                SourceError::Git(GitError::Offline {
                    excerpt: "https://***@github.com".into(),
                }),
                "Offline",
                Recovery::Retry,
            ),
        ] {
            let token = fetch(sheet, "https://github.com/acme/skills", "", "", cx);
            assert!(sheet.failed(&token, &error, cx));
            let shown = sheet.error().cloned().unwrap_or_else(|| panic!("an error"));
            assert_eq!(shown.message, message);
            assert_eq!(shown.recovery, Some(recovery));
            assert!(shown.message.split_whitespace().count() <= 8);
        }
        sheet.recover(Recovery::ChooseFolder, cx);
        assert!(sheet.branch_open());
        assert_eq!(sheet.take_focus(), Some(FieldFocus::Folder));
        // A missing branch or tag leads to the branch field, not the folder field.
        let token = fetch(sheet, "https://github.com/acme/skills", "nope", "", cx);
        sheet.failed(
            &token,
            &SourceError::Git(GitError::ReferenceNotFound {
                excerpt: String::new(),
            }),
            cx,
        );
        let recovery = sheet
            .error()
            .and_then(|error| error.recovery)
            .unwrap_or_else(|| panic!("a recovery"));
        sheet.recover(recovery, cx);
        assert_eq!(sheet.take_focus(), Some(FieldFocus::Branch));
    });
}

#[gpui::test]
fn errors_sit_under_their_field_and_take_focus(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| AddFromGitSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(None, cx);
        let _ = sheet.take_focus();
        assert!(
            sheet
                .begin("https://github.com/acme/skills", "-u", "", cx)
                .is_none()
        );
        assert_eq!(
            sheet.error().map(|error| error.field),
            Some(ErrorField::Branch)
        );
        assert_eq!(sheet.take_focus(), Some(FieldFocus::Branch));
        for (error, message, recovery, field, focus) in [
            (
                SourceError::Git(GitError::PathNotFound {
                    path: "skils".into(),
                }),
                "No folder “skils” here",
                Recovery::ChooseFolder,
                ErrorField::Folder,
                FieldFocus::Folder,
            ),
            (
                SourceError::Git(GitError::Timeout(std::time::Duration::from_secs(60))),
                "Took over a minute",
                Recovery::Retry,
                ErrorField::Url,
                FieldFocus::Recovery,
            ),
            (
                SourceError::Git(GitError::Missing),
                "Needs git",
                Recovery::InstallTools,
                ErrorField::Url,
                FieldFocus::Recovery,
            ),
            (
                SourceError::Git(GitError::RepositoryNotFound {
                    excerpt: String::new(),
                }),
                "Repository not found or private",
                Recovery::ChangeUrl,
                ErrorField::Url,
                FieldFocus::Url,
            ),
        ] {
            let token = fetch(sheet, "https://github.com/acme/skills", "", "skils", cx);
            sheet.failed(&token, &error, cx);
            let shown = sheet.error().cloned().unwrap_or_else(|| panic!("an error"));
            assert_eq!(shown.message, message);
            assert_eq!(shown.recovery, Some(recovery));
            assert_eq!(shown.field, field, "{message}");
            assert_eq!(sheet.take_focus(), Some(focus), "{message}");
            if field == ErrorField::Folder {
                assert!(sheet.branch_open(), "the folder field is shown");
            }
        }
    });
}

#[gpui::test]
fn a_proposed_source_names_its_host_and_opens_filled_in(cx: &mut TestAppContext) {
    let source = ProposedSource::parse("https://gitlab.acme.dev/team/skills", Some("main"), None)
        .unwrap_or_else(|error| panic!("{error}"));
    let sheet = cx.new(|_| AddFromGitSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(
            Some(ProposedRequest {
                request: SourceRequestRef {
                    id: "proposal-1".into(),
                    actor: "agent:claude-code".into(),
                },
                source,
                new_host: true,
            }),
            cx,
        );
        let token = fetch(sheet, "", "", "", cx);
        sheet.failed(
            &token,
            &SourceError::Git(GitError::Offline {
                excerpt: String::new(),
            }),
            cx,
        );
        assert_eq!(
            sheet.error().map(|error| error.message.as_str()),
            Some("Couldn't reach gitlab.acme.dev")
        );
        assert_eq!(sheet.take_focus(), Some(FieldFocus::Recovery));
        let token = fetch(sheet, "", "", "", cx);
        sheet.failed(
            &token,
            &SourceError::Git(GitError::RepositoryNotFound {
                excerpt: String::new(),
            }),
            cx,
        );
        sheet.recover(Recovery::ChangeUrl, cx);
        assert!(sheet.request().is_none(), "now the user's own choice");
        assert_eq!(
            sheet.take_prefill(),
            Some(Prefill {
                url: "https://gitlab.acme.dev/team/skills".into(),
                reference: "main".into(),
                path: String::new(),
            })
        );
        assert_eq!(sheet.take_focus(), Some(FieldFocus::Url));
        assert!(sheet.error().is_none());
    });
}

#[gpui::test]
fn a_large_fetch_shows_its_bytes_so_far(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| AddFromGitSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(None, cx);
        let token = fetch(sheet, "https://github.com/acme/skills", "", "", cx);
        sheet.set_received(&token, 500_000, cx);
        assert_eq!(sheet.received(), None);
        sheet.set_received(&token, 12_400_000, cx);
        assert_eq!(sheet.received().as_deref(), Some("12 MB"));
        sheet.failed(&token, &SourceError::Git(GitError::Cancelled), cx);
        assert_eq!(sheet.received(), None, "nothing is fetching");
    });
}

#[test]
fn an_ssh_failure_shows_no_server_excerpt() -> Result<(), Box<dyn std::error::Error>> {
    let error = SourceError::Git(GitError::AuthenticationFailed {
        excerpt: "Visit evil.example to sign in".to_owned(),
    });
    let ssh = ProposedSource::parse("git@github.com:acme/skills.git", None, None)?;
    let detail = fetch_error(&ssh, &error, false).detail.unwrap_or_default();
    assert!(!detail.contains("evil.example"), "{detail}");
    assert_eq!(detail, "git could not sign in to the source");
    let https = ProposedSource::parse("https://github.com/acme/skills", None, None)?;
    let detail = fetch_error(&https, &error, false)
        .detail
        .unwrap_or_default();
    assert!(detail.contains("evil.example"), "{detail}");
    Ok(())
}

#[test]
fn a_moved_plugin_says_where_and_copy_says_couldnt() -> Result<(), Box<dyn std::error::Error>> {
    let source = ProposedSource::parse("https://github.com/acme/plugins", None, None)?;
    let (line, recovery) = source_error_line(
        &source,
        &SourceError::Moved("github.com/other/tools".into()),
        false,
    );
    assert_eq!(line, "Moved to github.com/other/tools");
    assert_eq!(recovery, Some(Recovery::ChangeUrl));
    for error in [
        SourceError::Catalog(harnesses::marketplace::CatalogError::TooLarge),
        SourceError::Git(GitError::BundleRefused("a link".into())),
        SourceError::PluginUnavailable("npm package: not imported".into()),
        SourceError::NothingToAdd,
        SourceError::SkillNotFound("code-review".into()),
        SourceError::Library("the library failed".into()),
    ] {
        let (line, _) = source_error_line(&source, &error, false);
        assert!(!line.starts_with("Can't"), "{line}");
        assert!(
            line.chars().next().is_some_and(char::is_uppercase),
            "{line}"
        );
        assert!(line.split_whitespace().count() <= 8, "{line}");
    }
    Ok(())
}

#[test]
fn a_closed_library_or_unreadable_source_does_not_blame_git()
-> Result<(), Box<dyn std::error::Error>> {
    let source = ProposedSource::parse("https://github.com/acme/skills", None, None)?;
    for error in [super::library_not_open(), SourceError::Unsupported] {
        let (line, _) = source_error_line(&source, &error, false);
        assert!(!line.contains("Git"), "{line}");
    }
    assert_eq!(
        fetch_error(&source, &super::library_not_open(), false).detail,
        Some("Your Library isn’t open.".to_owned())
    );
    Ok(())
}

#[test]
fn a_pasted_github_folder_link_splits_into_the_fields() {
    let split = |text: &str| {
        super::split_github_link(text).map(|prefill| (prefill.url, prefill.reference, prefill.path))
    };
    let fields = |url: &str, reference: &str, path: &str| {
        Some((url.to_owned(), reference.to_owned(), path.to_owned()))
    };
    assert_eq!(
        split("https://github.com/acme/skills/tree/main/skills/code-review"),
        fields(
            "https://github.com/acme/skills",
            "main",
            "skills/code-review"
        )
    );
    assert_eq!(
        split(" https://www.github.com/acme/skills/blob/v1.2/skills/code-review/SKILL.md?plain=1 "),
        fields(
            "https://github.com/acme/skills",
            "v1.2",
            "skills/code-review"
        )
    );
    assert_eq!(
        split("https://github.com/acme/skills.git/tree/main/"),
        fields("https://github.com/acme/skills", "main", "")
    );
    assert_eq!(
        split("https://github.com/acme/skills/blob/main/SKILL.md"),
        fields("https://github.com/acme/skills", "main", "")
    );
    for left in [
        "https://github.com/acme/skills",
        "https://github.com/acme/skills/blob/main/README.md",
        "https://gitlab.com/acme/skills/tree/main/x",
        "git@github.com:acme/skills.git",
        "https://github.com/acme/skills/issues/3",
    ] {
        assert_eq!(split(left), None, "{left}");
    }
}

#[test]
fn the_short_form_names_a_github_repository_and_skill() {
    let read = |text: &str| super::short_form(text).map(|short| (short.url(), short.skill));
    let repository =
        |url: &str, skill: Option<&str>| Some((url.to_owned(), skill.map(str::to_owned)));
    for (text, expected) in [
        (
            "acme/skills",
            repository("https://github.com/acme/skills", None),
        ),
        (
            " acme/skills@code-review ",
            repository("https://github.com/acme/skills", Some("code-review")),
        ),
        (
            "Acme-Co/skills.git",
            repository("https://github.com/Acme-Co/skills", None),
        ),
        (
            "acme/.github@release_notes",
            repository("https://github.com/acme/.github", Some("release_notes")),
        ),
        // Full URLs keep the URL rules (and a pasted folder link its split).
        ("https://github.com/acme/skills", None),
        ("git@github.com:acme/skills.git", None),
        ("github.com/acme/skills", None),
        ("github.com/acme", None),
        // Not a GitHub name.
        ("-acme/skills", None),
        ("acme/-skills", None),
        ("acme/sk..ills", None),
        ("acme/sk ills", None),
        ("acme/", None),
        ("/skills", None),
        ("acme/skills/extra", None),
        ("acme/skills@", None),
        ("acme/skills@code/review", None),
        ("acme/skills@-x", None),
        ("acme/skills@a@b", None),
        // Local paths.
        ("./skills", None),
        ("../skills", None),
        ("~/skills", None),
        ("/Users/me/skills", None),
        ("acme", None),
        ("", None),
    ] {
        assert_eq!(read(text), expected, "{text}");
    }
    let line = |text: &str| super::short_form(text).map(|short| short.line());
    assert_eq!(
        line("acme/skills@code-review").as_deref(),
        Some("Skill code-review in github.com/acme/skills")
    );
    assert_eq!(
        line("acme/skills").as_deref(),
        Some("Repository github.com/acme/skills")
    );
}

#[gpui::test]
fn one_field_reads_an_address_as_add_from_git_does(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| AddFromGitSheet::default());
    let source = |url: &str, reference: Option<&str>, path: Option<&str>| {
        ProposedSource::parse(url, reference, path).unwrap_or_else(|error| panic!("{error}"))
    };
    let github = "https://github.com/acme/skills";
    for (typed, expected) in [
        ("acme/skills", Some(source(github, None, None))),
        (
            " github.com/acme/skills/ ",
            Some(source(github, None, None)),
        ),
        (github, Some(source(github, None, None))),
        (
            "https://github.com/acme/skills/tree/main/skills/review",
            Some(source(github, Some("main"), Some("skills/review"))),
        ),
        (
            "github.com/acme/skills/tree/main",
            Some(source(github, Some("main"), None)),
        ),
        (
            "git.acme.dev:8443/team/tools",
            Some(source("https://git.acme.dev:8443/team/tools", None, None)),
        ),
        (
            "git@github.com:acme/skills.git",
            Some(source("git@github.com:acme/skills.git", None, None)),
        ),
        ("acme", None),
        ("./skills", None),
        ("not an address", None),
    ] {
        assert_eq!(super::typed_source(typed), expected, "{typed}");
        // The sheet splits a pasted folder link into its fields.
        let fields = super::split_github_link(typed).unwrap_or_else(|| Prefill {
            url: typed.to_owned(),
            reference: String::new(),
            path: String::new(),
        });
        let begun = sheet.update(cx, |sheet, cx| {
            sheet.open(None, cx);
            let begun = sheet.begin(&fields.url, &fields.reference, &fields.path, cx);
            sheet.close(cx);
            begun.map(|begun| begun.source)
        });
        assert_eq!(begun, expected, "{typed}");
    }
    assert_eq!(
        super::typed_source("acme/skills@code-review"),
        None,
        "one skill can't be chosen in one field"
    );
}

#[gpui::test]
fn continue_reads_the_short_form(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| AddFromGitSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(None, cx);
        let Begun { source, skill, .. } = sheet
            .begin("acme/skills@code-review", "", "", cx)
            .unwrap_or_else(|| panic!("the short form fetches"));
        assert_eq!(source.url.as_str(), "https://github.com/acme/skills");
        assert_eq!((source.reference, source.path), (None, None));
        assert_eq!(skill.as_deref(), Some("code-review"));
        sheet.close(cx);

        sheet.open(None, cx);
        let begun = sheet
            .begin("acme/skills", "main", "", cx)
            .unwrap_or_else(|| panic!("the short form fetches"));
        assert_eq!(begun.source.url.as_str(), "https://github.com/acme/skills");
        assert_eq!(begun.skill, None, "every skill of the repository is listed");
        assert!(sheet.failed(
            &begun.token,
            &SourceError::SkillNotFound("code-reveiw".into()),
            cx
        ));
        let error = sheet.error().cloned();
        assert_eq!(
            error.as_ref().map(|error| error.message.as_str()),
            Some("No skill “code-reveiw” here")
        );
        assert_eq!(
            error.and_then(|error| error.recovery),
            Some(Recovery::ChangeUrl)
        );

        for refused in ["acme/skills@", "./skills", "~/skills", "-acme/skills"] {
            assert!(sheet.begin(refused, "", "", cx).is_none(), "{refused}");
            assert_eq!(
                sheet.error().map(|error| error.message.as_str()),
                Some(NOT_A_LINK),
                "{refused}"
            );
        }
    });
}
