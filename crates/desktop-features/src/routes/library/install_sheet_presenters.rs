//! Copy for the Install sheet (design spec S2) and the permission review it shares. Every
//! string from the source (names, paths, descriptions, field values) goes through the sanitiser
//! and is never rendered as Markdown. Copy never says "safe", "verified", or "no issues".

use super::install_sheet::{SheetSource, SheetSubject};
use domain::trust::{TrustFlag, visible_text};
use engine::install_preview::{
    CLEAN_PREVIEW_NOTE, FLAGS_ARE_HINTS, InstallDecision, InstallPreview, InstallRefusal,
    NO_LICENCE, NOTHING_TO_INSTALL, Permission, PermissionsAsk, PreviewFile,
};

pub(crate) const INSTALL_CONFIRM: &str = "Install";
pub(crate) const INSTALL_BUSY: &str = "Installing";
pub(crate) const APPROVE_CONFIRM: &str = "Approve";
pub(crate) const APPROVE_BUSY: &str = "Approving";
pub(crate) const INSTALL_CANCEL: &str = "Cancel";
pub(crate) use crate::presenters::TRY_AGAIN;
pub(crate) const RETRY: &str = TRY_AGAIN;
pub(crate) const ALLOW: &str = "Allow";
pub(crate) const DONT_ALLOW: &str = "Don't allow";
pub(crate) const INSTALL_FAILED: &str = "Couldn't install. Nothing changed.";
pub(crate) const APPROVE_FAILED: &str = "Couldn't approve. Nothing changed.";
/// Shown after a decision was refused because the files changed since they were shown.
pub(crate) const SOURCE_CHANGED: &str = "Source changed. Nothing installed.";

/// Why an install was refused when a replaced skill's copy in a harness could not move:
/// "A copy of review in Claude Code changed while moving. Nothing installed." when it was
/// edited there, or "Claude Code manages its copy of review, so it can't move. Nothing
/// installed." when it sits where Kitling may not change it. `None` unless `detail` is that
/// typed conflict. The skill is named from `names`, the preview's members by the Resource each
/// may replace.
pub(crate) fn copy_changed_line(
    detail: &str,
    names: &[(domain::identifiers::ResourceId, String)],
) -> Option<String> {
    let (harness, resource_id, change) = engine::install_preview::copy_changed_of(detail)?;
    let skill = names
        .iter()
        .find(|(id, _)| *id == resource_id)
        .map_or_else(|| "a skill".to_owned(), |(_, name)| visible_text(name));
    let harness = runtime::harness_catalog::display_name(harness);
    Some(match change {
        engine::install_preview::CopyChange::Edited => {
            format!("A copy of {skill} in {harness} changed while moving. Nothing installed.")
        }
        engine::install_preview::CopyChange::Managed => {
            format!("{harness} manages its copy of {skill}, so it can't move. Nothing installed.")
        }
    })
}

pub(crate) const ALREADY_ADDED: &str = "Already added. Nothing changed.";
pub(crate) const REQUESTED_FROM_CLI: &str = "Requested from the command line";
pub(crate) const DECLINE: &str = "Decline";
pub(crate) const WHERE_IT_GOES: &str = "Where it goes";
pub(crate) const FLAGS: &str = "Flags";
pub(crate) const FILES: &str = "Files";
pub(crate) const DESCRIPTION: &str = "Description";
pub(crate) const LIBRARY_ONLY: &str = "Keeps it in your Library only";
pub(crate) fn install_place(subject: &SheetSubject) -> Option<String> {
    let preview = subject.install_preview()?;
    Some(
        preview
            .project_name
            .as_deref()
            .map_or_else(|| ALL_PROJECTS.to_owned(), visible_text),
    )
}

pub(crate) const ALL_PROJECTS: &str = "All projects";
pub(crate) fn install_place_menu_label(place: &str) -> String {
    format!("Installs to {place}. Change where it goes")
}

pub(crate) fn install_refusal(detail: &str) -> Option<&'static str> {
    if detail.contains(engine::install_preview::PROJECT_UNTRUSTED) {
        Some(PROJECT_UNTRUSTED_LINE)
    } else if detail.contains(engine::install_preview::REQUEST_SCOPE) {
        Some(REQUEST_SCOPE_LINE)
    } else {
        None
    }
}

