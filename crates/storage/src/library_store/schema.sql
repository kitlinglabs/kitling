-- Database schema of a Kitling Library (`workspace.db`) at `DATABASE_SCHEMA_VERSION`. Frozen
-- since version 31: never change it in place. Every change bumps the version and adds a step to
-- `MIGRATIONS` in `migrations.rs`.

CREATE TABLE workspace_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE resources (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    kind TEXT NOT NULL
        CHECK (kind IN ('skill', 'agent', 'command', 'instruction')),
    tags_json TEXT NOT NULL CHECK (json_valid(tags_json)),
    file_count INTEGER NOT NULL CHECK (file_count >= 0),
    source_count INTEGER NOT NULL CHECK (source_count >= 0),
    payload_json TEXT CHECK (
        payload_json IS NULL OR (
            length(CAST(payload_json AS BLOB)) <= 1048576
            AND json_valid(payload_json)
        )
    ),
    display_order INTEGER NOT NULL DEFAULT 0,
    instruction_placement TEXT
        GENERATED ALWAYS AS (json_extract(payload_json, '$.instruction.placement')) VIRTUAL,
    -- `payload_json`'s slug, kept by the `resources_slug_*` triggers: a Library page lists it
    -- without parsing every row's payload.
    slug TEXT
) STRICT;

CREATE INDEX resources_name_idx
    ON resources (name COLLATE NOCASE, id);

CREATE TRIGGER resources_slug_insert
    AFTER INSERT ON resources
    BEGIN
        UPDATE resources SET slug = json_extract(NEW.payload_json, '$.slug') WHERE id = NEW.id;
END;

CREATE TRIGGER resources_slug_update
    AFTER UPDATE OF payload_json ON resources
    WHEN OLD.payload_json IS NOT NEW.payload_json
    BEGIN
        UPDATE resources SET slug = json_extract(NEW.payload_json, '$.slug') WHERE id = NEW.id;
END;

CREATE TABLE context_collections (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL CHECK (length(CAST(title AS BLOB)) BETWEEN 1 AND 512),
    description TEXT NOT NULL CHECK (length(CAST(description AS BLOB)) <= 4096),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    slug TEXT NOT NULL,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL
) STRICT;

CREATE INDEX context_collections_project_idx ON context_collections (project_id);

CREATE TABLE context_documents (
    id TEXT PRIMARY KEY NOT NULL,
    collection_id TEXT NOT NULL,
    relative_path TEXT NOT NULL CHECK (length(CAST(relative_path AS BLOB)) BETWEEN 1 AND 4096),
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 512),
    description TEXT NOT NULL CHECK (length(CAST(description AS BLOB)) <= 4096),
    content_format TEXT NOT NULL,
    body TEXT NOT NULL CHECK (length(CAST(body AS BLOB)) BETWEEN 1 AND 1800000),
    digest TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    token_count INTEGER NOT NULL DEFAULT 0,
    UNIQUE (collection_id, relative_path),
    FOREIGN KEY (collection_id) REFERENCES context_collections(id) ON DELETE CASCADE
) STRICT;

CREATE INDEX context_documents_collection_idx
    ON context_documents (collection_id, relative_path, id);

CREATE TABLE prompts (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 512),
    slug TEXT NOT NULL UNIQUE CHECK (length(CAST(slug AS BLOB)) BETWEEN 1 AND 256),
    description TEXT NOT NULL CHECK (length(CAST(description AS BLOB)) <= 4096),
    content_format TEXT NOT NULL,
    content TEXT NOT NULL CHECK (length(CAST(content AS BLOB)) BETWEEN 1 AND 1800000),
    digest TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;

CREATE TABLE resource_revisions (
    revision_id TEXT PRIMARY KEY NOT NULL,
    resource_id TEXT NOT NULL,
    bundle_digest TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    publication_order INTEGER NOT NULL CHECK (publication_order >= 0),
    content_available INTEGER NOT NULL DEFAULT 0,
    origin_json TEXT CHECK (
        origin_json IS NULL OR (
            length(CAST(origin_json AS BLOB)) <= 8192
            AND json_valid(origin_json)
        )
    ),
    UNIQUE (revision_id, resource_id),
    UNIQUE (resource_id, publication_order),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT;

CREATE INDEX resource_revisions_resource_order_idx
    ON resource_revisions (resource_id, publication_order DESC, revision_id DESC);

CREATE TABLE revision_parents (
    child_revision_id TEXT NOT NULL,
    parent_revision_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal IN (0, 1)),
    PRIMARY KEY (child_revision_id, ordinal),
    UNIQUE (child_revision_id, parent_revision_id),
    CHECK (child_revision_id <> parent_revision_id),
    FOREIGN KEY (child_revision_id) REFERENCES resource_revisions(revision_id)
        ON DELETE CASCADE,
    FOREIGN KEY (parent_revision_id) REFERENCES resource_revisions(revision_id)
        ON DELETE CASCADE
) STRICT;

CREATE INDEX revision_parents_parent_idx
    ON revision_parents (parent_revision_id, child_revision_id);

CREATE TABLE resource_heads (
    resource_id TEXT PRIMARY KEY NOT NULL,
    revision_id TEXT NOT NULL UNIQUE,
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE,
    FOREIGN KEY (revision_id, resource_id)
        REFERENCES resource_revisions(revision_id, resource_id)
) STRICT, WITHOUT ROWID;

