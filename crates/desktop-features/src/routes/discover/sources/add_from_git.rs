//! The Add from Git sheet's state and copy.
//!
//! It only fetches: Continue validates the URL, branch, and folder, gets the files, and hands
//! them to a one-click install, which grants nothing. Git's own text appears only under Show
//! details, sanitised.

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
pub(crate) const URL_HINT: &str = "A git repository, owner/repo, or owner/repo@skill.";
pub(crate) const NOT_A_LINK: &str =
    "Kitling can't add from this link. Paste a git repository, owner/repo, or owner/repo@skill.";
pub(crate) const BRANCH_AND_FOLDER: &str = "Branch and folder";
pub(crate) const BRANCH_LABEL: &str = "Branch or tag";
pub(crate) const FOLDER_LABEL: &str = "Folder";
pub(crate) const CONTINUE: &str = "Continue";
pub(crate) const REVIEW_FILES: &str = "Review files";
pub(crate) const GETTING_FILES: &str = "Getting files";
pub(crate) use crate::presenters::CANCEL;
pub(crate) const DECLINE: &str = "Decline";
pub(crate) const NEW_HOST: &str = "⚑ New host";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Recovery {
    Retry,
    /// Asks macOS to install the command line tools (`xcode-select --install`), only when
    /// pressed.
    InstallTools,
    ChangeUrl,
    ChooseFolder,
    ChooseBranch,
}

