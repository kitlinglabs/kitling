//! The Add from Git sheet's state and copy (design spec S3, and S6a for a proposed source).
//!
//! It only fetches: Continue validates the URL, branch, and folder, gets the files, and hands
//! them to a one-click install, which grants nothing. Errors sit under the field in at most
//! eight words with one recovery action, the input is kept, and git's own text appears only
//! under Show details, sanitised. A proposed source (S6a) shows what was proposed read-only,
//! who asked, and "⚑ New host" when no source already uses its host. The view observes this
//! entity; the session controller drives it.

use super::git_sheet_preview::{Discovered, SourceRequestRef};
use domain::errors::ValidationError;
use domain::trust::visible_text;
use domain::upstream::ProposedSource;
use gpui::Context;
use runtime::sources::{SourceError, SourceErrorKind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const ADD_TITLE: &str = "Add from Git";
pub(crate) const REQUEST_TITLE: &str = "Add this source?";
pub(crate) const URL_LABEL: &str = "Repository URL";
/// Under the URL field: every form it takes (L12).
pub(crate) const URL_HINT: &str = "A git repository, owner/repo, or owner/repo@skill.";
/// Under the URL field when the text is none of those forms.
pub(crate) const NOT_A_LINK: &str =
    "Kitling can't add from this link. Paste a git repository, owner/repo, or owner/repo@skill.";
pub(crate) const BRANCH_AND_FOLDER: &str = "Branch and folder";
pub(crate) const BRANCH_LABEL: &str = "Branch or tag";
pub(crate) const FOLDER_LABEL: &str = "Folder";
pub(crate) const CONTINUE: &str = "Continue";
pub(crate) const REVIEW_FILES: &str = "Review files";
pub(crate) const GETTING_FILES: &str = "Getting files";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const DECLINE: &str = "Decline";
pub(crate) const NEW_HOST: &str = "⚑ New host";

/// The one recovery action an error offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Recovery {
    Retry,
    /// Asks macOS to install the command line tools (`xcode-select --install`), only when
    /// pressed.
    InstallTools,
    /// Focus the URL field.
    ChangeUrl,
    /// Open Branch and folder and focus the folder field.
    ChooseFolder,
    /// Open Branch and folder and focus the branch field.
    ChooseBranch,
}

impl Recovery {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Retry => super::install_sheet_presenters::RETRY,
            Self::InstallTools => "Install tools",
            Self::ChangeUrl => "Change URL",
            Self::ChooseFolder => "Choose a folder",
            Self::ChooseBranch => "Choose a branch",
        }
    }

    /// Whether the recovery is fixed by editing a field (for a proposed source, that opens the
    /// editable sheet filled in with what was proposed).
    pub(crate) const fn edits(self) -> bool {
        matches!(
            self,
            Self::ChangeUrl | Self::ChooseFolder | Self::ChooseBranch
        )
    }
}

/// A field the view focuses on its next render, or the error's recovery button.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FieldFocus {
    Url,
    Branch,
    Folder,
    Recovery,
}

/// The field an error belongs under.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ErrorField {
    #[default]
    Url,
    Branch,
    Folder,
}

/// "12 MB": bytes received so far, in whole megabytes (design States: "12 of 40 MB" when a
/// total is known; git reports none, so the bytes so far).
pub(crate) fn received_label(bytes: u64) -> String {
    format!("{} MB", bytes / 1_000_000)
}

/// Below this many bytes a fetch shows only its busy button; above, a progress bar.
pub(crate) const PROGRESS_FROM_BYTES: u64 = 1_000_000;

/// Why Continue stopped, as the sheet shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AddError {
    /// At most eight words, under the field.
    pub(crate) message: String,
    /// The field it shows under.
    pub(crate) field: ErrorField,
    /// git's sanitised excerpt, for Show details.
    pub(crate) detail: Option<String>,
    pub(crate) recovery: Option<Recovery>,
}

impl AddError {
    fn new(message: impl Into<String>, field: ErrorField) -> Self {
        Self {
            message: message.into(),
            field,
            detail: None,
            recovery: None,
        }
    }
}