-- An agent's attempt (docs/mcp-agent-ux-plan.md, 5.1): a revision whose parent was the head
-- when it was saved but that the head does not point to, so it is never delivered. The status
-- lives outside the immutable revision; publishing an attempt deletes its row, and an attempt
-- that is never published is deleted with its row (sibling attempts at publish, retention after
-- seven days).
CREATE TABLE unpublished_revisions (
    revision_id TEXT PRIMARY KEY NOT NULL,
    resource_id TEXT NOT NULL,
    actor TEXT NOT NULL CHECK (length(CAST(actor AS BLOB)) BETWEEN 1 AND 256),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE,
    FOREIGN KEY (revision_id, resource_id)
        REFERENCES resource_revisions(revision_id, resource_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX unpublished_revisions_resource_idx
    ON unpublished_revisions (resource_id, created_at_ms);

-- The head is always a published revision: an attempt's row goes before the head moves to it.
CREATE TRIGGER resource_heads_published_insert
    BEFORE INSERT ON resource_heads
    WHEN EXISTS (SELECT 1 FROM unpublished_revisions WHERE revision_id = NEW.revision_id)
    BEGIN SELECT RAISE(ABORT, 'an unpublished revision cannot be the head'); END;

CREATE TRIGGER resource_heads_published_update
    BEFORE UPDATE ON resource_heads
    WHEN EXISTS (SELECT 1 FROM unpublished_revisions WHERE revision_id = NEW.revision_id)
    BEGIN SELECT RAISE(ABORT, 'an unpublished revision cannot be the head'); END;

-- A harness copy Kitling saved before writing its own version over it: an ordinary immutable
-- revision whose parent was the head when it was saved, never the head, never pruned.
CREATE TABLE saved_copy_revisions (
    revision_id TEXT PRIMARY KEY NOT NULL,
    resource_id TEXT NOT NULL,
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE,
    FOREIGN KEY (revision_id, resource_id)
        REFERENCES resource_revisions(revision_id, resource_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX saved_copy_revisions_resource_idx
    ON saved_copy_revisions (resource_id, created_at_ms);

-- A saved copy is never the head: restoring one appends a new head revision with its content.
CREATE TRIGGER resource_heads_saved_copy_insert
    BEFORE INSERT ON resource_heads
    WHEN EXISTS (SELECT 1 FROM saved_copy_revisions WHERE revision_id = NEW.revision_id)
    BEGIN SELECT RAISE(ABORT, 'a saved copy revision cannot be the head'); END;

CREATE TRIGGER resource_heads_saved_copy_update
    BEFORE UPDATE ON resource_heads
    WHEN EXISTS (SELECT 1 FROM saved_copy_revisions WHERE revision_id = NEW.revision_id)
    BEGIN SELECT RAISE(ABORT, 'a saved copy revision cannot be the head'); END;

CREATE TABLE resource_drafts (
    draft_id TEXT PRIMARY KEY NOT NULL
        CHECK (length(CAST(draft_id AS BLOB)) BETWEEN 1 AND 128),
    resource_id TEXT NOT NULL,
    base_revision_id TEXT,
    base_bundle_digest TEXT NOT NULL
        CHECK (length(CAST(base_bundle_digest AS BLOB)) BETWEEN 1 AND 512),
    kind TEXT NOT NULL
        CHECK (kind IN ('skill', 'agent', 'command', 'instruction')),
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) <= 512),
    description TEXT NOT NULL
        CHECK (length(CAST(description AS BLOB)) <= 32768),
    tags_json TEXT NOT NULL
        CHECK (length(CAST(tags_json AS BLOB)) <= 65536),
    content TEXT NOT NULL
        CHECK (length(CAST(content AS BLOB)) <= 10485760),
    generation INTEGER NOT NULL CHECK (generation >= 0),
    updated_at TEXT NOT NULL
        CHECK (length(CAST(updated_at AS BLOB)) BETWEEN 1 AND 128),
    invocation_policy_json TEXT CHECK (
        invocation_policy_json IS NULL OR (
            length(CAST(invocation_policy_json AS BLOB)) <= 1024
            AND json_valid(invocation_policy_json)
        )
    ),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE,
    FOREIGN KEY (base_revision_id) REFERENCES resource_revisions(revision_id)
        ON DELETE SET NULL
) STRICT;

CREATE INDEX resource_drafts_recovery_idx
    ON resource_drafts (resource_id, updated_at DESC, generation DESC, draft_id DESC);

CREATE INDEX resource_drafts_base_revision_idx ON resource_drafts (base_revision_id);

CREATE TRIGGER resource_revisions_immutable_update
    BEFORE UPDATE ON resource_revisions
    BEGIN SELECT RAISE(ABORT, 'resource revisions are immutable'); END;

-- History is append-only while its Resource exists; deleting the Resource cascades it away.
-- Only an unpublished attempt may go on its own.
CREATE TRIGGER resource_revisions_immutable_delete
    BEFORE DELETE ON resource_revisions
    WHEN EXISTS (SELECT 1 FROM resources WHERE id = OLD.resource_id)
     AND NOT EXISTS (SELECT 1 FROM unpublished_revisions WHERE revision_id = OLD.revision_id)
    BEGIN SELECT RAISE(ABORT, 'resource revisions are append-only'); END;

CREATE TRIGGER revision_parents_immutable_update
    BEFORE UPDATE ON revision_parents
    BEGIN SELECT RAISE(ABORT, 'revision parents are immutable'); END;

-- A parent edge goes only with one of its revisions, which goes only with its Resource.
CREATE TRIGGER revision_parents_immutable_delete
    BEFORE DELETE ON revision_parents
    WHEN EXISTS (SELECT 1 FROM resource_revisions WHERE revision_id = OLD.child_revision_id)
     AND EXISTS (SELECT 1 FROM resource_revisions WHERE revision_id = OLD.parent_revision_id)
    BEGIN SELECT RAISE(ABORT, 'revision parents are append-only'); END;

CREATE TABLE resource_activity_events (
    event_key TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(event_key AS BLOB)) BETWEEN 1 AND 512),
    resource_id TEXT NOT NULL,
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    source_id TEXT NOT NULL CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 128),
    scope TEXT CHECK (scope IS NULL OR length(CAST(scope AS BLOB)) BETWEEN 1 AND 512),
    observed_at_ms INTEGER NOT NULL,
    bundle_digest TEXT CHECK (bundle_digest IS NULL OR length(CAST(bundle_digest AS BLOB)) BETWEEN 1 AND 512),
    confidence TEXT NOT NULL CHECK (length(CAST(confidence AS BLOB)) BETWEEN 1 AND 512),
    detection_method TEXT NOT NULL CHECK (length(CAST(detection_method AS BLOB)) BETWEEN 1 AND 512),
    instruction_tokens INTEGER CHECK (instruction_tokens IS NULL OR instruction_tokens >= 0),
    tokenizer_profile TEXT CHECK (tokenizer_profile IS NULL OR length(CAST(tokenizer_profile AS BLOB)) BETWEEN 1 AND 512),
    adapter_contract_version INTEGER CHECK (adapter_contract_version IS NULL OR adapter_contract_version >= 0),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT;

CREATE INDEX activity_resource_harness_time_idx
    ON resource_activity_events (resource_id, harness, observed_at_ms);

CREATE INDEX activity_time_resource_idx
    ON resource_activity_events (observed_at_ms, resource_id);

