//! Turns parsed commands into `kitling.cli/1` requests and runs them over a transport.

use crate::args::{
    ContextAction, ContextDocAction, ContextFileAction, DocumentFields, InstallArgs, LibraryAction,
    ListArgs, Precondition, ProjectAction, PromptAction, ProposalsAction, ResourceAction,
    ResourceFields, SourceAction, UninstallArgs, Verb,
};
use crate::transport::{Target, Transport};
use domain::{installation::InstallPlan, prompt_context::ContentFormat, resource::ResourceKind};
use engine::operation::Actor;
use protocol::{
    request::{Request, RequestEnvelope},
    response::{ErrorBody, ErrorCode, Response},
};
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

type Outcome<T> = Result<T, Box<Response>>;

#[allow(clippy::unnecessary_box_returns)] // Always the `Err` of an `Outcome<_>`.
fn usage(message: impl Into<String>) -> Box<Response> {
    Box::new(Response::failure(
        ErrorBody::new(ErrorCode::Usage, message),
        None,
    ))
}

const STALE_RESOURCE_MESSAGE: &str = "the resource changed since ";

fn refresh_command(request: &Request) -> Option<String> {
    match request {
        Request::ResourceUpdate { kind, selector, .. }
        | Request::ResourcePublish { kind, selector, .. }
        | Request::ResourceDelete { kind, selector, .. }
        | Request::ResourcePropose { kind, selector, .. }
        | Request::InstallPlan { kind, selector, .. }
        | Request::InstallApply { kind, selector, .. }
        | Request::Uninstall { kind, selector, .. } => {
            Some(format!("kitling {} get {selector}", kind.wire_value()))
        }
        _ => None,
    }
}

/// A transport opened on first use, so usage errors never touch the Library.
pub struct Session {
    target: Target,
    transport: Option<Transport>,
}

impl Session {
    #[must_use]
    pub const fn new(target: Target) -> Self {
        Self {
            target,
            transport: None,
        }
    }

    pub fn set_actor(&mut self, actor: Actor) {
        self.target.actor = actor;
        self.release();
    }

    pub fn release(&mut self) {
        self.transport = None;
    }

    pub fn send(&mut self, request: Request) -> Response {
        let refresh = refresh_command(&request);
        let mut response = self.request(request);
        if let (Some(refresh), Some(error)) = (refresh, response.error.as_mut())
            && error.code == ErrorCode::Conflict
            && error.message.starts_with(STALE_RESOURCE_MESSAGE)
        {
            error.message = format!(
                "{}; re-run `{refresh}` and retry with the new --if-match",
                error.message
            );
        }
        response
    }

    pub fn request(&mut self, request: Request) -> Response {
        let transport = match self.transport.take() {
            Some(transport) => transport,
            None => match Transport::open(&self.target) {
                Ok(transport) => transport,
                Err(error) => return Response::failure(error, None),
            },
        };
        let response = self
            .transport
            .insert(transport)
            .send(RequestEnvelope::new(request), &self.target.actor);
        if response
            .error
            .as_ref()
            .is_some_and(|error| error.code == ErrorCode::AppUnavailable)
        {
            // A broken app session is reopened (or replaced in process) on the next request.
            self.release();
        }
        response
    }

    fn require(&mut self, request: Request) -> Outcome<Response> {
        let response = self.send(request);
        if response.ok {
            Ok(response)
        } else {
            Err(Box::new(response))
        }
    }
}

pub fn run(session: &mut Session, command: Verb) -> Response {
    match execute(session, command) {
        Ok(response) => response,
        Err(response) => *response,
    }
}