/// The error a field that failed validation shows. Nothing was fetched.
pub(crate) fn validation_error(error: &ValidationError) -> AddError {
    let lower = error.message.to_ascii_lowercase();
    match error.field.as_str() {
        "url" if lower.contains("credentials") || lower.contains("password") => {
            AddError::new("Remove the password or token", ErrorField::Url)
        }
        "url" => AddError::new(NOT_A_LINK, ErrorField::Url),
        "reference" => AddError::new("Not a branch or tag name", ErrorField::Branch),
        _ => AddError::new("Not a folder in the repository", ErrorField::Folder),
    }
}

/// The host of `source`, for "Couldn't sign in to github.com" and "⚑ New host".
pub(crate) fn host(source: &ProposedSource) -> String {
    source
        .url
        .identity()
        .split('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The error a failed fetch shows, the excerpt kept for Show details. A proposed source
/// (`proposed`) that cannot be reached names its host (S6a).
pub(crate) fn fetch_error(
    source: &ProposedSource,
    error: &SourceError,
    proposed: bool,
) -> AddError {
    let (message, recovery) = source_error_line(source, error, proposed);
    let field = match recovery {
        Some(Recovery::ChooseBranch) => ErrorField::Branch,
        Some(Recovery::ChooseFolder) => ErrorField::Folder,
        _ => ErrorField::Url,
    };
    AddError {
        message,
        field,
        // Over ssh the excerpt is text the server could steer, so only the kind shows.
        detail: Some(runtime::sources::failure_text(error, &source.kind())),
        recovery,
    }
}

/// Why reading `source` failed, in plain words (at most eight, never git's or the engine's own
/// text), and its one recovery: the copy Add from Git shows under its field and the Install
/// sheet shows for a git source or plugin it could not read. A proposed source (`proposed`)
/// that cannot be reached names its host (S6a).
pub(crate) fn source_error_line(
    source: &ProposedSource,
    error: &SourceError,
    proposed: bool,
) -> (String, Option<Recovery>) {
    let quoted = |value: Option<&str>| visible_text(value.unwrap_or_default());
    match error.kind() {
        SourceErrorKind::Offline | SourceErrorKind::Timeout if proposed => (
            format!("Couldn't reach {}", visible_text(&host(source))),
            Some(Recovery::Retry),
        ),
        SourceErrorKind::Timeout => ("Took over a minute".to_owned(), Some(Recovery::Retry)),
        SourceErrorKind::MissingGit => (
            super::install_sheet_presenters::NEEDS_GIT.to_owned(),
            Some(Recovery::InstallTools),
        ),
        SourceErrorKind::OldGit => ("Needs a newer git".to_owned(), None),
        SourceErrorKind::SignIn => (
            format!("Couldn't sign in to {}", visible_text(&host(source))),
            Some(Recovery::ChangeUrl),
        ),
        SourceErrorKind::RepositoryNotFound => (
            "Repository not found or private".to_owned(),
            Some(Recovery::ChangeUrl),
        ),
        SourceErrorKind::ReferenceNotFound => (
            format!(
                "No branch or tag “{}”",
                quoted(
                    source
                        .reference
                        .as_ref()
                        .map(domain::upstream::GitReference::as_str)
                )
            ),
            Some(Recovery::ChooseBranch),
        ),
        SourceErrorKind::FolderNotFound => (
            format!(
                "No folder “{}” here",
                quoted(
                    source
                        .path
                        .as_ref()
                        .map(domain::upstream::UpstreamPath::as_str)
                )
            ),
            Some(Recovery::ChooseFolder),
        ),
        SourceErrorKind::TooLarge => (
            "Too large: over 200 MB".to_owned(),
            Some(Recovery::ChooseFolder),
        ),
        SourceErrorKind::TooManyFiles => {
            ("Over 1,000 files".to_owned(), Some(Recovery::ChooseFolder))
        }
        SourceErrorKind::Offline => (
            super::install_sheet_presenters::OFFLINE.to_owned(),
            Some(Recovery::Retry),
        ),
        SourceErrorKind::Refused => (
            "Enter an https, ssh, or git@ URL".to_owned(),
            Some(Recovery::ChangeUrl),
        ),
        SourceErrorKind::BundleRefused => (FILES_REFUSED.to_owned(), Some(Recovery::ChooseFolder)),
        SourceErrorKind::NothingToAdd => (
            "Nothing to add here".to_owned(),
            Some(Recovery::ChooseFolder),
        ),
        // The skill `owner/repo@skill` named, as typed (sanitised by the runtime).
        SourceErrorKind::SkillNotFound => (
            match error {
                SourceError::SkillNotFound(skill) => {
                    format!("No skill “{}” here", visible_text(skill))
                }
                _ => "No skill of that name here".to_owned(),
            },
            Some(Recovery::ChangeUrl),
        ),
        SourceErrorKind::Marketplace => (
            "A plugin without a marketplace".to_owned(),
            Some(Recovery::ChooseFolder),
        ),
        SourceErrorKind::CatalogRefused => (
            "Couldn't read this marketplace".to_owned(),
            Some(Recovery::ChangeUrl),
        ),
        SourceErrorKind::PluginUnavailable => {
            ("Plugin unavailable".to_owned(), Some(Recovery::ChangeUrl))
        }
        // Where the catalog moved the plugin: its identity, sanitised by the runtime.
        SourceErrorKind::Moved => (
            match error {
                SourceError::Moved(identity) => moved_to(identity),
                _ => "Plugin moved".to_owned(),
            },
            Some(Recovery::ChangeUrl),
        ),
        SourceErrorKind::DigestMismatch => ("Files differ from the pinned ones".to_owned(), None),
        SourceErrorKind::NotInCatalog | SourceErrorKind::Unsupported | SourceErrorKind::Other => {
            ("Couldn't get files".to_owned(), Some(Recovery::Retry))
        }
    }
}

/// A pasted GitHub link to a folder (`…/tree/<ref>/<path>`) or to a skill's `SKILL.md`
/// (`…/blob/<ref>/<path>/SKILL.md`), split into the sheet's three fields: the repository URL,
/// the branch or tag, and the folder. `None` for any other text, which stays as typed. A ref
/// with a `/` in it can't be told from the folder in such a link; its first part is taken.
pub(crate) fn split_github_link(text: &str) -> Option<Prefill> {
    let text = text.trim();
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))?;
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let rest = rest.strip_prefix("github.com/")?;
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let mut parts = rest.split('/').filter(|part| !part.is_empty());
    let (owner, repository, kind, reference) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let mut folder = parts.collect::<Vec<_>>();
    match kind {
        "tree" => {}
        "blob" if folder.last() == Some(&"SKILL.md") => {
            folder.pop();
        }
        _ => return None,
    }
    let repository = repository.strip_suffix(".git").unwrap_or(repository);
    Some(Prefill {
        url: format!("https://github.com/{owner}/{repository}"),
        reference: reference.to_owned(),
        path: folder.join("/"),
    })
}