CREATE TABLE resource_token_footprints (
    resource_id TEXT NOT NULL,
    bundle_digest TEXT NOT NULL CHECK (length(CAST(bundle_digest AS BLOB)) BETWEEN 1 AND 512),
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    scope TEXT NOT NULL CHECK (length(CAST(scope AS BLOB)) BETWEEN 1 AND 512),
    target_identity TEXT NOT NULL CHECK (length(CAST(target_identity AS BLOB)) BETWEEN 1 AND 4096),
    primary_relative_path TEXT NOT NULL CHECK (length(CAST(primary_relative_path AS BLOB)) BETWEEN 1 AND 1024),
    tokenizer_profile TEXT NOT NULL CHECK (length(CAST(tokenizer_profile AS BLOB)) BETWEEN 1 AND 512),
    adapter_contract_version INTEGER NOT NULL CHECK (adapter_contract_version >= 0),
    instruction_tokens INTEGER NOT NULL CHECK (instruction_tokens >= 0),
    supporting_text_tokens INTEGER NOT NULL CHECK (supporting_text_tokens >= 0),
    full_text_tokens INTEGER NOT NULL CHECK (full_text_tokens >= 0),
    excluded_file_count INTEGER NOT NULL CHECK (excluded_file_count >= 0),
    computed_at_ms INTEGER NOT NULL,
    listing_tokens INTEGER CHECK (listing_tokens IS NULL OR listing_tokens >= 0),
    listing_chars INTEGER CHECK (listing_chars IS NULL OR listing_chars >= 0),
    PRIMARY KEY (
        resource_id,
        bundle_digest,
        harness,
        scope,
        target_identity,
        primary_relative_path,
        tokenizer_profile,
        adapter_contract_version
    ),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT;

CREATE INDEX token_footprints_resource_idx
    ON resource_token_footprints (resource_id, computed_at_ms);

CREATE TABLE usage_sessions (
    session_key TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(session_key AS BLOB)) = 64),
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    source_id TEXT NOT NULL CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 128),
    started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0)
) STRICT;

CREATE INDEX usage_sessions_harness_time_idx
    ON usage_sessions (harness, started_at_ms);

CREATE INDEX usage_sessions_time_idx ON usage_sessions (started_at_ms);

CREATE TABLE usage_keeps (
    resource_id TEXT PRIMARY KEY NOT NULL,
    bundle_digest TEXT NOT NULL CHECK (length(CAST(bundle_digest AS BLOB)) BETWEEN 1 AND 128),
    kept_at_ms INTEGER NOT NULL CHECK (kept_at_ms >= 0),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE usage_context_snapshots (
    day_start_ms INTEGER NOT NULL CHECK (day_start_ms >= 0),
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    idle_tokens INTEGER NOT NULL CHECK (idle_tokens >= 0),
    listing_chars INTEGER CHECK (listing_chars IS NULL OR listing_chars >= 0),
    PRIMARY KEY (day_start_ms, harness)
) STRICT, WITHOUT ROWID;

CREATE TABLE usage_session_offers (
    session_key TEXT NOT NULL CHECK (length(CAST(session_key AS BLOB)) = 64),
    resource_id TEXT NOT NULL,
    PRIMARY KEY (session_key, resource_id),
    FOREIGN KEY (session_key) REFERENCES usage_sessions(session_key) ON DELETE CASCADE,
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX usage_session_offers_resource_idx
    ON usage_session_offers (resource_id);

CREATE TABLE usage_first_seen (
    resource_id TEXT NOT NULL,
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    scope TEXT NOT NULL CHECK (length(CAST(scope AS BLOB)) BETWEEN 1 AND 64),
    first_seen_ms INTEGER NOT NULL CHECK (first_seen_ms >= 0),
    PRIMARY KEY (resource_id, harness, scope),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE activity_observer_cursors (
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    source_id TEXT NOT NULL CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 128),
    observer_version INTEGER NOT NULL CHECK (observer_version >= 0),
    cursor_json TEXT NOT NULL CHECK (length(CAST(cursor_json AS BLOB)) <= 262144),
    observing_since_ms INTEGER NOT NULL,
    last_scan_at_ms INTEGER,
    status TEXT NOT NULL CHECK (length(CAST(status AS BLOB)) BETWEEN 1 AND 512),
    PRIMARY KEY (harness, source_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE projects (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(id AS BLOB)) BETWEEN 1 AND 128),
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 512),
    path TEXT NOT NULL UNIQUE CHECK (length(CAST(path AS BLOB)) BETWEEN 1 AND 4096),
    -- Catalogue order: assigned MAX + 1 on insert, never renumbered.
    position INTEGER NOT NULL UNIQUE CHECK (position >= 0)
) STRICT, WITHOUT ROWID;

-- Only Targets that received an installation receipt are stored.
CREATE TABLE targets (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(id AS BLOB)) BETWEEN 1 AND 4096),
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    scope TEXT NOT NULL CHECK (scope IN ('user', 'project')),
    label TEXT NOT NULL CHECK (length(CAST(label AS BLOB)) BETWEEN 1 AND 1024),
    root_path TEXT NOT NULL CHECK (length(CAST(root_path AS BLOB)) BETWEEN 1 AND 4096),
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    available INTEGER NOT NULL CHECK (available IN (0, 1)),
    -- ResourceInstallRoots; never queried.
    install_roots_json TEXT NOT NULL CHECK (json_valid(install_roots_json)),
    CHECK ((scope = 'project') = (project_id IS NOT NULL)),
    -- The parent key of installation receipts.
    UNIQUE (id, harness, scope, label)
) STRICT, WITHOUT ROWID;

CREATE INDEX targets_project_idx ON targets (project_id);

-- One receipt per Resource and Target. Both keys are deferred because a snapshot publication
-- deletes Resource and Target rows before it rewrites the receipts. A Resource cannot go while
-- a receipt for it remains (NO ACTION), and the composite key makes a receipt agree with its
-- Target's harness, scope and label.
CREATE TABLE installations (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(id AS BLOB)) BETWEEN 1 AND 128),
    resource_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('user', 'project')),
    target_label TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN
        ('in-sync', 'outdated', 'modified', 'missing', 'blocked', 'not-installed')),
    artifact_root TEXT NOT NULL CHECK (length(CAST(artifact_root AS BLOB)) BETWEEN 1 AND 4096),
    -- absolutePath, digest, files, installedAt, sharedSkillHarnesses, linkedAlias; never queried.
    extra_json TEXT NOT NULL CHECK (json_valid(extra_json)),
    UNIQUE (resource_id, target_id),
    FOREIGN KEY (resource_id) REFERENCES resources(id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (target_id, harness, scope, target_label)
        REFERENCES targets(id, harness, scope, label) DEFERRABLE INITIALLY DEFERRED
) STRICT;

CREATE INDEX installations_target_idx
    ON installations (target_id, harness, scope, target_label);