/// The install into an untrusted Project was refused.
const PROJECT_UNTRUSTED_LINE: &str = "Trust this project first. Nothing changed.";
const REQUEST_SCOPE_LINE: &str = "Requests install for all projects. Nothing changed.";

/// The empty state, or why the source cannot be installed. Every refusal reaching the sheet
/// is already in plain words (the controller maps the engine's and git's text).
pub(crate) fn refusal_line(refusal: &InstallRefusal) -> String {
    match refusal {
        InstallRefusal::NothingToInstall => NOTHING_TO_INSTALL.to_owned(),
        InstallRefusal::Refused(line) => visible_text(line),
    }
}

pub(crate) const NOTHING_TO_APPROVE: &str = "Nothing waits for approval";
pub(crate) const DECISION_REQUIRED: &str = "decision required";

pub(crate) fn sheet_title(subject: Option<&SheetSubject>) -> String {
    match subject {
        Some(SheetSubject::Approve(_)) => "Review permissions".to_owned(),
        None => INSTALL_CONFIRM.to_owned(),
        Some(SheetSubject::Install(preview)) => {
            format!("{INSTALL_CONFIRM} {}", visible_text(&preview.name))
        }
    }
}

pub(crate) fn unread_title(source: &SheetSource) -> String {
    match source {
        SheetSource::Resource(_) => "Review permissions".to_owned(),
        SheetSource::Folder(_) => {
            format!("{INSTALL_CONFIRM} {}", visible_text(&source_name(source)))
        }
        SheetSource::Archive { path } => {
            let name = folder_name(path);
            let stem = name.strip_suffix(".zip").unwrap_or(name);
            format!("{INSTALL_CONFIRM} {}", visible_text(stem))
        }
    }
}

pub(crate) fn adds_line(harnesses: &[domain::harness::HarnessId]) -> String {
    if harnesses.is_empty() {
        LIBRARY_ONLY.to_owned()
    } else {
        format!(
            "Adds to {}",
            crate::routes::discover::discover_presenters::harness_names(harnesses)
        )
    }
}

/// What the receiving harnesses can do with what is installed: one sentence, after [`adds_line`]
/// has named them. Copy never says it is safe.
pub(crate) const fn harnesses_can_run(harnesses: usize) -> Option<&'static str> {
    match harnesses {
        0 => None,
        1 => Some("It can read and run these files."),
        _ => Some("They can read and run these files."),
    }
}

pub(crate) const CHANGE: &str = "Change";
pub(crate) const DONE: &str = "Done";
pub(crate) const CONFIRM_KEY_TIP: &str = "Or press ⌘Return";

pub(crate) const OFFLINE: &str = "Offline";
/// A git read that found git missing; Install tools asks macOS for it.
pub(crate) const NEEDS_GIT: &str = "Needs git";

pub(crate) fn source_name(source: &SheetSource) -> String {
    match source {
        SheetSource::Folder(path) | SheetSource::Archive { path } => folder_name(path).to_owned(),
        SheetSource::Resource(_) => "its files".to_owned(),
    }
}

pub(crate) fn install_loading(source: &SheetSource) -> String {
    let verb = match source {
        SheetSource::Archive { .. } => "Opening",
        SheetSource::Folder(_) | SheetSource::Resource(_) => "Reading",
    };
    format!("{verb} {}", visible_text(&source_name(source)))
}

pub(crate) fn archive_line(name: &str) -> String {
    format!("From {}", visible_text(name))
}

