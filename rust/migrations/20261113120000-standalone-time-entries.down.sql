LOCK TABLE task_time_entries IN ACCESS EXCLUSIVE MODE;
DO $$ BEGIN
  IF EXISTS (SELECT 1 FROM task_time_entries WHERE task_id IS NULL OR created_by_id <> user_id) THEN
    RAISE EXCEPTION 'Cannot roll back: standalone or delegated time entries exist';
  END IF;
END $$;
DROP INDEX IF EXISTS task_time_entries_standalone_history_idx;
DROP TRIGGER IF EXISTS task_time_entries_default_author ON task_time_entries;
DROP FUNCTION IF EXISTS task_time_entries_default_author();
ALTER TABLE task_time_entries DROP COLUMN IF EXISTS created_by_id;
ALTER TABLE task_time_entries ALTER COLUMN task_id SET NOT NULL;