fn execute(session: &mut Session, command: Verb) -> Outcome<Response> {
    Ok(match command {
        Verb::Status => session.send(Request::LibraryStatus),
        Verb::Skill(args) => resource(session, ResourceKind::Skill, args.action)?,
        Verb::Agent(args) => resource(session, ResourceKind::Agent, args.action)?,
        Verb::Command(args) => resource(session, ResourceKind::Command, args.action)?,
        Verb::Instruction(args) => resource(session, ResourceKind::Instruction, args.action)?,
        Verb::Install(args) => install(session, args)?,
        Verb::Apply { plan } => {
            let text = std::fs::read_to_string(&plan)
                .map_err(|error| usage(format!("could not read {}: {error}", plan.display())))?;
            let plan: InstallPlan = serde_json::from_str(&text)
                .map_err(|error| usage(format!("{} is not a plan: {error}", plan.display())))?;
            session.send(Request::InstallApplyPlan {
                plan: Box::new(plan),
            })
        }
        Verb::Uninstall(args) => session.send(uninstall(args)),
        Verb::Prompt { action } => prompt(session, action)?,
        Verb::Context { action } => context(session, action)?,
        Verb::Project {
            action: ProjectAction::Add { name, path },
        } => session.send(Request::ProjectAdd {
            name,
            path: absolute(&path)?.display().to_string(),
        }),
        Verb::Library {
            action: LibraryAction::Export { file },
        } => session.send(Request::LibraryExport {
            file: absolute(&file)?.display().to_string(),
        }),
        Verb::Library {
            action: LibraryAction::Import { file },
        } => session.send(Request::LibraryImport {
            file: absolute(&file)?.display().to_string(),
        }),
        Verb::Import {
            file,
            dry_run,
            digest,
            allow,
            deny,
            skip_targets,
        } => {
            let path = absolute(&file)?;
            if !path.is_dir() {
                return Ok(session.send(Request::ResourceImport {
                    path: path.display().to_string(),
                    review: None,
                }));
            }
            import_folder(
                session,
                path.display().to_string(),
                dry_run,
                digest,
                FolderAnswers {
                    allow,
                    deny,
                    skip_targets,
                },
            )?
        }
        Verb::Source { action } => session.send(source(action)),
        Verb::Proposals {
            action:
                ProposalsAction::List {
                    selector,
                    kind,
                    limit,
                },
        } => session.send(Request::ProposalList {
            kind: kind.map(Into::into),
            selector,
            limit,
        }),
        Verb::Policy { .. } | Verb::Mcp(_) | Verb::Eval(_) => {
            return Err(usage("this command does not talk to a Library"));
        }
    })
}

/// The request for one `source` command. Adding without `--dry-run` asks the user: the source
/// is stored as a proposal that the user reviews and installs in Kitling, because installing is a
/// trust grant the command line never makes.
fn source(action: SourceAction) -> Request {
    match action {
        SourceAction::Add {
            url,
            reference,
            path,
            dry_run: true,
        } => Request::SourcePreview {
            url,
            reference,
            path,
        },
        SourceAction::Add {
            url,
            reference,
            path,
            dry_run: false,
        } => Request::SourcePropose {
            url,
            reference,
            path,
        },
        SourceAction::List { limit } => Request::SourceList { limit },
        SourceAction::Check { source } => Request::SourceUpdateCheck { source },
    }
}

pub fn absolute(path: &Path) -> Outcome<PathBuf> {
    std::path::absolute(path)
        .map_err(|error| usage(format!("could not resolve {}: {error}", path.display())))
}

fn read_body(file: &Path) -> Outcome<String> {
    if file == Path::new("-") {
        let mut body = String::new();
        std::io::stdin()
            .read_to_string(&mut body)
            .map_err(|error| usage(format!("could not read stdin: {error}")))?;
        Ok(body)
    } else {
        std::fs::read_to_string(file)
            .map_err(|error| usage(format!("could not read {}: {error}", file.display())))
    }
}

fn optional_body(file: Option<&Path>) -> Outcome<Option<String>> {
    file.map(read_body).transpose()
}

fn required_name(name: Option<String>) -> Outcome<String> {
    name.ok_or_else(|| usage("create needs --name"))
}

fn required_body(file: Option<&Path>) -> Outcome<String> {
    optional_body(file)?.ok_or_else(|| usage("create needs --file <path> or --file -"))
}

fn format(value: Option<&str>) -> Outcome<Option<ContentFormat>> {
    value
        .map(|value| {
            serde_json::from_value(Value::String(value.to_owned()))
                .map_err(|_| usage(format!("unknown content format {value:?}")))
        })
        .transpose()
}

fn require_precondition(precondition: &Precondition) -> Outcome<()> {
    if precondition.if_match.is_none() && !precondition.force {
        return Err(usage("this change needs --if-match <etag> (or --force)"));
    }
    Ok(())
}

