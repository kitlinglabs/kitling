//! Which Harness target an install addresses: a reviewed target id and root, or a query the
//! host resolves against the Resource's targets (the same targets the app shows).

use crate::response::{ErrorBody, ErrorCode};
use domain::{
    harness::HarnessId, installation::HarnessTarget, library::Project, resource::ResourceKind,
    resource::Scope,
};
use std::fmt::Write as _;

/// An install's target: explicit fields win; the rest narrow discovery.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TargetQuery {
    /// The target id, when known.
    pub target_id: Option<String>,
    /// The reviewed install root; overrides the discovered target's root.
    pub target_root: Option<String>,
    pub harness: Option<HarnessId>,
    pub scope: Option<Scope>,
    /// A Project name or id; implies project scope.
    pub project: Option<String>,
}

impl TargetQuery {
    /// Checks the query can name a target at all.
    ///
    /// # Errors
    ///
    /// Returns `usage` when neither a target id nor a Harness is given.
    pub fn validate(&self) -> Result<(), ErrorBody> {
        if self.target_id.is_none() && self.harness.is_none() {
            return Err(ErrorBody::new(
                ErrorCode::Usage,
                "install needs --harness <id> (or --target <id> --target-root <dir>)",
            ));
        }
        Ok(())
    }

    /// The target id and root when both were given, so no discovery is needed.
    #[must_use]
    pub fn reviewed(&self) -> Option<(String, String)> {
        self.target_id.clone().zip(self.target_root.clone())
    }

    /// The reviewed target, which the host fills in by discovery before planning.
    ///
    /// # Errors
    ///
    /// Returns `internal` when discovery has not run.
    pub fn resolved(&self) -> Result<(String, String), ErrorBody> {
        self.reviewed().ok_or_else(|| {
            ErrorBody::new(
                ErrorCode::Internal,
                "the install target must be resolved before planning",
            )
        })
    }

    /// Picks the single available target for `kind` matching this query.
    ///
    /// # Errors
    ///
    /// Returns `not_found` when nothing matches and `ambiguous` (listing the candidates) when
    /// several do.
    pub fn select(
        &self,
        kind: ResourceKind,
        targets: &[HarnessTarget],
        projects: &[Project],
    ) -> Result<(String, String), ErrorBody> {
        let project_id = match &self.project {
            Some(wanted) => Some(
                projects
                    .iter()
                    .find(|project| project.id == *wanted || project.name == *wanted)
                    .map(|project| project.id.as_str())
                    .ok_or_else(|| {
                        ErrorBody::new(ErrorCode::NotFound, format!("no Project named {wanted:?}"))
                    })?,
            ),
            None => None,
        };
        let scope = self
            .scope
            .or_else(|| project_id.is_some().then_some(Scope::Project));
        let candidates: Vec<&HarnessTarget> = targets
            .iter()
            .filter(|target| target.available && target.supports_kind(kind))
            .filter(|target| {
                self.target_id
                    .as_ref()
                    .is_none_or(|id| target.id.as_str() == id)
            })
            .filter(|target| self.harness.is_none_or(|harness| target.harness == harness))
            .filter(|target| scope.is_none_or(|scope| target.scope == scope))
            .filter(|target| project_id.is_none_or(|id| target.project_id.as_deref() == Some(id)))
            .collect();
        match candidates.as_slice() {
            [target] => Ok((
                target.id.to_string(),
                self.target_root
                    .clone()
                    .unwrap_or_else(|| target.install_root(kind).to_string_lossy().into_owned()),
            )),
            [] => Err(ErrorBody::new(
                ErrorCode::NotFound,
                "no available Harness target matches; check `kitling status` and the Harness setup",
            )),
            several => {
                let mut message = String::from(
                    "several targets match; narrow with --scope or --project, or pass --target:",
                );
                for target in several {
                    let _ = write!(
                        message,
                        "\n  {}  ({}, {})",
                        target.id,
                        target.scope.wire_value(),
                        target.install_root(kind).display()
                    );
                }
                Err(ErrorBody::new(ErrorCode::Ambiguous, message))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TargetQuery;
    use crate::response::ErrorCode;
    use domain::{
        harness::HarnessId, installation::HarnessTarget, library::Project, resource::ResourceKind,
        resource::Scope,
    };

    fn target(id: &str, harness: HarnessId, project: Option<&str>) -> HarnessTarget {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "harness": harness,
            "scope": if project.is_some() { "project" } else { "user" },
            "label": id,
            "rootPath": format!("/roots/{id}"),
            "projectId": project,
            "available": true,
        }))
        .unwrap_or_else(|error| panic!("target fixture: {error}"))
    }

    fn fixture() -> (Vec<HarnessTarget>, Vec<Project>) {
        (
            vec![
                target("claude-code:user", HarnessId::ClaudeCode, None),
                target(
                    "claude-code:project:app",
                    HarnessId::ClaudeCode,
                    Some("app"),
                ),
                target("codex:user", HarnessId::Codex, None),
            ],
            vec![Project {
                id: "app".to_owned(),
                name: "App".to_owned(),
                path: "/work/app".to_owned(),
                resource_ids: Vec::new(),
            }],
        )
    }

    #[test]
    fn a_harness_and_scope_select_one_target_and_its_root() {
        let (targets, projects) = fixture();
        let query = TargetQuery {
            harness: Some(HarnessId::ClaudeCode),
            scope: Some(Scope::User),
            ..TargetQuery::default()
        };
        assert_eq!(
            query.select(ResourceKind::Skill, &targets, &projects),
            Ok((
                "claude-code:user".to_owned(),
                "/roots/claude-code:user".to_owned()
            ))
        );
        let by_project = TargetQuery {
            harness: Some(HarnessId::ClaudeCode),
            project: Some("App".to_owned()),
            target_root: Some("/override".to_owned()),
            ..TargetQuery::default()
        };
        assert_eq!(
            by_project.select(ResourceKind::Skill, &targets, &projects),
            Ok(("claude-code:project:app".to_owned(), "/override".to_owned()))
        );
    }

    #[test]
    fn ambiguity_lists_candidates_and_absence_is_not_found() {
        let (targets, projects) = fixture();
        let ambiguous = TargetQuery {
            harness: Some(HarnessId::ClaudeCode),
            ..TargetQuery::default()
        }
        .select(ResourceKind::Skill, &targets, &projects)
        .err()
        .unwrap_or_else(|| panic!("two Claude Code targets match"));
        assert_eq!(ambiguous.code, ErrorCode::Ambiguous);
        assert!(ambiguous.message.contains("claude-code:user"));
        assert!(ambiguous.message.contains("claude-code:project:app"));

        let missing = TargetQuery {
            harness: Some(HarnessId::Cursor),
            ..TargetQuery::default()
        }
        .select(ResourceKind::Skill, &targets, &projects)
        .err()
        .map(|error| error.code);
        assert_eq!(missing, Some(ErrorCode::NotFound));
        assert_eq!(
            TargetQuery::default()
                .validate()
                .map_err(|error| error.code),
            Err(ErrorCode::Usage)
        );
    }
}