pub(crate) fn archive_refusal_line(
    refusal: &harnesses::skill_archive::SkillArchiveRefusal,
) -> String {
    use harnesses::skill_archive::SkillArchiveRefusal as Refusal;
    let quoted = |path: &str| visible_text(path);
    match refusal {
        Refusal::NotAZip => "This file isn't a zip. Open a .zip that holds one skill.".to_owned(),
        Refusal::Damaged => "This zip is damaged, so Kitling didn't open it.".to_owned(),
        Refusal::TooLarge { limit_bytes } => format!(
            "This zip is larger than {}, Kitling's limit for one skill.",
            megabytes(*limit_bytes)
        ),
        Refusal::TooManyFiles { limit } => format!(
            "This zip holds more than {} files, Kitling's limit for one skill.",
            thousands(*limit)
        ),
        Refusal::FileTooLarge { path, limit_bytes } => format!(
            "This zip has a file larger than {} ({}), so Kitling didn't open it.",
            megabytes(*limit_bytes),
            quoted(path)
        ),
        Refusal::OutsideFolder { path } => format!(
            "This zip has a file outside its folder ({}), so Kitling didn't open it.",
            quoted(path)
        ),
        Refusal::Link { path } => format!(
            "This zip has a link ({}), so Kitling didn't open it.",
            quoted(path)
        ),
        Refusal::UnsafeName { path } => format!(
            "This zip has a file name Kitling can't use ({}), so it didn't open it.",
            quoted(path)
        ),
        Refusal::NamesCollide { first, second } => format!(
            "This zip has two files that would be one on this Mac ({} and {}), so Kitling \
             didn't open it.",
            quoted(first),
            quoted(second)
        ),
        Refusal::SeveralFolders { count } => {
            format!("This zip holds {count} skill folders. Open a zip with one skill.")
        }
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes / (1024 * 1024))
}

