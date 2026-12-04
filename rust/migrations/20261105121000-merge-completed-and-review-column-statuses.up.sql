CREATE TABLE IF NOT EXISTS task_column_status_merge_backup (
  column_id INTEGER PRIMARY KEY,
  status VARCHAR(32) NOT NULL
);
INSERT INTO task_column_status_merge_backup (column_id, status)
SELECT id, status FROM board_columns WHERE status = 'in_review'
ON CONFLICT (column_id) DO NOTHING;
UPDATE board_columns SET status = 'completed' WHERE status = 'in_review';
