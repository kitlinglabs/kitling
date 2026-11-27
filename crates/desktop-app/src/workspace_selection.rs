use domain::library::Project;

/// The single workspace lens used by the Library sidebar and resource inspector.
///
/// A global selection is deliberately distinct from a project selection. This keeps operational
/// harness locations honest: a project-scoped view must not silently fall back to a global target.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum WorkspaceSelection {
    #[default]
    GlobalVault,
    Project(String),
}

impl WorkspaceSelection {
    #[must_use]
    pub fn project_id(&self) -> Option<&str> {
        match self {
            Self::GlobalVault => None,
            Self::Project(project_id) => Some(project_id),
        }
    }

    #[must_use]
    pub fn label(&self, projects: &[Project]) -> String {
        match self {
            Self::GlobalVault => "Across projects".to_owned(),
            Self::Project(project_id) => projects
                .iter()
                .find(|project| project.id == *project_id)
                .map_or_else(|| project_id.clone(), |project| project.name.clone()),
        }
    }

    #[must_use]
    pub fn normalized_for_projects(self, projects: &[Project]) -> Self {
        if let Self::Project(project_id) = self
            && projects.iter().any(|project| project.id == project_id)
        {
            return Self::Project(project_id);
        }
        Self::GlobalVault
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn global_selection_uses_scope_copy() {
        assert_eq!(
            WorkspaceSelection::GlobalVault.label(&[]),
            "Across projects"
        );
    }
}
