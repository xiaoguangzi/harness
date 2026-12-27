-- Index visible text only. Queue legacy messages and changes so startup and
-- normal session saves never tokenize a transcript on the agent's hot path.
CREATE INDEX IF NOT EXISTS recall_projects ON sessions(cwd,project_id,archived);
CREATE TABLE IF NOT EXISTS recall_pending(
 sid TEXT, pos INTEGER, PRIMARY KEY(sid,pos)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS recall_map(
 id INTEGER PRIMARY KEY, sid TEXT, pos INTEGER, UNIQUE(sid,pos)
);
CREATE VIRTUAL TABLE IF NOT EXISTS recall_text USING fts5(body,tokenize='trigram');
-- Replace the old OR IGNORE triggers in History::open's transaction. The
-- outer messages UPSERT can override OR IGNORE in its DO UPDATE branch.
DROP TRIGGER IF EXISTS recall_insert;
DROP TRIGGER IF EXISTS recall_update;
CREATE TRIGGER recall_insert AFTER INSERT ON messages BEGIN
 INSERT INTO recall_pending(sid,pos)
 SELECT new.session_id,new.position
 WHERE NOT EXISTS (SELECT 1 FROM recall_pending WHERE sid=new.session_id AND pos=new.position);
END;
CREATE TRIGGER recall_update AFTER UPDATE OF body ON messages BEGIN
 INSERT INTO recall_pending(sid,pos)
 SELECT new.session_id,new.position
 WHERE NOT EXISTS (SELECT 1 FROM recall_pending WHERE sid=new.session_id AND pos=new.position);
END;
CREATE TRIGGER IF NOT EXISTS recall_delete AFTER DELETE ON messages BEGIN
 DELETE FROM recall_pending WHERE sid=old.session_id AND pos=old.position;
 DELETE FROM recall_text WHERE rowid=(SELECT id FROM recall_map WHERE sid=old.session_id AND pos=old.position);
 DELETE FROM recall_map WHERE sid=old.session_id AND pos=old.position;
END;
