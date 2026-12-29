-- Source data and derived memories change in the same transaction. An
-- edited transcript invalidates even a worker already reading that source.
CREATE TABLE IF NOT EXISTS memory_revision(
 sid TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
 rev INTEGER NOT NULL DEFAULT 0, forgotten INTEGER NOT NULL DEFAULT 0,
 retry INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS memory_rollouts(
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 sid TEXT UNIQUE NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
 cwd TEXT NOT NULL, project TEXT NOT NULL, stamp INTEGER NOT NULL,
 body TEXT NOT NULL, hits INTEGER NOT NULL DEFAULT 0, used INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS memory_scope ON memory_rollouts(cwd,project,stamp);
CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(body,tokenize='trigram');
CREATE TABLE IF NOT EXISTS memory_digest(
 cwd TEXT, project TEXT, sources TEXT NOT NULL, body TEXT NOT NULL,
 PRIMARY KEY(cwd,project)
);
CREATE TABLE IF NOT EXISTS memory_budget(day INTEGER PRIMARY KEY, calls INTEGER NOT NULL);
CREATE TRIGGER IF NOT EXISTS memory_index AFTER INSERT ON memory_rollouts BEGIN
 INSERT INTO memory_fts(rowid,body) VALUES(new.id,new.body);
 DELETE FROM memory_digest WHERE cwd=new.cwd AND project=new.project;
END;
CREATE TRIGGER IF NOT EXISTS memory_unindex AFTER DELETE ON memory_rollouts BEGIN
 DELETE FROM memory_fts WHERE rowid=old.id;
 DELETE FROM memory_digest WHERE cwd=old.cwd AND project=old.project;
END;
CREATE TRIGGER IF NOT EXISTS memory_move AFTER UPDATE ON sessions
WHEN new.project_id IS NOT old.project_id OR new.archived<>old.archived OR new.cwd<>old.cwd BEGIN
 UPDATE memory_revision SET rev=rev+1,retry=0 WHERE sid=new.id;
 DELETE FROM memory_rollouts WHERE sid=new.id;
END;
CREATE TRIGGER IF NOT EXISTS memory_INSERT AFTER INSERT ON messages BEGIN
 UPDATE memory_revision SET rev=rev+1,retry=0 WHERE sid=new.session_id;
 DELETE FROM memory_rollouts WHERE sid=new.session_id;
END;
CREATE TRIGGER IF NOT EXISTS memory_UPDATE AFTER UPDATE ON messages BEGIN
 UPDATE memory_revision SET rev=rev+1,retry=0 WHERE sid=new.session_id;
 DELETE FROM memory_rollouts WHERE sid=new.session_id;
END;
CREATE TRIGGER IF NOT EXISTS memory_DELETE AFTER DELETE ON messages BEGIN
 UPDATE memory_revision SET rev=rev+1,retry=0 WHERE sid=old.session_id;
 DELETE FROM memory_rollouts WHERE sid=old.session_id;
END;
CREATE TABLE IF NOT EXISTS memory_backoff(
 cwd TEXT, project TEXT, retry INTEGER NOT NULL, PRIMARY KEY(cwd,project)
);
