-- Schema version belongs to this journal. The session and artifact database
-- keeps user_version=1 so an existing installation can still open it.
CREATE TABLE IF NOT EXISTS runtime_tasks (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    call_id TEXT,
    parent_id TEXT,
    kind TEXT NOT NULL,
    tool TEXT NOT NULL,
    state TEXT NOT NULL,
    terminal INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    schema_version INTEGER NOT NULL,
    body TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS runtime_by_session ON runtime_tasks(session_id,terminal,seq);
CREATE INDEX IF NOT EXISTS runtime_live ON runtime_tasks(session_id) WHERE terminal=0;
CREATE TABLE IF NOT EXISTS runtime_task_events (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    task_id TEXT,
    at INTEGER NOT NULL,
    type TEXT NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(session_id,seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS runtime_metrics (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL DEFAULT 0,
    last_shell INTEGER NOT NULL DEFAULT 0,
    last_mcp INTEGER NOT NULL DEFAULT 0,
    body TEXT NOT NULL DEFAULT '{}'
);
CREATE TABLE IF NOT EXISTS runtime_processes (
    task_id TEXT PRIMARY KEY REFERENCES runtime_tasks(id) ON DELETE CASCADE,
    body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS runtime_worktrees (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    task_id TEXT,
    repo_root TEXT NOT NULL,
    dir TEXT NOT NULL,
    branch TEXT NOT NULL,
    base_commit TEXT NOT NULL,
    reason TEXT NOT NULL,
    status TEXT NOT NULL,
    owner_pid INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    body TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS runtime_worktree_session ON runtime_worktrees(session_id);
CREATE TABLE IF NOT EXISTS pending_tool_results (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    scope INTEGER NOT NULL,
    position INTEGER NOT NULL,
    call_id TEXT NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(session_id,scope,position,call_id)
) WITHOUT ROWID;