/// GitHub's short form, `owner/repo` or `owner/repo@skill` (skills.sh's): the repository on
/// github.com and, with `@skill`, the one skill of it to add.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ShortForm {
    /// `owner/repo`.
    pub(crate) repository: String,
    pub(crate) skill: Option<String>,
}

impl ShortForm {
    /// The repository's URL, which then goes through the ordinary URL rules.
    pub(crate) fn url(&self) -> String {
        format!("https://github.com/{}", self.repository)
    }

    /// What it resolves to, under the URL field: "Skill code-review in github.com/acme/skills",
    /// or "Repository github.com/acme/skills", whose skills are listed as a pasted
    /// repository's are.
    pub(crate) fn line(&self) -> String {
        self.skill.as_ref().map_or_else(
            || format!("Repository github.com/{}", self.repository),
            |skill| format!("Skill {skill} in github.com/{}", self.repository),
        )
    }
}

/// `text` read as GitHub's short form: an owner and a repository named by GitHub's rules
/// (ASCII letters, digits, `-`, `_`, and `.`, not starting with `-`, never `.` or holding
/// `..`; a trailing `.git` is dropped), and optionally `@` and a skill named by the same
/// rules. `None` for anything else (a URL, `git@host:path`, a local path such as `./x` or
/// `~/x`, an empty `@`), which stays as typed for the URL rules.
pub(crate) fn short_form(text: &str) -> Option<ShortForm> {
    fn named(part: &str) -> bool {
        !part.is_empty()
            && part != "."
            && !part.starts_with('-')
            && !part.contains("..")
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    }
    let text = text.trim();
    let (repository, skill) = match text.split_once('@') {
        Some((repository, skill)) => (repository, Some(skill)),
        None => (text, None),
    };
    let (owner, name) = repository.split_once('/')?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    (named(owner) && named(name) && skill.is_none_or(named)).then(|| ShortForm {
        repository: format!("{owner}/{name}"),
        skill: skill.map(str::to_owned),
    })
}