fn thousands(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub(crate) fn name_taken_line(name: &str) -> String {
    format!("You already have a skill named {}.", visible_text(name))
}

pub(crate) fn keep_both_line(slug: &str) -> String {
    format!("Adds it as {}.", visible_text(slug))
}

/// Why Replace yours can't be chosen, from what stops it: a harness copy of the person's
/// skill that can't leave its folder with nothing lost.
pub(crate) fn replace_unavailable_line(
    name: &str,
    reason: engine::install_preview::NotReplaceable,
) -> String {
    use engine::install_preview::NotReplaceable;
    let name = visible_text(name);
    match reason {
        NotReplaceable::EditedIn(harness) => format!(
            "Your {name} was changed in {}, so it can't be replaced here.",
            runtime::harness_catalog::display_name(harness)
        ),
        NotReplaceable::OutOfReach(harness) => format!(
            "Kitling can't change your {name} in {}, so it can't be replaced here.",
            runtime::harness_catalog::display_name(harness)
        ),
        NotReplaceable::Linked(harness) => format!(
            "Your {name} in {} is a link to your own files, so it can't be replaced here.",
            runtime::harness_catalog::display_name(harness)
        ),
    }
}

pub(crate) const ALREADY_HAVE_IT: &str = "You already have this skill.";
pub(crate) const KEEP_BOTH: &str = "Keep both";
pub(crate) const REPLACE_YOURS: &str = "Replace yours";
pub(crate) const CLOSE: &str = "Close";
pub(crate) fn replaced_line(name: &str) -> String {
    format!("{} replaced", visible_text(name))
}

pub(crate) fn read_failure_line(
    source: &SheetSource,
    failure: &desktop_app::catalog::ReadFailure,
) -> String {
    use desktop_app::catalog::ReadFailure;
    match failure {
        ReadFailure::Offline => OFFLINE.to_owned(),
        ReadFailure::NeedsGit => NEEDS_GIT.to_owned(),
        ReadFailure::Failed(_) => format!("Couldn't read {}", visible_text(&source_name(source))),
    }
}

fn folder_name(path: &str) -> &str {
    path.rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

/// The marker a Kitling pick carries in place of its address. It never claims the pick is
/// safe.
pub(crate) const KITLING_PICK: &str = "Kitling pick";

pub(crate) fn source_line(subject: &SheetSubject) -> String {
    match subject {
        SheetSubject::Install(preview) => visible_text(&preview.address),
        SheetSubject::Approve(review) => visible_text(&review.name),
    }
}

pub(crate) fn decision_heading(decision: &InstallDecision) -> String {
    visible_text(folder_name(&decision.path))
}

pub(crate) fn permission_sentence(ask: &PermissionsAsk) -> String {
    match ask {
        PermissionsAsk::Fields(fields) => permission_sentences(fields).join(". "),
        PermissionsAsk::Unreadable => "Its permissions can't be read".to_owned(),
    }
}

fn permission_sentences(fields: &[Permission]) -> Vec<String> {
    let mut sentences = Vec::new();
    for permission in fields {
        let value = visible_text(&permission.value);
        let sentence = match permission.field.as_str() {
            "allowed-tools" | "tools" => format!("Runs {value} without asking"),
            "permissionMode" => format!("Sets its permission mode to {value}"),
            "hooks" => format!("Runs hooks on {value}"),
            "mcpServers" | "dependencies" => format!("Adds tool servers: {value}"),
            "model" => format!("Uses the {value} model"),
            "context" => format!("Runs in a {value} context"),
            "agent" => format!("Runs as the {value} agent"),
            _ => format!("Can do more without asking: {value}"),
        };
        if !sentences.contains(&sentence) {
            sentences.push(sentence);
        }
    }
    sentences
}

fn permission_summary(field: &str) -> &'static str {
    match field {
        "allowed-tools" | "tools" => "Runs tools without asking",
        "permissionMode" => "Sets its permission mode",
        "hooks" => "Runs hooks",
        "mcpServers" | "dependencies" => "Adds tool servers",
        "model" => "Picks its model",
        "context" => "Sets its context",
        "agent" => "Runs as another agent",
        _ => "Can do more without asking",
    }
}

pub(crate) const MAX_LABEL_WORDS: usize = 8;

pub(crate) fn permission_label(file: Option<&str>, ask: &PermissionsAsk) -> String {
    let PermissionsAsk::Fields(fields) = ask else {
        return permission_sentence(ask);
    };
    let words = |text: &str| text.split_whitespace().count();
    let prefix = file.map(|file| format!("{}: ", visible_text(file)));
    let budget = MAX_LABEL_WORDS - usize::from(prefix.is_some());
    let sentences = permission_sentences(fields);
    let full = sentences.join(". ");
    let label = if words(&full) <= budget {
        full
    } else {
        let more = sentences.len().saturating_sub(1);
        let suffix_words = if more > 0 { 3 } else { 0 };
        let first = sentences.first().map_or("", String::as_str);
        let lead = if words(first) + suffix_words <= budget {
            first.to_owned()
        } else {
            permission_summary(fields.first().map_or("", |field| field.field.as_str())).to_owned()
        };
        if more > 0 {
            format!("{lead} and {more} more")
        } else {
            lead
        }
    };
    format!("{}{label}", prefix.unwrap_or_default())
}

pub(crate) fn unanswered_line(unanswered: usize) -> String {
    format!(
        "{} left",
        crate::presenters::counted(unanswered, "question", "questions")
    )
}

pub(crate) fn details_label(preview: &InstallPreview, open: bool) -> String {
    let verb = if open { "Hide details" } else { "Show details" };
    match preview.flags.len() {
        0 => verb.to_owned(),
        flags => format!(
            "{verb} ({})",
            crate::presenters::counted(flags, "flag", "flags")
        ),
    }
}

pub(crate) fn flag_line(flag: &TrustFlag) -> String {
    let line = flag.line.map_or_default(|number| format!(":{number}"));
    let detail = flag
        .detail
        .as_deref()
        .map_or_default(|detail| format!(": {}", visible_text(detail)));
    format!(
        "{} ({}{line}){detail}",
        flag.kind.label(),
        visible_text(&flag.path)
    )
}

pub(crate) fn file_line(file: &PreviewFile) -> String {
    let size = byte_count(file.size);
    let path = visible_text(&file.path);
    if file.executable {
        format!("{path} ({size}, executable)")
    } else {
        format!("{path} ({size})")
    }
}

fn byte_count(size: u64) -> String {
    match size {
        1 => "1 byte".to_owned(),
        size if size < 1024 => format!("{size} bytes"),
        size if size < 1024 * 1024 => format!("{} KB", size.div_ceil(1024)),
        size => format!("{} MB", size.div_ceil(1024 * 1024)),
    }
}

pub(crate) fn honesty_line(preview: &InstallPreview) -> String {
    let licence = preview
        .licence
        .as_deref()
        .map_or_else(|| NO_LICENCE.to_owned(), visible_text);
    if preview.flags.is_empty() {
        format!("{licence}. {CLEAN_PREVIEW_NOTE}")
    } else {
        format!("{licence}. {FLAGS_ARE_HINTS}")
    }
}

#[cfg(test)]
#[path = "install_sheet_presenters_tests.rs"]
mod tests;
