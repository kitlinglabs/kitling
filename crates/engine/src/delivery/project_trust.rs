//! Project trust: whether a Project's harness files may be delivered to other harnesses, and
//! the summary the user reviews before trusting a Project.
//!
//! A Resource adopted from a Project's harness folders is *withheld* from automatic delivery
//! while that Project is untrusted, or while the Resource has a script the user did not review
//! when trusting it. Withholding never deletes or rewrites anything: the native files stay where
//! they are and adoption is unchanged. Trust records are machine-local data
//! ([`domain::library::ProjectTrust`]); which files are scripts is decided by the harness trust
//! flags and handed in by storage; this module only decides.

use crate::install_preview::PermissionsAsk;
use crate::operation::Actor;
use domain::{
    harness::HarnessId,
    library::{Project, ProjectTrust, ReviewedFile, ReviewedResource},
    resource::{Resource, ResourceKind, Scope, SourceStatus},
};
use std::collections::BTreeSet;
use std::path::Path;

/// The Projects whose harness folders a Resource was adopted from, missing sources included.
///
/// A Project-only Resource never becomes deliverable because its files disappeared. A
/// Project-scoped source with no Project identity is reported as the empty id, which no trust
/// record matches, so it fails closed.
#[must_use]
pub fn source_project_ids(resource: &Resource) -> BTreeSet<&str> {
    resource
        .sources
        .iter()
        .filter(|source| source.scope == Scope::Project)
        .map(|source| source.project_id.as_deref().unwrap_or_default())
        .collect()
}

/// The one rule: a Project withholds a Resource whose scripts could not be read (`None`), or
/// that it never trusted, or that has a script the trust grant did not review.
fn project_withholds(scripts: Option<&[ReviewedFile]>, trust: Option<&ProjectTrust>) -> bool {
    match (scripts, trust) {
        (Some(scripts), Some(trust)) => scripts.iter().any(|script| !trust.reviewed(script)),
        _ => true,
    }
}

/// The Projects among `resource`'s sources that withhold it.
///
/// `trusts` holds this machine's trust records; a Project with no record is untrusted and
/// withholds without looking at any file. For a trusted Project, `scripts` returns the
/// Resource's scripts among the files that trust did not review, or `None` when such a file
/// cannot be read. Reviewed files are never examined, so unchanged Resources cost no reads.
pub fn withholding_projects<'a>(
    resource: &'a Resource,
    trusts: &[ProjectTrust],
    mut scripts: impl FnMut(&ProjectTrust) -> Option<Vec<ReviewedFile>>,
) -> Vec<&'a str> {
    source_project_ids(resource)
        .into_iter()
        .filter(|project_id| {
            let trust = trusts.iter().find(|trust| trust.project_id == *project_id);
            project_withholds(trust.and_then(&mut scripts).as_deref(), trust)
        })
        .collect()
}

#[cfg(test)]
fn withholds_delivery(
    resource: &Resource,
    scripts: Option<&[ReviewedFile]>,
    trusts: &[ProjectTrust],
) -> bool {
    !withholding_projects(resource, trusts, |_| scripts.map(<[ReviewedFile]>::to_vec)).is_empty()
}