fn etag_for_change(
    session: &mut Session,
    precondition: &Precondition,
    get: Request,
) -> Outcome<String> {
    require_precondition(precondition)?;
    match &precondition.if_match {
        Some(etag) => Ok(etag.clone()),
        None => session
            .require(get)?
            .etag
            .ok_or_else(|| usage("the current entity has no etag")),
    }
}

#[allow(clippy::too_many_lines)] // One arm per action; the mapping reads best in one match.
fn resource(
    session: &mut Session,
    kind: ResourceKind,
    action: ResourceAction,
) -> Outcome<Response> {
    let get = |selector: &str| Request::ResourceGet {
        kind,
        selector: selector.to_owned(),
    };
    Ok(match action {
        ResourceAction::List(ListArgs {
            query,
            offset,
            limit,
        }) => session.send(Request::ResourceList {
            kind,
            query,
            offset,
            limit,
        }),
        ResourceAction::Get { selector } => session.send(get(&selector)),
        ResourceAction::Create {
            fields,
            project,
            idempotency_key,
        } => {
            let name = required_name(fields.name)?;
            let content = required_body(fields.file.as_deref())?;
            session.send(Request::ResourceCreate {
                kind,
                name,
                description: fields.description.unwrap_or_default(),
                content,
                tags: fields.tags,
                project_id: project,
                idempotency_key,
            })
        }
        ResourceAction::Update {
            selector,
            fields,
            precondition,
            no_publish,
        } => {
            let if_match = etag_for_change(session, &precondition, get(&selector))?;
            let (name, description, content, tags) = given(fields)?;
            session.send(Request::ResourceUpdate {
                kind,
                selector,
                if_match,
                name,
                description,
                content,
                tags,
                publish: no_publish.then_some(false),
            })
        }
        ResourceAction::Publish {
            selector,
            revision,
            precondition,
        } => {
            let if_match = etag_for_change(session, &precondition, get(&selector))?;
            session.send(Request::ResourcePublish {
                kind,
                selector,
                revision_id: revision,
                if_match,
            })
        }
        ResourceAction::History {
            selector,
            include_unpublished,
            limit,
        } => session.send(Request::ResourceHistory {
            kind,
            selector,
            include_unpublished,
            limit,
        }),
        ResourceAction::Delete {
            selector,
            precondition,
            dry_run,
        } => {
            let if_match = etag_for_change(session, &precondition, get(&selector))?;
            session.send(Request::ResourceDelete {
                kind,
                selector,
                if_match,
                dry_run,
            })
        }
        ResourceAction::Off { selector } => {
            session.send(Request::ResourceTurnOff { kind, selector })
        }
        ResourceAction::On { selector } => session.send(Request::ResourceTurnOn { kind, selector }),
        ResourceAction::Propose {
            selector,
            fields,
            if_match,
            proposal_id,
        } => {
            let (name, description, content, tags) = given(fields)?;
            session.send(Request::ResourcePropose {
                kind,
                selector,
                if_match,
                proposal_id,
                name,
                description,
                content,
                tags,
            })
        }
    })
}

type ChangedFields = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<String>>,
);

fn given(fields: ResourceFields) -> Outcome<ChangedFields> {
    Ok((
        fields.name,
        fields.description,
        optional_body(fields.file.as_deref())?,
        (!fields.tags.is_empty()).then_some(fields.tags),
    ))
}

struct FolderAnswers {
    allow: Vec<String>,
    deny: Vec<String>,
    skip_targets: Vec<String>,
}