/// What a URL field names for the URL rules: the URL of GitHub's short form, or the text as
/// typed.
fn typed_url(text: &str) -> String {
    short_form(text).map_or_else(|| text.trim().to_owned(), |short| short.url())
}

/// Files that break a bundle rule (a link, an unsafe or colliding name).
pub(crate) const FILES_REFUSED: &str = "Couldn't add these files";

/// "Moved to github.com/acme/tools": where a marketplace catalog moved a plugin, named by its
/// identity (host and owner/repository).
pub(crate) fn moved_to(identity: &str) -> String {
    format!("Moved to {}", visible_text(identity))
}

/// A source an agent or the command line proposed (S6a): what it proposed, shown read-only.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProposedRequest {
    pub(crate) request: SourceRequestRef,
    pub(crate) source: ProposedSource,
    /// No existing source uses this host.
    pub(crate) new_host: bool,
}

/// One fetch's identity: the answer of a fetch applies only while it is the sheet's fetch, so a
/// fetch cancelled by Escape or a Library switch cannot end the next one. It is the fetch's own
/// cancel flag.
#[derive(Clone)]
pub(crate) struct FetchToken(Arc<AtomicBool>);

impl FetchToken {
    /// The flag the fetch watches: set once the sheet lets go of it.
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }

    #[cfg(test)]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The fetch in flight.
struct Fetch {
    token: FetchToken,
    /// The source being fetched, to name it in errors.
    source: ProposedSource,
    /// The busy label shows once 300 ms passed.
    spinner: bool,
    /// The bytes received so far.
    received: u64,
}

/// Where the sheet is.
#[derive(Default)]
enum AddPhase {
    #[default]
    Closed,
    /// The fields are editable; an error from the last Continue may show.
    Editing,
    /// Getting files; the input stays.
    Fetching(Fetch),
}

/// The fields as a proposed source fills them, for the editable sheet a recovery opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Prefill {
    pub(crate) url: String,
    pub(crate) reference: String,
    pub(crate) path: String,
}

/// A fetch Continue started: what to fetch, the skill of it `owner/repo@skill` named, and the
/// token that names this fetch to its answer.
pub(crate) struct Begun {
    pub(crate) source: ProposedSource,
    pub(crate) skill: Option<String>,
    pub(crate) token: FetchToken,
}

/// The Add from Git sheet's state.
#[derive(Default)]
pub(crate) struct AddFromGitSheet {
    phase: AddPhase,
    error: Option<AddError>,
    details_open: bool,
    branch_open: bool,
    request: Option<ProposedRequest>,
    focus: Option<FieldFocus>,
    /// Values the view puts in the fields once (a proposed source made editable).
    prefill: Option<Prefill>,
    /// The repository a Discover result filled in, with the result's flags: shown while the
    /// URL still names it, and fetched anonymously then.
    discovered: Option<(ProposedSource, Discovered)>,
}

impl AddFromGitSheet {
    #[cfg(test)]
    pub(crate) const fn is_shown(&self) -> bool {
        !matches!(self.phase, AddPhase::Closed)
    }

    pub(crate) const fn is_fetching(&self) -> bool {
        matches!(self.phase, AddPhase::Fetching(_))
    }

    /// Whether the busy label shows: a fetch has run for 300 ms.
    pub(crate) const fn shows_spinner(&self) -> bool {
        matches!(self.phase, AddPhase::Fetching(Fetch { spinner: true, .. }))
    }

    /// Whether `token`'s fetch is the one the sheet is getting.
    pub(crate) fn is_current(&self, token: &FetchToken) -> bool {
        self.current(token).is_some()
    }

    fn current(&self, token: &FetchToken) -> Option<&Fetch> {
        match &self.phase {
            AddPhase::Fetching(fetch) if fetch.token.is(token) => Some(fetch),
            _ => None,
        }
    }

