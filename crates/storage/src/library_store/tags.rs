//! The Library's tags, read from each Resource's `tags_json` for the status: how many Resources
//! carry each tag, and how many carry none. Counts cover what the Library lists, so a global
//! instruction (shown above the list, not in it) counts in none of them.

use super::{
    GLOBAL_INSTRUCTION_SQL_RESOURCES, LibraryError, LibraryStore, SqliteResultExt as _, query_vec,
};
use engine::read_models::TagSummary;

impl LibraryStore {
    pub fn tag_summaries(&self) -> Result<(Vec<TagSummary>, usize), LibraryError> {
        let listed =
            format!("(resources.kind != 'instruction' OR NOT {GLOBAL_INSTRUCTION_SQL_RESOURCES})");
        let tags = query_vec(
            &self.connection,
            &format!(
                "SELECT tag.value, COUNT(DISTINCT resources.id)
                 FROM resources, json_each(resources.tags_json) AS tag
                 WHERE {listed}
                 GROUP BY tag.value
                 ORDER BY tag.value"
            ),
            [],
            "count tags",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )?
        .into_iter()
        .map(|(name, count)| {
            Ok(TagSummary {
                name,
                resource_count: super::usize_from_i64(count, "tag count")?,
            })
        })
        .collect::<Result<Vec<_>, LibraryError>>()?;

        let untagged = self
            .connection
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM resources
                     WHERE json_array_length(resources.tags_json) = 0 AND {listed}"
                ),
                [],
                |row| row.get::<_, i64>(0),
            )
            .context("count untagged resources")?;
        Ok((tags, super::usize_from_i64(untagged, "untagged count")?))
    }
}