fn import_folder(
    session: &mut Session,
    path: String,
    dry_run: bool,
    digest: Option<String>,
    answers: FolderAnswers,
) -> Outcome<Response> {
    let preview = session.require(Request::ResourceImportPreview { path: path.clone() })?;
    if dry_run {
        return Ok(preview);
    }
    let Some(digest) = digest else {
        return Err(usage(
            "preview the folder with --dry-run first, then pass its --digest and answer each \
             decision with --allow or --deny",
        ));
    };
    let data = preview
        .data
        .as_ref()
        .ok_or_else(|| usage("the preview carries no data"))?;
    let preview: protocol::install_preview::InstallPreviewDto =
        serde_json::from_value(data.clone())
            .map_err(|error| usage(format!("the preview could not be read: {error}")))?;
    if preview.digest != digest {
        return Err(Box::new(Response::failure(
            ErrorBody::new(ErrorCode::Conflict, "Source changed. Nothing installed."),
            None,
        )));
    }
    let mut review = protocol::request::InstallReview {
        digest,
        skip_targets: answers.skip_targets,
        ..protocol::request::InstallReview::default()
    };
    let mut unanswered = Vec::new();
    for decision in &preview.decisions {
        if decision.permissions.is_some() {
            let kind = domain::trust::ApprovalKind::Permissions;
            let approval = domain::trust::FileApproval {
                path: decision.path.clone(),
                digest: decision.digest.clone(),
                kind,
            };
            // `PATH` or `PATH#permissions` answers a file's permissions question.
            let named = |answers: &[String]| {
                answers.iter().any(|answer| {
                    answer == &decision.path
                        || answer == &format!("{}#{}", decision.path, kind.as_str())
                })
            };
            if named(&answers.allow) {
                review.allow.push(approval);
            } else if named(&answers.deny) {
                review.deny.push(approval);
            } else {
                unanswered.push(format!("{}#{}", decision.path, kind.as_str()));
            }
        }
    }
    if !unanswered.is_empty() {
        return Err(usage(format!(
            "answer every permission with --allow or --deny: {}",
            unanswered.join(", ")
        )));
    }
    Ok(session.send(Request::ResourceImport {
        path,
        review: Some(review),
    }))
}

fn install(session: &mut Session, args: InstallArgs) -> Outcome<Response> {
    let kind = args.kind.into();
    let target = protocol::install_target::TargetQuery {
        target_id: args.target,
        target_root: args.target_root,
        harness: args.harness,
        scope: args.scope.map(Into::into),
        project: args.project,
    };
    let Some(plan_out) = args.plan_out else {
        return Ok(session.send(Request::InstallApply {
            kind,
            selector: args.selector,
            target,
            if_match: args.if_match,
            dry_run: args.dry_run,
        }));
    };
    let plan_out = absolute(&plan_out)?;
    if !args.force_overwrite && std::fs::symlink_metadata(&plan_out).is_ok() {
        return Err(usage(format!(
            "{} already exists; pass --force-overwrite to replace it",
            plan_out.display()
        )));
    }
    let response = session.require(Request::InstallPlan {
        kind,
        selector: args.selector,
        target,
        if_match: args.if_match,
    })?;
    let document = response
        .data
        .as_ref()
        .and_then(|data| data.get("plan"))
        .ok_or_else(|| {
            Box::new(Response::failure(
                ErrorBody::new(
                    ErrorCode::Internal,
                    "the plan response carries no plan document",
                ),
                None,
            ))
        })?;
    write_plan(&plan_out, document, args.force_overwrite)
        .map_err(|error| usage(format!("could not write {}: {error}", plan_out.display())))?;
    Ok(response)
}

/// Writes `document` to a temporary sibling of `path`, then links it into place: a new file
/// only, unless `overwrite`, which atomically replaces whatever is at `path` (a symlink there is
/// replaced, not followed).
fn write_plan(path: &Path, document: &Value, overwrite: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    let directory = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "the path has no parent")
    })?;
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the path has no file name",
        )
    })?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temporary = directory.join(format!(
        ".{}.{}-{nonce}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let mut encoded = serde_json::to_vec_pretty(document).map_err(std::io::Error::other)?;
    encoded.push(b'\n');
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(&encoded)?;
        file.sync_all()?;
        drop(file);
        if overwrite {
            std::fs::rename(&temporary, path)
        } else {
            // Linking fails if anything appeared at `path` since the check: never clobbered.
            std::fs::hard_link(&temporary, path)
        }
    })();
    let _ = std::fs::remove_file(&temporary);
    written
}

fn uninstall(args: UninstallArgs) -> Request {
    Request::Uninstall {
        kind: args.kind.into(),
        selector: args.selector,
        artifact_id: args.artifact,
        if_match: args.if_match,
        dry_run: args.dry_run,
    }
}

