ALTER TABLE task_time_entries ALTER COLUMN task_id DROP NOT NULL;
ALTER TABLE task_time_entries ADD COLUMN IF NOT EXISTS created_by_id INTEGER
  REFERENCES users(id) ON UPDATE CASCADE ON DELETE RESTRICT;
UPDATE task_time_entries SET created_by_id = user_id WHERE created_by_id IS NULL;
ALTER TABLE task_time_entries ALTER COLUMN created_by_id SET NOT NULL;
CREATE OR REPLACE FUNCTION task_time_entries_default_author() RETURNS trigger AS $$
BEGIN
  NEW.created_by_id := COALESCE(NEW.created_by_id, NEW.user_id);
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
DROP TRIGGER IF EXISTS task_time_entries_default_author ON task_time_entries;
CREATE TRIGGER task_time_entries_default_author BEFORE INSERT ON task_time_entries
  FOR EACH ROW EXECUTE FUNCTION task_time_entries_default_author();
CREATE INDEX IF NOT EXISTS task_time_entries_standalone_history_idx
  ON task_time_entries (id DESC) WHERE task_id IS NULL;