-- The source of truth for Project.resource_ids, in `position` order.
CREATE TABLE project_resources (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    resource_id TEXT NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    PRIMARY KEY (project_id, resource_id),
    UNIQUE (project_id, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX project_resources_resource_idx ON project_resources (resource_id);

-- An index of each Resource's native sources (`resources.payload_json` '$.sources'), written
-- only by the triggers below, so it cannot disagree with the Resource. The Project key is
-- deferred because a snapshot publication writes Resources before Projects. A source id is
-- unique across the Library, but SQLite checks a UNIQUE key at once, so a source moving between
-- two Resources would be refused whenever the gaining Resource is written first; the key is
-- therefore per Resource, and every publication refuses a duplicate id before it commits.
CREATE TABLE native_sources (
    resource_id TEXT NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    id TEXT NOT NULL CHECK (length(CAST(id AS BLOB)) BETWEEN 1 AND 128),
    harness TEXT NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('user', 'project')),
    project_id TEXT REFERENCES projects(id) DEFERRABLE INITIALLY DEFERRED,
    status TEXT NOT NULL CHECK (status IN ('in-sync', 'missing')),
    real_path TEXT NOT NULL,
    CHECK ((scope = 'project') = (project_id IS NOT NULL)),
    PRIMARY KEY (resource_id, id)
) STRICT, WITHOUT ROWID;

CREATE INDEX native_sources_id_idx ON native_sources (id);
CREATE INDEX native_sources_resource_idx ON native_sources (resource_id, harness, status);
CREATE INDEX native_sources_project_idx ON native_sources (project_id, resource_id);

CREATE TRIGGER resources_native_sources_insert
    AFTER INSERT ON resources
    WHEN NEW.payload_json IS NOT NULL
    BEGIN
        INSERT INTO native_sources
            (id, resource_id, harness, scope, project_id, status, real_path)
        SELECT json_extract(source.value, '$.id'), NEW.id,
               json_extract(source.value, '$.harness'), json_extract(source.value, '$.scope'),
               json_extract(source.value, '$.projectId'), json_extract(source.value, '$.status'),
               json_extract(source.value, '$.realPath')
        FROM json_each(NEW.payload_json, '$.sources') AS source;
END;

-- An upsert sets `payload_json` on every row; the guard skips the rewrite when it is unchanged.
CREATE TRIGGER resources_native_sources_update
    AFTER UPDATE OF payload_json ON resources
    WHEN OLD.payload_json IS NOT NEW.payload_json
    BEGIN
        DELETE FROM native_sources WHERE resource_id = NEW.id;
        INSERT INTO native_sources
            (id, resource_id, harness, scope, project_id, status, real_path)
        SELECT json_extract(source.value, '$.id'), NEW.id,
               json_extract(source.value, '$.harness'), json_extract(source.value, '$.scope'),
               json_extract(source.value, '$.projectId'), json_extract(source.value, '$.status'),
               json_extract(source.value, '$.realPath')
        FROM json_each(NEW.payload_json, '$.sources') AS source;
END;

-- Append-only log of installation changes; the newest entry has the largest `seq`, and at most
-- MAX_HISTORY_ROWS (`library_store.rs`) are kept, so only that cap deletes. No foreign keys:
-- entries outlive their Resource, and `target_id` can be the 'availability' sentinel.
CREATE TABLE installation_history (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE CHECK (length(CAST(id AS BLOB)) BETWEEN 1 AND 256),
    resource_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('create', 'update', 'restore', 'remove')),
    path TEXT NOT NULL,
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    summary TEXT NOT NULL
) STRICT;

CREATE TRIGGER installation_history_no_update
    BEFORE UPDATE ON installation_history
    BEGIN
        SELECT RAISE(ABORT, 'installation history is append-only');
END;

CREATE TABLE activity_observer_file_scans (
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    source_id TEXT NOT NULL CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 128),
    relative_path TEXT NOT NULL CHECK (
        length(CAST(relative_path AS BLOB)) BETWEEN 1 AND 4096
        AND instr(relative_path, char(0)) = 0
    ),
    offset INTEGER NOT NULL CHECK (offset >= 0),
    device INTEGER NOT NULL CHECK (device >= 0),
    inode INTEGER NOT NULL CHECK (inode >= 0),
    last_scanned_at_ms INTEGER NOT NULL CHECK (last_scanned_at_ms >= 0),
    PRIMARY KEY (harness, source_id, relative_path)
) STRICT, WITHOUT ROWID;

CREATE INDEX resources_instruction_placement_idx
    ON resources (kind, instruction_placement);

CREATE VIRTUAL TABLE resource_search USING fts5(
    name,
    description,
    tags_json,
    content = 'resources',
    content_rowid = 'rowid'
);

CREATE TRIGGER resource_search_insert
    AFTER INSERT ON resources
    BEGIN
        INSERT INTO resource_search (rowid, name, description, tags_json)
        VALUES (NEW.rowid, NEW.name, NEW.description, NEW.tags_json);
END;

CREATE TRIGGER resource_search_delete
    AFTER DELETE ON resources
    BEGIN
        INSERT INTO resource_search (resource_search, rowid, name, description, tags_json)
        VALUES ('delete', OLD.rowid, OLD.name, OLD.description, OLD.tags_json);
END;

CREATE TRIGGER resource_search_update
    AFTER UPDATE OF name, description, tags_json ON resources
    WHEN OLD.name IS NOT NEW.name
      OR OLD.description IS NOT NEW.description
      OR OLD.tags_json IS NOT NEW.tags_json
    BEGIN
        INSERT INTO resource_search (resource_search, rowid, name, description, tags_json)
        VALUES ('delete', OLD.rowid, OLD.name, OLD.description, OLD.tags_json);
        INSERT INTO resource_search (rowid, name, description, tags_json)
        VALUES (NEW.rowid, NEW.name, NEW.description, NEW.tags_json);
END;

CREATE TABLE file_verifications (
    path TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(path AS BLOB)) BETWEEN 1 AND 8192),
    size INTEGER NOT NULL CHECK (size >= 0),
    mtime_ns INTEGER NOT NULL,
    inode INTEGER NOT NULL,
    digest TEXT NOT NULL CHECK (length(CAST(digest AS BLOB)) BETWEEN 1 AND 128),
    verified_at_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE VIRTUAL TABLE prompt_search USING fts5(
    name,
    slug,
    description,
    content,
    content = 'prompts',
    content_rowid = 'rowid',
    tokenize = 'trigram'
);

CREATE TRIGGER prompt_search_insert
    AFTER INSERT ON prompts
    BEGIN
        INSERT INTO prompt_search (rowid, name, slug, description, content)
        VALUES (NEW.rowid, NEW.name, NEW.slug, NEW.description, NEW.content);
END;

CREATE TRIGGER prompt_search_delete
    AFTER DELETE ON prompts
    BEGIN
        INSERT INTO prompt_search (prompt_search, rowid, name, slug, description, content)
        VALUES ('delete', OLD.rowid, OLD.name, OLD.slug, OLD.description, OLD.content);
END;

CREATE TRIGGER prompt_search_update
    AFTER UPDATE OF name, slug, description, content ON prompts
    WHEN OLD.name IS NOT NEW.name
      OR OLD.slug IS NOT NEW.slug
      OR OLD.description IS NOT NEW.description
      OR OLD.content IS NOT NEW.content
    BEGIN
        INSERT INTO prompt_search (prompt_search, rowid, name, slug, description, content)
        VALUES ('delete', OLD.rowid, OLD.name, OLD.slug, OLD.description, OLD.content);
        INSERT INTO prompt_search (rowid, name, slug, description, content)
        VALUES (NEW.rowid, NEW.name, NEW.slug, NEW.description, NEW.content);
