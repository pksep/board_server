UPDATE board_columns col SET status = backup.status
FROM task_column_status_merge_backup backup
WHERE col.id = backup.column_id AND col.status = 'completed';
DROP TABLE task_column_status_merge_backup;