impl Recovery {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Retry => crate::routes::discover::install::install_sheet_presenters::RETRY,
            Self::InstallTools => "Install tools",
            Self::ChangeUrl => "Change URL",
            Self::ChooseFolder => "Choose a folder",
            Self::ChooseBranch => "Choose a branch",
        }
    }

    pub(crate) const fn edits(self) -> bool {
        matches!(
            self,
            Self::ChangeUrl | Self::ChooseFolder | Self::ChooseBranch
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FieldFocus {
    Url,
    Branch,
    Folder,
    Recovery,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ErrorField {
    #[default]
    Url,
    Branch,
    Folder,
}

pub(crate) fn received_label(bytes: u64) -> String {
    format!("{} MB", bytes / 1_000_000)
}

pub(crate) const PROGRESS_FROM_BYTES: u64 = 1_000_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AddError {
    pub(crate) message: String,
    pub(crate) field: ErrorField,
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
/// (`proposed`) that cannot be reached names its host.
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

/// The failure of a read asked for while no Library is open (it is closing or switching).
pub(crate) fn library_not_open() -> SourceError {
    SourceError::Library("Your Library isn’t open.".to_owned())
}

/// Why reading `source` failed, in plain words (at most eight, never git's or the engine's own
/// text), and its one recovery: the copy Add from Git shows under its field and the Install
/// sheet shows for a git source or plugin it could not read. A proposed source (`proposed`)
/// that cannot be reached names its host.
#[allow(
    clippy::too_many_lines,
    reason = "one exhaustive match arm per SourceErrorKind"
)]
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
            crate::routes::discover::install::install_sheet_presenters::NEEDS_GIT.to_owned(),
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
            crate::routes::discover::install::install_sheet_presenters::OFFLINE.to_owned(),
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
        SourceErrorKind::NotInCatalog => (
            "Not listed in this marketplace".to_owned(),
            Some(Recovery::ChangeUrl),
        ),
        // A source kind Kitling can't fetch, or a marketplace whose plugin moved off it.
        SourceErrorKind::Unsupported => (
            "Kitling can’t read this source".to_owned(),
            Some(Recovery::Retry),
        ),
        SourceErrorKind::Other => ("Couldn’t get files".to_owned(), Some(Recovery::Retry)),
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
        .or_else(|| text.strip_prefix("http://"))
        .unwrap_or(text);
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ShortForm {
    pub(crate) repository: String,
    pub(crate) skill: Option<String>,
}

impl ShortForm {
    pub(crate) fn url(&self) -> String {
        format!("https://github.com/{}", self.repository)
    }

    pub(crate) fn line(&self) -> String {
        self.skill.as_ref().map_or_else(
            || format!("Repository github.com/{}", self.repository),
            |skill| format!("Skill {skill} in github.com/{}", self.repository),
        )
    }
}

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
    // GitHub names no owner with a dot: that is a host.
    let is_owner = named(owner) && !owner.contains('.');
    (is_owner && named(name) && skill.is_none_or(named)).then(|| ShortForm {
        repository: format!("{owner}/{name}"),
        skill: skill.map(str::to_owned),
    })
}

/// The URL a typed address names: `owner/repo` is on GitHub, and an address that begins with its
/// host needs no `https://`.
fn typed_url(text: &str) -> String {
    let text = text.trim().trim_end_matches('/');
    if let Some(short) = short_form(text) {
        return short.url();
    }
    let begins_with_host = text.split_once('/').is_some_and(|(authority, _)| {
        let (host, port) = authority.split_once(':').unwrap_or((authority, ""));
        host.contains('.')
            && host.starts_with(|c: char| c.is_ascii_alphanumeric())
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
            && port.chars().all(|c| c.is_ascii_digit())
    });
    if begins_with_host {
        format!("https://{text}")
    } else {
        text.to_owned()
    }
}

/// The source one field names, read as Add from Git reads its three. `None` for
/// `owner/repo@skill` too: one field adds everything the source has.
pub(crate) fn typed_source(text: &str) -> Option<ProposedSource> {
    if short_form(text).is_some_and(|short| short.skill.is_some()) {
        return None;
    }
    let (url, reference, path) = split_github_link(text).map_or_else(
        || (typed_url(text), String::new(), String::new()),
        |link| (link.url, link.reference, link.path),
    );
    ProposedSource::parse(&url, present(&reference), present(&path)).ok()
}

fn present(value: &str) -> Option<&str> {
    Some(value.trim()).filter(|value| !value.is_empty())
}

pub(crate) const FILES_REFUSED: &str = "Couldn't add these files";

pub(crate) fn moved_to(identity: &str) -> String {
    format!("Moved to {}", visible_text(identity))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProposedRequest {
    pub(crate) request: SourceRequestRef,
    pub(crate) source: ProposedSource,
    pub(crate) new_host: bool,
}

/// One fetch's identity: the answer of a fetch applies only while it is the sheet's fetch, so a
/// fetch cancelled by Escape or a Library switch cannot end the next one. It is the fetch's own
/// cancel flag.
#[derive(Clone)]
pub(crate) struct FetchToken(Arc<AtomicBool>);

impl FetchToken {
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

struct Fetch {
    token: FetchToken,
    source: ProposedSource,
    spinner: bool,
    received: u64,
}

#[derive(Default)]
enum AddPhase {
    #[default]
    Closed,
    Editing,
    Fetching(Fetch),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Prefill {
    pub(crate) url: String,
    pub(crate) reference: String,
    pub(crate) path: String,
}

pub(crate) struct Begun {
    pub(crate) source: ProposedSource,
    pub(crate) skill: Option<String>,
    pub(crate) token: FetchToken,
}

#[derive(Default)]
pub(crate) struct AddFromGitSheet {
    phase: AddPhase,
    error: Option<AddError>,
    details_open: bool,
    branch_open: bool,
    request: Option<ProposedRequest>,
    focus: Option<FieldFocus>,
    prefill: Option<Prefill>,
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

    pub(crate) const fn shows_spinner(&self) -> bool {
        matches!(self.phase, AddPhase::Fetching(Fetch { spinner: true, .. }))
    }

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

    pub(crate) const fn request(&self) -> Option<&ProposedRequest> {
        self.request.as_ref()
    }

    pub(crate) const fn take_focus(&mut self) -> Option<FieldFocus> {
        self.focus.take()
    }

    pub(crate) fn set_discovered(
        &mut self,
        source: ProposedSource,
        discovered: Discovered,
        cx: &mut Context<Self>,
    ) {
        self.discovered = Some((source, discovered));
        cx.notify();
    }

    pub(crate) fn discovered_at(&self, url: &str) -> Option<&Discovered> {
        let typed = ProposedSource::parse(&typed_url(url), None, None).ok()?;
        self.discovered
            .as_ref()
            .filter(|(source, _)| source.url.is_same_repository(&typed.url))
            .map(|(_, discovered)| discovered)
    }

    pub(crate) const fn take_prefill(&mut self) -> Option<Prefill> {
        self.prefill.take()
    }

    pub(crate) fn received(&self) -> Option<String> {
        match &self.phase {
            AddPhase::Fetching(fetch) if fetch.received >= PROGRESS_FROM_BYTES => {
                Some(received_label(fetch.received))
            }
            _ => None,
        }
    }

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
                    .map_or_default(|reference| reference.as_str().to_owned()),
                path: request
                    .source
                    .path
                    .as_ref()
                    .map_or_default(|path| path.as_str().to_owned()),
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

    pub(crate) fn begin(
        &mut self,
        url: &str,
        reference: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Option<Begun> {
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

    pub(crate) fn show_spinner(&mut self, token: &FetchToken, cx: &mut Context<Self>) {
        if let Some(fetch) = self.current_mut(token)
            && !fetch.spinner
        {
            fetch.spinner = true;
            cx.notify();
        }
    }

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