END;

CREATE TABLE context_files (
    id TEXT PRIMARY KEY NOT NULL,
    collection_id TEXT NOT NULL,
    path TEXT NOT NULL CHECK (length(CAST(path AS BLOB)) BETWEEN 1 AND 4096),
    recorded_digest TEXT NOT NULL CHECK (length(CAST(recorded_digest AS BLOB)) BETWEEN 1 AND 128),
    token_count INTEGER NOT NULL CHECK (token_count >= 0),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    UNIQUE (collection_id, path),
    FOREIGN KEY (collection_id) REFERENCES context_collections(id) ON DELETE CASCADE
) STRICT;

CREATE VIRTUAL TABLE context_search USING fts5(
    name,
    relative_path,
    description,
    body,
    content = 'context_documents',
    content_rowid = 'rowid',
    tokenize = 'trigram'
);

CREATE TRIGGER context_search_insert
    AFTER INSERT ON context_documents
    BEGIN
        INSERT INTO context_search (rowid, name, relative_path, description, body)
        VALUES (NEW.rowid, NEW.name, NEW.relative_path, NEW.description, NEW.body);
END;

CREATE TRIGGER context_search_delete
    AFTER DELETE ON context_documents
    BEGIN
        INSERT INTO context_search (context_search, rowid, name, relative_path, description, body)
        VALUES ('delete', OLD.rowid, OLD.name, OLD.relative_path, OLD.description, OLD.body);
END;

CREATE TRIGGER context_search_update
    AFTER UPDATE OF name, relative_path, description, body ON context_documents
    WHEN OLD.name IS NOT NEW.name
      OR OLD.relative_path IS NOT NEW.relative_path
      OR OLD.description IS NOT NEW.description
      OR OLD.body IS NOT NEW.body
    BEGIN
        INSERT INTO context_search (context_search, rowid, name, relative_path, description, body)
        VALUES ('delete', OLD.rowid, OLD.name, OLD.relative_path, OLD.description, OLD.body);
        INSERT INTO context_search (rowid, name, relative_path, description, body)
        VALUES (NEW.rowid, NEW.name, NEW.relative_path, NEW.description, NEW.body);
END;

CREATE VIRTUAL TABLE context_collection_search USING fts5(
    title,
    slug,
    description,
    content = 'context_collections',
    content_rowid = 'rowid',
    tokenize = 'trigram'
);

CREATE TRIGGER context_collection_search_insert
    AFTER INSERT ON context_collections
    BEGIN
        INSERT INTO context_collection_search (rowid, title, slug, description)
        VALUES (NEW.rowid, NEW.title, NEW.slug, NEW.description);
END;

CREATE TRIGGER context_collection_search_delete
    AFTER DELETE ON context_collections
    BEGIN
        INSERT INTO context_collection_search (context_collection_search, rowid, title, slug, description)
        VALUES ('delete', OLD.rowid, OLD.title, OLD.slug, OLD.description);
END;

CREATE TRIGGER context_collection_search_update
    AFTER UPDATE OF title, slug, description ON context_collections
    WHEN OLD.title IS NOT NEW.title
      OR OLD.slug IS NOT NEW.slug
      OR OLD.description IS NOT NEW.description
    BEGIN
        INSERT INTO context_collection_search (context_collection_search, rowid, title, slug, description)
        VALUES ('delete', OLD.rowid, OLD.title, OLD.slug, OLD.description);
        INSERT INTO context_collection_search (rowid, title, slug, description)
        VALUES (NEW.rowid, NEW.title, NEW.slug, NEW.description);
END;

CREATE UNIQUE INDEX context_collections_slug_idx ON context_collections (slug);

CREATE TABLE project_trust (
    project_id TEXT PRIMARY KEY NOT NULL
        CHECK (length(CAST(project_id AS BLOB)) BETWEEN 1 AND 128)
        REFERENCES projects(id) ON DELETE CASCADE,
    trusted_at_ms INTEGER NOT NULL CHECK (trusted_at_ms >= 0)
) STRICT;