    fn current_mut(&mut self, token: &FetchToken) -> Option<&mut Fetch> {
        match &mut self.phase {
            AddPhase::Fetching(fetch) if fetch.token.is(token) => Some(fetch),
            _ => None,
        }
    }

    pub(crate) const fn error(&self) -> Option<&AddError> {
        self.error.as_ref()
    }

    pub(crate) const fn details_open(&self) -> bool {
        self.details_open
    }

    pub(crate) const fn branch_open(&self) -> bool {
        self.branch_open
    }

    /// The proposed source the sheet answers.
    pub(crate) const fn request(&self) -> Option<&ProposedRequest> {
        self.request.as_ref()
    }

    /// The field to focus now, once.
    pub(crate) const fn take_focus(&mut self) -> Option<FieldFocus> {
        self.focus.take()
    }

    /// Opened filled in from a Discover result: `source` was discovered, with `discovered`'s
    /// flags.
    pub(crate) fn set_discovered(
        &mut self,
        source: ProposedSource,
        discovered: Discovered,
        cx: &mut Context<Self>,
    ) {
        self.discovered = Some((source, discovered));
        cx.notify();
    }

    /// The discovery of the repository `url` names: `Some` while it is the one a Discover
    /// result filled in (any branch or folder of it), so it is fetched anonymously and its
    /// flags show.
    pub(crate) fn discovered_at(&self, url: &str) -> Option<&Discovered> {
        let typed = ProposedSource::parse(&typed_url(url), None, None).ok()?;
        self.discovered
            .as_ref()
            .filter(|(source, _)| source.url.is_same_repository(&typed.url))
            .map(|(_, discovered)| discovered)
    }

    /// Values to put in the fields now, once.
    pub(crate) const fn take_prefill(&mut self) -> Option<Prefill> {
        self.prefill.take()
    }

    /// "12 MB" once a fetch has received enough to show a progress bar.
    pub(crate) fn received(&self) -> Option<String> {
        match &self.phase {
            AddPhase::Fetching(fetch) if fetch.received >= PROGRESS_FROM_BYTES => {
                Some(received_label(fetch.received))
            }
            _ => None,
        }
    }

    /// `token`'s fetch has received `bytes`. False once it is no longer the sheet's fetch.
    pub(crate) fn set_received(
        &mut self,
        token: &FetchToken,
        bytes: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(fetch) = self.current_mut(token) else {
            return false;
        };
        if fetch.received != bytes {
            fetch.received = bytes;
            cx.notify();
        }
        true
    }

    /// Opens the sheet empty, or for a proposed source (S6a).
    pub(crate) fn open(&mut self, request: Option<ProposedRequest>, cx: &mut Context<Self>) {
        self.cancel_fetch();
        *self = Self {
            phase: AddPhase::Editing,
            focus: request.is_none().then_some(FieldFocus::Url),
            request,
            ..Self::default()
        };
        cx.notify();
    }

    /// A pasted GitHub folder link filled the fields: Branch and folder opens to show them.
    pub(crate) fn split_link_pasted(&mut self, cx: &mut Context<Self>) {
        self.branch_open = true;
        cx.notify();
    }

    pub(crate) fn toggle_branch(&mut self, cx: &mut Context<Self>) {
        self.branch_open = !self.branch_open;
        cx.notify();
    }

