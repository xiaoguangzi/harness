-- Scope hashes to one session. Each owner is a persisted row, not a replay
-- or a network request. Session deletion and rewinds release unused bytes.
CREATE TABLE IF NOT EXISTS session_media (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    digest TEXT NOT NULL, payload TEXT NOT NULL,
    PRIMARY KEY(session_id,digest)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS session_media_links (
    session_id TEXT NOT NULL, kind TEXT NOT NULL, position INTEGER NOT NULL, digest TEXT NOT NULL,
    PRIMARY KEY(session_id,kind,position,digest),
    FOREIGN KEY(session_id,digest) REFERENCES session_media(session_id,digest) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS session_media_by_digest ON session_media_links(session_id,digest);
-- The triggers that release a payload whose last link went away are created
-- by `release_triggers` in storage.rs, which also brings an older database's
-- definitions up to date.
CREATE TRIGGER IF NOT EXISTS message_media_delete AFTER DELETE ON messages BEGIN
    DELETE FROM session_media_links WHERE session_id=OLD.session_id AND kind='message' AND position=OLD.position;
END;
CREATE TRIGGER IF NOT EXISTS message_media_change AFTER UPDATE OF body ON messages BEGIN
    DELETE FROM session_media_links WHERE session_id=OLD.session_id AND kind='message' AND position=OLD.position;
END;
CREATE TRIGGER IF NOT EXISTS trajectory_media_delete AFTER DELETE ON trajectory BEGIN
    DELETE FROM session_media_links WHERE session_id=OLD.session_id AND kind='event' AND position=OLD.position;
END;
CREATE TRIGGER IF NOT EXISTS subagent_media_delete AFTER DELETE ON subagent_messages BEGIN
    DELETE FROM session_media_links WHERE session_id=OLD.session_id AND kind='child' AND position=OLD.position;
END;
CREATE TRIGGER IF NOT EXISTS subagent_media_change AFTER UPDATE OF body ON subagent_messages BEGIN
    DELETE FROM session_media_links WHERE session_id=OLD.session_id AND kind='child' AND position=OLD.position;
END;

-- Incremental subagent messages: one row per message. The legacy
-- subagent_messages table stays readable for sessions saved before this
-- format, and is migrated for one subagent inside its first new-format save.
CREATE TABLE IF NOT EXISTS subagent_message_items (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    subagent_position INTEGER NOT NULL,
    message_position INTEGER NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(session_id,subagent_position,message_position)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS subagent_message_state (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    version INTEGER NOT NULL,
    messages INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    PRIMARY KEY(session_id,position)
) WITHOUT ROWID;
-- Media is associated with one persisted message item, not with the whole
-- subagent array. The payload remains shared in session_media by digest.
CREATE TABLE IF NOT EXISTS subagent_message_media (
    session_id TEXT NOT NULL,
    subagent_position INTEGER NOT NULL,
    message_position INTEGER NOT NULL,
    digest TEXT NOT NULL,
    PRIMARY KEY(session_id,subagent_position,message_position,digest),
    FOREIGN KEY(session_id,digest) REFERENCES session_media(session_id,digest) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS subagent_message_media_by_digest
    ON subagent_message_media(session_id,digest);
CREATE TRIGGER IF NOT EXISTS subagent_item_media_delete AFTER DELETE ON subagent_message_items BEGIN
    DELETE FROM subagent_message_media
    WHERE session_id=OLD.session_id AND subagent_position=OLD.subagent_position
      AND message_position=OLD.message_position;
END;
CREATE TRIGGER IF NOT EXISTS subagent_item_media_change AFTER UPDATE OF body ON subagent_message_items BEGIN
    DELETE FROM subagent_message_media
    WHERE session_id=OLD.session_id AND subagent_position=OLD.subagent_position
      AND message_position=OLD.message_position;
END;
CREATE TABLE IF NOT EXISTS storage_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

-- Incremental subagent transcript: one row per entry, kept apart from the
-- small metadata record in `subagents`, so a status change no longer rewrites
-- a transcript of megabytes. Legacy sessions keep their transcript inline in
-- that record until their first save in this format.
CREATE TABLE IF NOT EXISTS subagent_transcript_items (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    subagent_position INTEGER NOT NULL,
    entry_position INTEGER NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(session_id,subagent_position,entry_position)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS subagent_transcript_state (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    version INTEGER NOT NULL,
    entries INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    PRIMARY KEY(session_id,position)
) WITHOUT ROWID;
-- Media is associated with one persisted transcript entry, not with the whole
-- record. The payload remains shared in session_media by digest.
CREATE TABLE IF NOT EXISTS subagent_transcript_media (
    session_id TEXT NOT NULL,
    subagent_position INTEGER NOT NULL,
    entry_position INTEGER NOT NULL,
    digest TEXT NOT NULL,
    PRIMARY KEY(session_id,subagent_position,entry_position,digest),
    FOREIGN KEY(session_id,digest) REFERENCES session_media(session_id,digest) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS subagent_transcript_media_by_digest
    ON subagent_transcript_media(session_id,digest);
CREATE TRIGGER IF NOT EXISTS subagent_transcript_item_media_delete AFTER DELETE ON subagent_transcript_items BEGIN
    DELETE FROM subagent_transcript_media
    WHERE session_id=OLD.session_id AND subagent_position=OLD.subagent_position
      AND entry_position=OLD.entry_position;
END;
CREATE TRIGGER IF NOT EXISTS subagent_transcript_item_media_change AFTER UPDATE OF body ON subagent_transcript_items BEGIN
    DELETE FROM subagent_transcript_media
    WHERE session_id=OLD.session_id AND subagent_position=OLD.subagent_position
      AND entry_position=OLD.entry_position;
END;