fn prompt(session: &mut Session, action: PromptAction) -> Outcome<Response> {
    Ok(match action {
        PromptAction::List(ListArgs {
            query,
            offset,
            limit,
        }) => session.send(Request::PromptList {
            query,
            offset,
            limit,
        }),
        PromptAction::Get { id, .. } => session.send(Request::PromptGet { id }),
        PromptAction::Create { fields } => {
            let DocumentFields {
                name,
                description,
                format: content_format,
                file,
            } = fields;
            session.send(Request::PromptCreate {
                name: required_name(name)?,
                description: description.unwrap_or_default(),
                content: required_body(file.as_deref())?,
                content_format: format(content_format.as_deref())?.unwrap_or_default(),
            })
        }
        PromptAction::Update {
            id,
            fields,
            precondition,
        } => {
            let if_match = etag_for_change(
                session,
                &precondition,
                Request::PromptGet { id: id.clone() },
            )?;
            session.send(Request::PromptUpdate {
                id,
                if_match,
                name: fields.name,
                description: fields.description,
                content: optional_body(fields.file.as_deref())?,
                content_format: format(fields.format.as_deref())?,
            })
        }
        PromptAction::Delete { id, precondition } => {
            let if_match = etag_for_change(
                session,
                &precondition,
                Request::PromptGet { id: id.clone() },
            )?;
            session.send(Request::PromptDelete { id, if_match })
        }
    })
}

fn context(session: &mut Session, action: ContextAction) -> Outcome<Response> {
    Ok(match action {
        ContextAction::List(ListArgs {
            query,
            offset,
            limit,
        }) => session.send(Request::ContextList {
            query,
            offset,
            limit,
        }),
        ContextAction::Get { id, body: true } => session.send(Request::ContextRender { id }),
        ContextAction::Get { id, body: false } => session.send(Request::ContextGet { id }),
        ContextAction::Create {
            title,
            description,
            project,
        } => session.send(Request::ContextCreate {
            title,
            description,
            project,
        }),
        ContextAction::Update {
            id,
            title,
            description,
            project,
            precondition,
        } => {
            let if_match = etag_for_change(
                session,
                &precondition,
                Request::ContextGet { id: id.clone() },
            )?;
            session.send(Request::ContextUpdate {
                id,
                if_match,
                title,
                description,
                project,
            })
        }
        ContextAction::Delete { id, precondition } => {
            let if_match = etag_for_change(
                session,
                &precondition,
                Request::ContextGet { id: id.clone() },
            )?;
            session.send(Request::ContextDelete { id, if_match })
        }
        ContextAction::Doc { action } => context_document(session, action)?,
        ContextAction::Import {
            folder,
            title,
            project,
            reference,
        } => session.send(context_import(
            &folder,
            title,
            project.as_deref(),
            reference,
        )?),
        ContextAction::File { action } => session.send(match action {
            ContextFileAction::Add { collection, path } => Request::ContextFileAdd {
                collection_id: collection,
                path,
            },
            ContextFileAction::Remove { id } => Request::ContextFileRemove { id },
            ContextFileAction::Refresh { id } => Request::ContextFileRefresh { id },
        }),
    })
}

fn context_import(
    folder: &Path,
    title: Option<String>,
    project: Option<&str>,
    reference: bool,
) -> Outcome<Request> {
    let folder = canonical(folder)?;
    let import = engine::context_import::read_folder(&folder)
        .map_err(|error| usage(format!("could not read {}: {error}", folder.display())))?;
    if import.notes.is_empty() {
        return Err(usage(format!(
            "{} has no text files to import",
            folder.display()
        )));
    }
    let title = title.unwrap_or_else(|| {
        folder
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Imported context")
            .to_owned()
    });
    // The Library records a Project folder canonically, so a folder is sent the same way.
    let project_root = project
        .map(Path::new)
        .filter(|root| root.is_dir())
        .map(canonical)
        .transpose()?;
    let mut save = protocol::request::ContextSaveFields {
        title: Some(title),
        project: project_root
            .as_ref()
            .map(|root| root.display().to_string())
            .or_else(|| project.map(str::to_owned)),
        ..Default::default()
    };
    if reference {
        // File references are relative to the Project's root, which only a Project given as a
        // folder tells the CLI.
        let Some(root) = project_root else {
            return Err(usage(
                "--reference needs --project as the project folder, so file paths start at its root",
            ));
        };
        let prefix = engine::context_import::relative_inside(&root, &folder).ok_or_else(|| {
            usage(format!(
                "{} is not inside the project folder {}",
                folder.display(),
                root.display()
            ))
        })?;
        save.files = import
            .paths()
            .into_iter()
            .map(|path| {
                if prefix.is_empty() {
                    path
                } else {
                    format!("{prefix}/{path}")
                }
            })
            .collect();
    } else {
        save.notes = import.notes;
    }
    Ok(Request::ContextSave {
        save,
        if_match: None,
    })
}

