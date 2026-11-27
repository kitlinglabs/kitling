//! Projects and their Resource memberships: the `projects` and `project_resources` tables.
//!
//! A Project's position is its catalogue order. It is assigned once, after every stored
//! Project, and never renumbered, so removing a Project leaves the others in place. Removing a
//! Project cascades to what this machine recorded about it (trust, reviewed files, delivery
//! choices in its Targets) and clears it from its Contexts.

use super::{LibraryStore, sqlite_error, sqlite_integer};
use crate::LibraryError;
use domain::library::Project;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use std::collections::HashMap;

impl LibraryStore {
    /// Every registered Project, in catalogue order.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Project rows cannot be read.
    pub fn projects(&self) -> Result<Vec<Project>, LibraryError> {
        read_projects(&self.connection)
    }

    /// The registered Project `id`, if any.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Project row cannot be read.
    pub fn project(&self, id: &str) -> Result<Option<Project>, LibraryError> {
        let project = self
            .connection
            .prepare_cached("SELECT id, name, path FROM projects WHERE id = ?1")
            .and_then(|mut statement| {
                statement
                    .query_row(params![id], project_from_row)
                    .optional()
            })
            .map_err(|source| sqlite_error("read Project", source))?;
        project
            .map(|mut project| {
                project.resource_ids = memberships(&self.connection, id)?;
                Ok(project)
            })
            .transpose()
    }
}

pub(super) fn read_projects(connection: &Connection) -> Result<Vec<Project>, LibraryError> {
    let mut projects = connection
        .prepare_cached("SELECT id, name, path FROM projects ORDER BY position")
        .and_then(|mut statement| {
            statement
                .query_map([], project_from_row)?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| sqlite_error("read Projects", source))?;
    let mut members = HashMap::<String, Vec<String>>::new();
    connection
        .prepare_cached(
            "SELECT project_id, resource_id FROM project_resources ORDER BY project_id, position",
        )
        .and_then(|mut statement| {
            for row in statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
                let (project_id, resource_id): (String, String) = row?;
                members.entry(project_id).or_default().push(resource_id);
            }
            Ok(())
        })
        .map_err(|source| sqlite_error("read Project memberships", source))?;
    for project in &mut projects {
        project.resource_ids = members.remove(&project.id).unwrap_or_default();
    }
    Ok(projects)
}

/// Writes `projects` by id: a new Project goes after every stored one, a changed one is updated
/// in place (never replaced, which would cascade), and memberships that differ are rewritten.
/// Projects absent from `projects` are left for [`delete_projects_except`], so rows that refer
/// to them can be written in between.
pub(super) fn upsert_projects(
    transaction: &Transaction<'_>,
    projects: &[Project],
) -> Result<(), LibraryError> {
    for project in projects {
        transaction
            .prepare_cached(
                "INSERT INTO projects (id, name, path, position)
                 VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(position) + 1, 0) FROM projects))
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, path = excluded.path
                 WHERE name IS NOT excluded.name OR path IS NOT excluded.path",
            )
            .and_then(|mut statement| {
                statement.execute(params![project.id, project.name, project.path])
            })
            .map_err(|source| sqlite_error("write Project", source))?;
        if memberships(transaction, &project.id)? == project.resource_ids {
            continue;
        }
        transaction
            .prepare_cached("DELETE FROM project_resources WHERE project_id = ?1")
            .and_then(|mut statement| statement.execute(params![project.id]))
            .map_err(|source| sqlite_error("clear Project memberships", source))?;
        for (position, resource_id) in project.resource_ids.iter().enumerate() {
            let position = sqlite_integer(position, "Project membership position")?;
            transaction
                .prepare_cached(
                    "INSERT INTO project_resources (project_id, resource_id, position)
                     VALUES (?1, ?2, ?3)",
                )
                .and_then(|mut statement| {
                    statement.execute(params![project.id, resource_id, position])
                })
                .map_err(|source| sqlite_error("write Project membership", source))?;
        }
    }
    Ok(())
}

/// Deletes every Project not in `projects`, with everything that cascades from it.
pub(super) fn delete_projects_except(
    transaction: &Transaction<'_>,
    projects: &[Project],
) -> Result<(), LibraryError> {
    let retained = serde_json::to_string(
        &projects
            .iter()
            .map(|project| project.id.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|source| {
        LibraryError::Invalid(format!("could not encode retained Project ids: {source}"))
    })?;
    transaction
        .prepare_cached("DELETE FROM projects WHERE id NOT IN (SELECT value FROM json_each(?1))")
        .and_then(|mut statement| statement.execute(params![retained]))
        .map_err(|source| sqlite_error("remove Projects", source))?;
    Ok(())
}

fn memberships(connection: &Connection, project_id: &str) -> Result<Vec<String>, LibraryError> {
    connection
        .prepare_cached(
            "SELECT resource_id FROM project_resources WHERE project_id = ?1 ORDER BY position",
        )
        .and_then(|mut statement| {
            statement
                .query_map(params![project_id], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| sqlite_error("read Project memberships", source))
}

fn project_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        path: row.get(2)?,
        resource_ids: Vec::new(),
    })
}