/// Whether `actor` may plan or apply an install of a Resource.
///
/// A Resource withheld by a Project reaches a harness only by the user's hand in the app, never
/// through the command line or an agent, whatever the agent write setting.
#[must_use]
pub fn may_install(withheld: bool, actor: &Actor) -> bool {
    !withheld || actor == &Actor::app()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectPermission {
    pub resource_slug: String,
    pub path: String,
    pub ask: PermissionsAsk,
}

#[derive(Clone, Debug)]
pub struct ProjectResourceReview {
    pub resource: Resource,
    pub scripts: Option<Vec<ReviewedFile>>,
    pub script_labels: Vec<String>,
    pub capability_fields: usize,
    pub permissions: Vec<ProjectPermission>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjectTrustSummary {
    pub project_id: String,
    pub project_name: String,
    pub trusted: bool,
    pub needs_trust: bool,
    pub skills: usize,
    pub agents: usize,
    pub commands: usize,
    pub instructions: usize,
    pub resources: Vec<ReviewedResource>,
    pub scripts: Vec<ReviewedFile>,
    pub script_labels: Vec<String>,
    /// Scripts not reviewed at the last trust; every one when the Project was never trusted.
    pub new_scripts: usize,
    pub capability_fields: usize,
    pub permissions: Vec<ProjectPermission>,
    /// Project-relative folders where these resources were found (for example `.claude/skills`).
    pub source_folders: Vec<String>,
    /// Active non-originating harnesses that will receive these files once synced.
    pub target_harnesses: Vec<HarnessId>,
    /// Distinct project-relative folders Kitling will write into (for example `.agents/skills`).
    pub target_folders: Vec<String>,
    /// Whether another active harness already reads one of `source_folders` natively.
    pub covered_by_source: bool,
    pub unreadable: usize,
}

impl ProjectTrustSummary {
    #[must_use]
    pub fn build(
        project: &Project,
        trust: Option<&ProjectTrust>,
        reviews: &[ProjectResourceReview],
    ) -> Self {
        let mut summary = Self {
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            trusted: trust.is_some(),
            ..Self::default()
        };
        let mut scripts = Vec::new();
        let mut source_folders = BTreeSet::new();
        let project_root = Path::new(&project.path);
        for review in reviews
            .iter()
            .filter(|review| source_project_ids(&review.resource).contains(project.id.as_str()))
        {
            summary.needs_trust |= project_withholds(review.scripts.as_deref(), trust);
            match review.resource.kind {
                ResourceKind::Skill => summary.skills += 1,
                ResourceKind::Agent => summary.agents += 1,
                ResourceKind::Command => summary.commands += 1,
                ResourceKind::Instruction => summary.instructions += 1,
            }
            summary.capability_fields += review.capability_fields;
            summary
                .permissions
                .extend(review.permissions.iter().cloned());
            for source in &review.resource.sources {
                if source.scope == Scope::Project
                    && source.project_id.as_deref() == Some(project.id.as_str())
                    && source.status != SourceStatus::Missing
                    && let Some(folder) =
                        project_relative_folder(project_root, &source.logical_path)
                {
                    source_folders.insert(folder);
                }
            }
            summary.resources.push(ReviewedResource {
                resource_id: review.resource.id.to_string(),
                bundle_digest: review.resource.bundle_digest.to_string(),
            });
            let Some(resource_scripts) = &review.scripts else {
                summary.unreadable += 1;
                continue;
            };
            for (script, label) in resource_scripts.iter().zip(&review.script_labels) {
                if project_withholds(Some(std::slice::from_ref(script)), trust) {
                    summary.new_scripts += 1;
                }
                scripts.push((script.clone(), label.clone()));
            }
        }
        scripts.sort();
        (summary.scripts, summary.script_labels) = scripts.into_iter().unzip();
        summary.permissions.sort_by(|left, right| {
            (&left.resource_slug, &left.path).cmp(&(&right.resource_slug, &right.path))
        });
        summary.source_folders = source_folders.into_iter().collect();
        summary.resources.sort();
        summary
    }

    #[must_use]
    pub const fn resource_count(&self) -> usize {
        self.skills + self.agents + self.commands + self.instructions
    }

    /// Whether the Project's reviewed resources have no scripts, capability fields, or unreadable
    /// files, so adding the Project in the app can sync them without pausing for review.
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.unreadable == 0
            && self.scripts.is_empty()
            && self.capability_fields == 0
            && self.permissions.is_empty()
    }
}

fn project_relative_folder(project_root: &Path, logical_path: &str) -> Option<String> {
    let relative = Path::new(logical_path).strip_prefix(project_root).ok()?;
    let parent = relative.parent()?;
    let folder = parent.to_string_lossy();
    (!folder.is_empty()).then(|| folder.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::resource::{NativeSourceRef, ResourceFile, SourceStatus};

    fn file(path: &str) -> ResourceFile {
        ResourceFile {
            relative_path: path.into(),
            digest: "entry".into(),
            size: 1,
            media_type: "text/plain".into(),
            executable: false,
        }
    }

    fn script(path: &str, digest: &str) -> ReviewedFile {
        ReviewedFile {
            resource_id: "resource".into(),
            path: path.into(),
            digest: digest.into(),
            executable: true,
        }
    }

    fn project_resource(project_id: Option<&str>, status: SourceStatus) -> Resource {
        let source = NativeSourceRef {
            id: "source".into(),
            harness: domain::harness::HarnessId::ClaudeCode,
            scope: if project_id.is_some() {
                Scope::Project
            } else {
                Scope::User
            },
            project_id: project_id.map(str::to_owned),
            logical_path: "/project/.claude/skills/deploy".into(),
            real_path: "/project/.claude/skills/deploy".into(),
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: "digest".into(),
            delivered_bundle_digest: None,
            status,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        };
        Resource::try_from_fields(domain::resource::ResourceFields {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            instruction: None,
            id: crate::test_support::test_id("resource"),
            name: "Deploy".into(),
            slug: crate::test_support::test_id("deploy"),
            description: "Deploy".into(),
            kind: ResourceKind::Skill,
            version: "1".into(),
            author: "Kitling".into(),
            tags: Vec::new(),
            created_at: "2026-08-03T00:00:00.000Z".into(),
            updated_at: "2026-08-03T00:00:00.000Z".into(),
            origin: domain::resource::ResourceOrigin::AdoptedFromHarness,
            format: domain::resource::RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".into(),
            entrypoint_content: "# Deploy\n".into(),
            bundle_digest: crate::test_support::test_id("digest"),
            files: vec![file("SKILL.md")],
            sources: vec![source],
        })
        .unwrap_or_else(|error| panic!("test Resource is valid: {error}"))
    }

    fn project() -> Project {
        Project {
            id: "project".into(),
            name: "comfy-app".into(),
            path: "/project".into(),
            resource_ids: Vec::new(),
        }
    }

    fn trust(files: Vec<ReviewedFile>) -> ProjectTrust {
        ProjectTrust {
            project_id: "project".into(),
            files: files.into_iter().collect(),
        }
    }

    fn review(resource: Resource, scripts: Option<Vec<ReviewedFile>>) -> ProjectResourceReview {
        let script_labels = scripts
            .iter()
            .flatten()
            .map(|script| script.path.clone())
            .collect();
        ProjectResourceReview {
            resource,
            scripts,
            script_labels,
            capability_fields: 0,
            permissions: Vec::new(),
        }
    }

    #[test]
    fn only_a_trusted_projects_reviewed_scripts_are_delivered() {
        use SourceStatus::{InSync, Missing};
        let trusted = || vec![trust(Vec::new())];
        let was_not_executable = ReviewedFile {
            executable: false,
            ..script("SKILL.md", "a")
        };
        let executable = vec![script("SKILL.md", "a")];
        for (case, project, status, scripts, trust, withheld) in [
            (
                "untrusted",
                Some("project"),
                InSync,
                Some(vec![]),
                vec![],
                true,
            ),
            (
                "trusted",
                Some("project"),
                InSync,
                Some(vec![]),
                trusted(),
                false,
            ),
            ("a user's own", None, InSync, Some(vec![]), vec![], false),
            (
                "an unknown project",
                Some(""),
                InSync,
                Some(vec![]),
                trusted(),
                true,
            ),
            (
                "untrusted, source gone",
                Some("project"),
                Missing,
                Some(vec![]),
                vec![],
                true,
            ),
            (
                "unreadable scripts",
                Some("project"),
                InSync,
                None,
                trusted(),
                true,
            ),
            (
                "the same bytes made executable",
                Some("project"),
                InSync,
                Some(executable),
                vec![trust(vec![was_not_executable])],
                true,
            ),
        ] {
            assert_eq!(
                withholds_delivery(
                    &project_resource(project, status),
                    scripts.as_deref(),
                    &trust
                ),
                withheld,
                "{case}"
            );
        }
    }

    #[test]
    fn a_script_gained_or_changed_after_trust_withholds_until_trusted_again() {
        let resource = project_resource(Some("project"), SourceStatus::InSync);
        let scripts = vec![script("run.sh", "b")];
        let summary = ProjectTrustSummary::build(
            &project(),
            None,
            &[review(resource.clone(), Some(scripts.clone()))],
        );
        assert!(summary.needs_trust);
        assert_eq!(summary.new_scripts, 1);
        let trusted = trust(summary.scripts);
        assert!(!withholds_delivery(
            &resource,
            Some(&scripts),
            std::slice::from_ref(&trusted)
        ));
        let changed = vec![script("run.sh", "changed"), script("new.sh", "c")];
        assert!(withholds_delivery(
            &resource,
            Some(&changed),
            std::slice::from_ref(&trusted)
        ));
        let again = ProjectTrustSummary::build(
            &project(),
            Some(&trusted),
            &[review(resource.clone(), Some(changed))],
        );
        assert!(again.needs_trust);
        assert_eq!(again.new_scripts, 2);
        assert_eq!(
            again.resources,
            vec![ReviewedResource {
                resource_id: "resource".into(),
                bundle_digest: resource.bundle_digest.to_string(),
            }]
        );
    }

    #[test]
    fn summary_needs_trust_follows_the_one_rule() {
        let resource = project_resource(Some("project"), SourceStatus::InSync);
        let unreadable = ProjectTrustSummary::build(
            &project(),
            Some(&trust(Vec::new())),
            &[review(resource.clone(), None)],
        );
        assert_eq!(unreadable.unreadable, 1);
        assert!(unreadable.needs_trust);
        assert_eq!(
            unreadable.needs_trust,
            withholds_delivery(&resource, None, &[trust(Vec::new())])
        );
        let empty = ProjectTrustSummary::build(&project(), None, &[]);
        assert!(!empty.needs_trust);
        assert!(empty.is_clean());
        assert!(!unreadable.is_clean());
    }
}