fn canonical(path: &Path) -> Outcome<PathBuf> {
    path.canonicalize()
        .map_err(|error| usage(format!("could not resolve {}: {error}", path.display())))
}

fn context_document(session: &mut Session, action: ContextDocAction) -> Outcome<Response> {
    Ok(match action {
        ContextDocAction::List {
            collection,
            list:
                ListArgs {
                    query,
                    offset,
                    limit,
                },
        } => session.send(Request::ContextDocumentList {
            collection_id: collection,
            query,
            offset,
            limit,
        }),
        ContextDocAction::Get { id } => session.send(Request::ContextDocumentGet { id }),
        ContextDocAction::Create {
            collection,
            path,
            fields,
        } => session.send(Request::ContextDocumentCreate {
            collection_id: collection,
            relative_path: path,
            name: required_name(fields.name)?,
            description: fields.description.unwrap_or_default(),
            content_format: format(fields.format.as_deref())?.unwrap_or_default(),
            body: required_body(fields.file.as_deref())?,
        }),
        ContextDocAction::Update {
            id,
            path,
            fields,
            precondition,
        } => {
            let if_match = etag_for_change(
                session,
                &precondition,
                Request::ContextDocumentGet { id: id.clone() },
            )?;
            session.send(Request::ContextDocumentUpdate {
                id,
                if_match,
                relative_path: path,
                name: fields.name,
                description: fields.description,
                content_format: format(fields.format.as_deref())?,
                body: optional_body(fields.file.as_deref())?,
            })
        }
        ContextDocAction::Delete { id, precondition } => {
            let if_match = etag_for_change(
                session,
                &precondition,
                Request::ContextDocumentGet { id: id.clone() },
            )?;
            session.send(Request::ContextDocumentDelete { id, if_match })
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal<T: std::fmt::Debug>(outcome: Outcome<T>) -> (ErrorCode, String) {
        match outcome.map_err(|response| response.error) {
            Err(Some(error)) => (error.code, error.message),
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn a_body_file_that_cannot_be_read_is_a_usage_error_naming_it() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let missing = folder.path().join("missing.md");
        let binary = folder.path().join("binary.md");
        std::fs::write(&binary, [0xff, 0xfe])?;
        for (file, why) in [
            (missing.as_path(), "No such file or directory (os error 2)"),
            (folder.path(), "Is a directory (os error 21)"),
            (binary.as_path(), "stream did not contain valid UTF-8"),
        ] {
            let expected = (
                ErrorCode::Usage,
                format!("could not read {}: {why}", file.display()),
            );
            assert_eq!(refusal(optional_body(Some(file))), expected);
            assert_eq!(refusal(required_body(Some(file))), expected);
        }
        assert_eq!(optional_body(None), Ok(None));
        assert_eq!(
            refusal(required_body(None)),
            (
                ErrorCode::Usage,
                "create needs --file <path> or --file -".to_owned()
            )
        );
        Ok(())
    }

    #[test]
    fn a_content_format_is_its_wire_name_exactly() {
        for (name, expected) in [
            ("markdown", ContentFormat::Markdown),
            ("text", ContentFormat::PlainText),
            ("xml", ContentFormat::Xml),
        ] {
            assert_eq!(format(Some(name)), Ok(Some(expected)));
        }
        assert_eq!(format(None), Ok(None));
        for unknown in ["", "Markdown", "html"] {
            assert_eq!(
                refusal(format(Some(unknown))),
                (
                    ErrorCode::Usage,
                    format!("unknown content format {unknown:?}")
                )
            );
        }
    }
}
