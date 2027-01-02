-- Stop tracking conversation changes in databases from earlier versions.
DROP TRIGGER IF EXISTS memory_index;
DROP TRIGGER IF EXISTS memory_unindex;
DROP TRIGGER IF EXISTS memory_move;
DROP TRIGGER IF EXISTS memory_INSERT;
DROP TRIGGER IF EXISTS memory_UPDATE;
DROP TRIGGER IF EXISTS memory_DELETE;
DROP TRIGGER IF EXISTS memory_stage1_session_move;
DROP TRIGGER IF EXISTS memory_stage1_session_delete;
DROP TRIGGER IF EXISTS memory_job_session_delete;
DROP TRIGGER IF EXISTS memory_rev_insert;
DROP TRIGGER IF EXISTS memory_rev_update;
DROP TRIGGER IF EXISTS memory_rev_delete;
DROP TRIGGER IF EXISTS memory_rev_move;
DROP TRIGGER IF EXISTS memory_stage1_index;
DROP TRIGGER IF EXISTS memory_stage1_unindex;
DROP TRIGGER IF EXISTS memory_stage1_reindex;