    pub(crate) fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.details_open = !self.details_open;
        cx.notify();
    }

    /// An error's recovery: Retry is Continue again; Change URL and Choose a folder put the
    /// cursor where the fix goes. For a proposed source, a recovery that needs editing opens
    /// the editable sheet filled in with what was proposed; the proposal keeps waiting in
    /// Review, since what is fetched then is the user's own choice.
    pub(crate) fn recover(&mut self, recovery: Recovery, cx: &mut Context<Self>) {
        if recovery.edits()
            && let Some(request) = self.request.take()
        {
            self.prefill = Some(Prefill {
                url: request.source.url.as_str().to_owned(),
                reference: request
                    .source
                    .reference
                    .as_ref()
                    .map(|reference| reference.as_str().to_owned())
                    .unwrap_or_default(),
                path: request
                    .source
                    .path
                    .as_ref()
                    .map(|path| path.as_str().to_owned())
                    .unwrap_or_default(),
            });
            self.error = None;
            self.details_open = false;
        }
        match recovery {
            Recovery::Retry | Recovery::InstallTools => {}
            Recovery::ChangeUrl => self.focus = Some(FieldFocus::Url),
            Recovery::ChooseFolder => {
                self.branch_open = true;
                self.focus = Some(FieldFocus::Folder);
            }
            Recovery::ChooseBranch => {
                self.branch_open = true;
                self.focus = Some(FieldFocus::Branch);
            }
        }
        cx.notify();
    }

    /// Continue: validates the fields (empty ones are absent) and starts fetching. `None` when a
    /// field is refused (the error shows) or a fetch is already running. A proposed source
    /// fetches exactly what was proposed. GitHub's short form names its repository's URL, and
    /// `owner/repo@skill` the skill to narrow it to.
    pub(crate) fn begin(
        &mut self,
        url: &str,
        reference: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Option<Begun> {
        fn present(value: &str) -> Option<&str> {
            Some(value.trim()).filter(|value| !value.is_empty())
        }
        if !matches!(self.phase, AddPhase::Editing) {
            return None;
        }
        let (source, skill) = if let Some(request) = &self.request {
            (request.source.clone(), None)
        } else {
            let skill = short_form(url).and_then(|short| short.skill);
            match ProposedSource::parse(&typed_url(url), present(reference), present(path)) {
                Ok(source) => (source, skill),
                Err(error) => {
                    self.error = Some(validation_error(&error));
                    self.focus = Some(match error.field.as_str() {
                        "url" => FieldFocus::Url,
                        field => {
                            self.branch_open = true;
                            if field == "reference" {
                                FieldFocus::Branch
                            } else {
                                FieldFocus::Folder
                            }
                        }
                    });
                    cx.notify();
                    return None;
                }
            }
        };
        let token = FetchToken(Arc::new(AtomicBool::new(false)));
        self.phase = AddPhase::Fetching(Fetch {
            token: token.clone(),
            source: source.clone(),
            spinner: false,
            received: 0,
        });
        self.error = None;
        cx.notify();
        Some(Begun {
            source,
            skill,
            token,
        })
    }

    /// 300 ms passed and `token`'s files are still coming: the busy label shows.
    pub(crate) fn show_spinner(&mut self, token: &FetchToken, cx: &mut Context<Self>) {
        if let Some(fetch) = self.current_mut(token)
            && !fetch.spinner
        {
            fetch.spinner = true;
            cx.notify();
        }
    }

    /// `token`'s fetch failed: the error shows under the field and the input stays. False, and
    /// nothing changes, when it is not the sheet's fetch.
    pub(crate) fn failed(
        &mut self,
        token: &FetchToken,
        error: &SourceError,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(fetch) = self.current(token) else {
            return false;
        };
        let error = fetch_error(&fetch.source, error, self.request.is_some());
        // Focus goes where the fix is: the field at fault, or the recovery button.
        self.focus = Some(match error.recovery {
            _ if self.request.is_some() => FieldFocus::Recovery,
            Some(Recovery::ChangeUrl) | None => FieldFocus::Url,
            Some(Recovery::ChooseBranch) => FieldFocus::Branch,
            Some(Recovery::ChooseFolder) => FieldFocus::Folder,
            Some(Recovery::Retry | Recovery::InstallTools) => FieldFocus::Recovery,
        });
        if error.field != ErrorField::Url {
            self.branch_open = true;
        }
        self.error = Some(error);
        self.phase = AddPhase::Editing;
        cx.notify();
        true
    }

    /// `token`'s files arrived; the install takes over. False, and nothing changes, when
    /// it is not the sheet's fetch.
    pub(crate) fn finished(&mut self, token: &FetchToken, cx: &mut Context<Self>) -> bool {
        if !self.is_current(token) {
            return false;
        }
        *self = Self::default();
        cx.notify();
        true
    }

    /// Cancel, Escape, or a Library switch: stops a fetch in flight and closes.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.cancel_fetch();
        *self = Self::default();
        cx.notify();
    }

    fn cancel_fetch(&self) {
        if let AddPhase::Fetching(fetch) = &self.phase {
            fetch.token.cancel();
        }
    }
}

#[cfg(test)]
#[path = "add_from_git_tests.rs"]
mod tests;