CREATE TABLE project_trust_files (
    project_id TEXT NOT NULL,
    resource_id TEXT NOT NULL CHECK (length(CAST(resource_id AS BLOB)) BETWEEN 1 AND 128),
    path TEXT NOT NULL CHECK (length(CAST(path AS BLOB)) BETWEEN 1 AND 4096),
    file_digest TEXT NOT NULL CHECK (length(CAST(file_digest AS BLOB)) BETWEEN 1 AND 128),
    executable INTEGER NOT NULL CHECK (executable IN (0, 1)),
    PRIMARY KEY (project_id, resource_id, path, file_digest, executable),
    FOREIGN KEY (project_id) REFERENCES project_trust(project_id) ON DELETE CASCADE,
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX project_trust_files_resource_idx ON project_trust_files (resource_id);

CREATE TABLE file_approvals (
    resource_id TEXT NOT NULL CHECK (length(CAST(resource_id AS BLOB)) BETWEEN 1 AND 128),
    path TEXT NOT NULL CHECK (length(CAST(path AS BLOB)) BETWEEN 1 AND 4096),
    file_digest TEXT NOT NULL CHECK (length(CAST(file_digest AS BLOB)) BETWEEN 1 AND 128),
    kind TEXT NOT NULL CHECK (kind IN ('executable', 'permissions')),
    approved_at_ms INTEGER NOT NULL CHECK (approved_at_ms >= 0),
    PRIMARY KEY (resource_id, path, file_digest, kind),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE file_declines (
    resource_id TEXT NOT NULL CHECK (length(CAST(resource_id AS BLOB)) BETWEEN 1 AND 128),
    path TEXT NOT NULL CHECK (length(CAST(path AS BLOB)) BETWEEN 1 AND 4096),
    file_digest TEXT NOT NULL CHECK (length(CAST(file_digest AS BLOB)) BETWEEN 1 AND 128),
    kind TEXT NOT NULL CHECK (kind IN ('executable', 'permissions')),
    declined_at_ms INTEGER NOT NULL CHECK (declined_at_ms >= 0),
    PRIMARY KEY (resource_id, path, file_digest, kind),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- `target_id` is not a key: exclusions are recorded for previewed Targets that never got a
-- receipt. A Project Target's exclusion names its Project, so removing the Project removes it.
CREATE TABLE delivery_exclusions (
    resource_id TEXT NOT NULL CHECK (length(CAST(resource_id AS BLOB)) BETWEEN 1 AND 128),
    target_id TEXT NOT NULL CHECK (length(CAST(target_id AS BLOB)) BETWEEN 1 AND 4096),
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    PRIMARY KEY (resource_id, target_id),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE,
    -- Set exactly when the Target id is `<harness>:project:<project_id>` (TargetId::project_id).
    CHECK (CASE
        WHEN project_id IS NULL THEN instr(target_id, ':project:') = 0
        ELSE substr(target_id, -length(':project:' || project_id)) = ':project:' || project_id
    END)
) STRICT, WITHOUT ROWID;

CREATE INDEX delivery_exclusions_project_idx ON delivery_exclusions (project_id);

-- Off (docs/library-control-plan.md, Decision 1): a Skill, Agent or Command no harness loads.
-- Portable: the user's intent, carried by Export and Import Library (and personal sync), never
-- part of a Revision or the authority digest. Instructions are never off (refused on write).
CREATE TABLE resource_off (
    resource_id TEXT PRIMARY KEY NOT NULL
        CHECK (length(CAST(resource_id AS BLOB)) BETWEEN 1 AND 128),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- Machine-local cache: the Targets an automatic delivery pass found holding exactly this
-- Resource's bundle, each with the digest of everything that plan read (runtime
-- `in_sync_memo`). A later pass skips planning a Target whose inputs digest is unchanged.
CREATE TABLE delivery_in_sync (
    resource_id TEXT NOT NULL,
    target_id TEXT NOT NULL CHECK (length(CAST(target_id AS BLOB)) BETWEEN 1 AND 512),
    inputs_digest TEXT NOT NULL CHECK (length(CAST(inputs_digest AS BLOB)) = 64),
    PRIMARY KEY (resource_id, target_id),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE content_proposals (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(id AS BLOB)) BETWEEN 1 AND 128),
    kind TEXT NOT NULL,
    target_id TEXT,
    base_etag TEXT,
    title TEXT NOT NULL CHECK (length(CAST(title AS BLOB)) <= 512),
    actor TEXT NOT NULL CHECK (length(CAST(actor AS BLOB)) BETWEEN 1 AND 256),
    change_json TEXT NOT NULL CHECK (json_valid(change_json)),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;

CREATE INDEX content_proposals_recent_idx ON content_proposals (updated_at_ms, id);

CREATE TABLE upstream_sources (
    source_id TEXT PRIMARY KEY NOT NULL
        CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 128),
    kind TEXT NOT NULL CHECK (kind IN ('git', 'marketplace', 'kitling-catalog')),
    kind_json TEXT NOT NULL
        CHECK (json_valid(kind_json) AND length(CAST(kind_json AS BLOB)) <= 8192),
    pin_commit TEXT NOT NULL CHECK (length(CAST(pin_commit AS BLOB)) IN (40, 64)),
    pin_upstream_digest TEXT NOT NULL
        CHECK (length(CAST(pin_upstream_digest AS BLOB)) BETWEEN 1 AND 128),
    added_at_ms INTEGER NOT NULL CHECK (added_at_ms >= 0)
) STRICT;

CREATE TABLE upstream_members (
    resource_id TEXT PRIMARY KEY NOT NULL
        CHECK (length(CAST(resource_id AS BLOB)) BETWEEN 1 AND 128),
    source_id TEXT NOT NULL,
    upstream_path TEXT NOT NULL CHECK (length(CAST(upstream_path AS BLOB)) <= 4096),
    baseline_digest TEXT NOT NULL
        CHECK (length(CAST(baseline_digest AS BLOB)) BETWEEN 1 AND 128),
    UNIQUE (source_id, upstream_path),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE,
    FOREIGN KEY (source_id) REFERENCES upstream_sources(source_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE upstream_member_updates (
    resource_id TEXT PRIMARY KEY NOT NULL,
    paused TEXT CHECK (paused IS NULL OR paused IN ('went_back', 'chosen', 'checking', 'regressed', 'unfinished', 'too_close')),
    held_digest TEXT CHECK (held_digest IS NULL OR length(CAST(held_digest AS BLOB)) BETWEEN 1 AND 128),
    resumed_digest TEXT
        CHECK (resumed_digest IS NULL OR length(CAST(resumed_digest AS BLOB)) BETWEEN 1 AND 128),
    CHECK (paused IS NOT NULL OR held_digest IS NOT NULL OR resumed_digest IS NOT NULL),
    FOREIGN KEY (resource_id) REFERENCES upstream_members(resource_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE upstream_checks (
    source_id TEXT PRIMARY KEY NOT NULL,
    checked_at_ms INTEGER NOT NULL CHECK (checked_at_ms >= 0),
    last_error TEXT CHECK (last_error IS NULL OR length(CAST(last_error AS BLOB)) <= 4096),
    error_kind TEXT CHECK (
        (error_kind IS NULL AND last_error IS NULL)
        OR (error_kind IN ('folder_missing', 'offline', 'unavailable', 'moved')
            AND last_error IS NOT NULL)
    ),
    available_commit TEXT,
    available_digest TEXT,
    skipped_digest TEXT,
    notified_at_ms INTEGER CHECK (notified_at_ms IS NULL OR notified_at_ms >= 0),
    paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1)),
    CHECK ((available_commit IS NULL) = (available_digest IS NULL)),
    FOREIGN KEY (source_id) REFERENCES upstream_sources(source_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE upstream_check_members (
    source_id TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    PRIMARY KEY (source_id, resource_id),
    FOREIGN KEY (source_id) REFERENCES upstream_checks(source_id) ON DELETE CASCADE,
    FOREIGN KEY (resource_id) REFERENCES upstream_members(resource_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX upstream_check_members_resource_idx ON upstream_check_members (resource_id);

-- Members the last check found in a source that it does not follow and the user has not
-- answered: "1 new skill in team-plugins", offered with Add and Skip. Machine-local, like the
-- check they belong to. `upstream_path` is '' for the source path itself.
CREATE TABLE upstream_check_new_members (
    source_id TEXT NOT NULL,
    upstream_path TEXT NOT NULL CHECK (length(CAST(upstream_path AS BLOB)) <= 4096),
    PRIMARY KEY (source_id, upstream_path),
    FOREIGN KEY (source_id) REFERENCES upstream_checks(source_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- Every member folder of a source this machine has answered: installed, skipped at install,
-- added, skipped when offered as new, or already at the pin of a source imported from a Library
-- file (recorded by its first check). A known folder is never offered as new again, so a
-- member the user deleted or stopped following does not come back. Machine-local: never
-- authority, export, or sync.
CREATE TABLE upstream_known_members (
    source_id TEXT NOT NULL,
    upstream_path TEXT NOT NULL CHECK (length(CAST(upstream_path AS BLOB)) <= 4096),
    PRIMARY KEY (source_id, upstream_path),
    FOREIGN KEY (source_id) REFERENCES upstream_sources(source_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- Skills published into a marketplace clone (docs/marketplace-publishing-plan.md, Model and
-- storage): what Kitling last wrote there, to show its state and update it. Machine-local: a
-- clone path names a folder on this Mac. Deleting the Skill deletes its rows; the clone is
-- never touched.
CREATE TABLE marketplace_publications (
    resource_id TEXT NOT NULL,
    clone_path TEXT NOT NULL CHECK (length(CAST(clone_path AS BLOB)) BETWEEN 1 AND 4096),
    remote_identity TEXT
        CHECK (remote_identity IS NULL OR length(CAST(remote_identity AS BLOB)) BETWEEN 1 AND 1024),
    skill_path TEXT NOT NULL CHECK (length(CAST(skill_path AS BLOB)) BETWEEN 1 AND 4096),
    layout TEXT NOT NULL CHECK (layout IN ('bundle', 'plugin-per-folder')),
    created_by_kitling INTEGER NOT NULL CHECK (created_by_kitling IN (0, 1)),
    revision_id TEXT NOT NULL CHECK (length(CAST(revision_id AS BLOB)) BETWEEN 1 AND 128),
    files_digest TEXT NOT NULL CHECK (length(CAST(files_digest AS BLOB)) BETWEEN 1 AND 128),
    published_at_ms INTEGER NOT NULL CHECK (published_at_ms >= 0),
    PRIMARY KEY (resource_id, clone_path),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX marketplace_publications_remote_idx
    ON marketplace_publications (remote_identity, skill_path);

CREATE TABLE followed_marketplaces (
    marketplace_key TEXT PRIMARY KEY NOT NULL
        CHECK (length(CAST(marketplace_key AS BLOB)) BETWEEN 1 AND 4096),
    catalog_json TEXT NOT NULL
        CHECK (json_valid(catalog_json) AND length(CAST(catalog_json AS BLOB)) <= 8192),
    followed_at_ms INTEGER NOT NULL CHECK (followed_at_ms >= 0),
    catalog_commit TEXT
        CHECK (catalog_commit IS NULL OR length(CAST(catalog_commit AS BLOB)) IN (40, 64)),
    catalog_plugins_json TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(catalog_plugins_json)
            AND length(CAST(catalog_plugins_json AS BLOB)) <= 262144),
    seen_plugins_json TEXT
        CHECK (seen_plugins_json IS NULL OR (json_valid(seen_plugins_json)
            AND length(CAST(seen_plugins_json AS BLOB)) <= 262144)),
    checked_at_ms INTEGER CHECK (checked_at_ms IS NULL OR checked_at_ms >= 0),
    notified_at_ms INTEGER CHECK (notified_at_ms IS NULL OR notified_at_ms >= 0)
) STRICT;

-- Harness plugins Kitling brings into the Library on its own (auto-adoption): one row per
-- plugin a harness installs, by the harness and the plugin's id there (`release-tools@acme`),
-- with the repository of its marketplace. `source_id` is the source that follows the plugin;
-- removing that source (or every member of it) sets it to NULL, which declines the plugin: it
-- is never brought in again. `harness_commit` is the plugin's commit the harness installed
-- when last seen, and `present` whether it was installed and enabled then. Machine-local:
-- never authority, export, or sync.
CREATE TABLE harness_plugin_adoptions (
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    plugin_id TEXT NOT NULL CHECK (length(CAST(plugin_id AS BLOB)) BETWEEN 3 AND 257),
    repository TEXT NOT NULL CHECK (length(CAST(repository AS BLOB)) BETWEEN 1 AND 1024),
    source_id TEXT,
    harness_commit TEXT
        CHECK (harness_commit IS NULL OR length(CAST(harness_commit AS BLOB)) IN (40, 64)),
    present INTEGER NOT NULL CHECK (present IN (0, 1)),
    PRIMARY KEY (harness, plugin_id),
    FOREIGN KEY (source_id) REFERENCES upstream_sources(source_id) ON DELETE SET NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX harness_plugin_adoptions_source_idx ON harness_plugin_adoptions (source_id);

-- Project-scoped harness plugins Kitling brought into a trusted Project on its own
-- (auto-adoption): machine-local, never authority, export, or sync. Deleting the Project removes
-- its rows; removing the source (or every member of it) sets `source_id` to NULL, which declines
-- that plugin for that Project so it is never brought in again.
CREATE TABLE project_plugin_adoptions (
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    plugin_id TEXT NOT NULL CHECK (length(CAST(plugin_id AS BLOB)) BETWEEN 3 AND 257),
    project_id TEXT NOT NULL CHECK (length(CAST(project_id AS BLOB)) BETWEEN 1 AND 128),
    repository TEXT NOT NULL CHECK (length(CAST(repository AS BLOB)) BETWEEN 1 AND 1024),
    source_id TEXT,
    harness_commit TEXT
        CHECK (harness_commit IS NULL OR length(CAST(harness_commit AS BLOB)) IN (40, 64)),
    present INTEGER NOT NULL CHECK (present IN (0, 1)),
    PRIMARY KEY (harness, plugin_id, project_id),
    FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE,
    FOREIGN KEY (source_id) REFERENCES upstream_sources(source_id) ON DELETE SET NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX project_plugin_adoptions_source_idx ON project_plugin_adoptions (source_id);
CREATE INDEX project_plugin_adoptions_project_idx ON project_plugin_adoptions (project_id);

CREATE TABLE operations (
    operation_id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    generation INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN (
        'planned',
        'applying',
        'target-written',
        'receipt-recorded',
        'complete',
        'failed',
        'cancelled',
        'recovery-required'
    )),
    details_json TEXT NOT NULL,
    error TEXT,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    actor TEXT NOT NULL DEFAULT 'app'
        CHECK (length(CAST(actor AS BLOB)) BETWEEN 1 AND 256)
) STRICT;

CREATE INDEX operations_state_idx ON operations (state, updated_at_ms);

-- Eval runs of a skill's suite (docs/evals-plan.md, Storage): machine-local rows outside
-- authority, never exported or synced. Usage's Clear history leaves them alone; Clear eval
-- results deletes them. Transcripts live under the Library's private data folder.
--
-- A run is written as it goes: its row when it starts (`running`), each trial as it ends, and
-- its status when it ends. A run still `running` once its app quit or crashed is marked
-- `interrupted` the next time the Library's results are read; its trials count.
CREATE TABLE eval_runs (
    run_id TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(run_id AS BLOB)) BETWEEN 1 AND 64),
    resource_id TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0),
    -- When it ended; while running, or once interrupted, when its newest trial ended.
    finished_at_ms INTEGER NOT NULL CHECK (finished_at_ms >= started_at_ms),
    trigger TEXT NOT NULL CHECK (trigger IN ('manual', 'on-save', 'before-update', 'agent')),
    status TEXT NOT NULL CHECK (status IN ('running', 'done', 'cancelled', 'failed', 'interrupted')),
    -- The agent that started an `agent` run (`agent:<name>`), for "Started by Claude Code".
    started_by TEXT CHECK (started_by IS NULL OR length(CAST(started_by AS BLOB)) BETWEEN 1 AND 256),
    -- The first pass's trials, written at the start: [[arm, harness, case, [trial, ...]], ...],
    -- what a stopped run is missing (Finish run).
    planned_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(planned_json AS BLOB)) <= 2097152),
    -- The cells it reused from earlier runs instead of running, as planned_json: its results
    -- count them, read from the stored results by what each arm delivered.
    reused_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(reused_json AS BLOB)) <= 2097152),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT;

CREATE INDEX eval_runs_resource_idx ON eval_runs (resource_id, started_at_ms);

-- One run's arm on one harness. With the trial's columns, it holds the key a result is reused
-- under (engine `eval_records`, Reuse key): the delivered files' digest, harness version and
-- model and effort asked for here, the case digest and models on each trial. `model` is the model its
-- trials ran on (the harness's report, else the one asked for, else 'default'): results are
-- compared on it.
CREATE TABLE eval_arm_runs (
    run_id TEXT NOT NULL,
    arm TEXT NOT NULL CHECK (length(CAST(arm AS BLOB)) BETWEEN 1 AND 128),
    harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
    model TEXT NOT NULL CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 256),
    harness_version TEXT NOT NULL CHECK (length(CAST(harness_version AS BLOB)) BETWEEN 1 AND 64),
    suite_digest TEXT NOT NULL CHECK (length(CAST(suite_digest AS BLOB)) = 71),
    -- What the arm delivered: the skill's files without `evals/` and the fields that shape
    -- the delivered SKILL.md, or one fixed value for the run without the skill.
    delivered_digest TEXT NOT NULL CHECK (length(CAST(delivered_digest AS BLOB)) = 71),
    -- The model the run asked for; NULL when the harness ran on its own default.
    asked_model TEXT CHECK (asked_model IS NULL OR length(CAST(asked_model AS BLOB)) BETWEEN 1 AND 256),
    -- The reasoning effort the run asked for; NULL for the harness's or model's own default.
    asked_effort TEXT CHECK (asked_effort IS NULL OR length(CAST(asked_effort AS BLOB)) BETWEEN 1 AND 32),
    PRIMARY KEY (run_id, arm, harness),
    FOREIGN KEY (run_id) REFERENCES eval_runs(run_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- Reuse lookups: the arms that delivered the same files on a harness.
CREATE INDEX eval_arm_runs_delivered_idx ON eval_arm_runs (harness, delivered_digest);

CREATE TABLE eval_trials (
    run_id TEXT NOT NULL,
    arm TEXT NOT NULL,
    harness TEXT NOT NULL,
    case_id TEXT NOT NULL CHECK (length(CAST(case_id AS BLOB)) BETWEEN 1 AND 96),
    trial_no INTEGER NOT NULL CHECK (trial_no >= 1),
    outcome TEXT NOT NULL CHECK (outcome IN ('pass', 'fail', 'infrastructure')),
    outcome_json TEXT NOT NULL CHECK (length(CAST(outcome_json AS BLOB)) <= 65536),
    input_tokens INTEGER CHECK (input_tokens IS NULL OR input_tokens >= 0),
    output_tokens INTEGER CHECK (output_tokens IS NULL OR output_tokens >= 0),
    commands INTEGER NOT NULL CHECK (commands >= 0),
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    transcript_file TEXT CHECK (transcript_file IS NULL OR length(CAST(transcript_file AS BLOB)) BETWEEN 1 AND 256),
    transcript_bytes INTEGER NOT NULL DEFAULT 0 CHECK (transcript_bytes >= 0),
    -- The try viewer's steps: [{"kind", "text", "exitCode"}], bounded by the engine.
    steps_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(steps_json AS BLOB)) <= 65536),
    -- What kind of trial it was, for run estimates (docs/evals-plan.md, Estimating time and tokens).
    kind TEXT NOT NULL CHECK (kind IN ('should-load', 'should-not-load', 'task')),
    -- The case's own digest when it ran: the rest of the reuse key with the arm's.
    case_digest TEXT NOT NULL CHECK (length(CAST(case_digest AS BLOB)) = 71),
    -- The model the trial ran on (reported, else asked for); NULL when neither is known.
    model TEXT CHECK (model IS NULL OR length(CAST(model AS BLOB)) BETWEEN 1 AND 256),
    -- The model that judged a model-judged case; NULL otherwise.
    judge_model TEXT CHECK (judge_model IS NULL OR length(CAST(judge_model AS BLOB)) BETWEEN 1 AND 256),
    -- The reasoning effort the trial was asked to run at; NULL for the default.
    effort TEXT CHECK (effort IS NULL OR length(CAST(effort AS BLOB)) BETWEEN 1 AND 32),
    PRIMARY KEY (run_id, arm, harness, case_id, trial_no),
    FOREIGN KEY (run_id, arm, harness) REFERENCES eval_arm_runs(run_id, arm, harness)
        ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- The kept transcripts: releasing one by name, and finding which files no trial names.
CREATE INDEX eval_trials_transcript_idx ON eval_trials (transcript_file)
    WHERE transcript_file IS NOT NULL;

-- Reuse lookups: a case's stored trials on a harness, joined to their arm and run.
CREATE INDEX eval_trials_case_idx ON eval_trials (harness, case_digest);

-- What agent-started eval runs spent, per local day (docs/mcp-agent-ux-plan.md, 5.4). A run
-- replaces its own row as it reports running totals. Not an eval result: Clear eval results
-- keeps it, so clearing never refills the day's budget.
CREATE TABLE agent_eval_spend (
    day TEXT NOT NULL CHECK (length(day) = 10),
    actor TEXT NOT NULL CHECK (actor LIKE 'agent:%' AND length(CAST(actor AS BLOB)) <= 256),
    run_id TEXT NOT NULL CHECK (length(CAST(run_id AS BLOB)) BETWEEN 1 AND 64),
    tokens INTEGER NOT NULL CHECK (tokens >= 0),
    usd_micros INTEGER CHECK (usd_micros IS NULL OR usd_micros >= 0),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    PRIMARY KEY (day, actor, run_id)
) STRICT, WITHOUT ROWID;

-- The user's per-skill check choices: decisions, so Clear eval results keeps them.
CREATE TABLE eval_checks (
    resource_id TEXT PRIMARY KEY NOT NULL,
    on_save INTEGER NOT NULL CHECK (on_save IN (0, 1)),
    before_update INTEGER NOT NULL CHECK (before_update IN (0, 1)),
    -- The head the user kept after a check found it worse, so it stops asking.
    kept_revision_id TEXT CHECK (kept_revision_id IS NULL OR length(CAST(kept_revision_id AS BLOB)) BETWEEN 1 AND 128),
    FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
