CREATE TABLE IF NOT EXISTS task_time_entries (
  id SERIAL PRIMARY KEY,
  task_id INTEGER NOT NULL
    REFERENCES tasks(id)
    ON UPDATE CASCADE
    ON DELETE CASCADE,
  user_id INTEGER NOT NULL
    REFERENCES users(id)
    ON UPDATE CASCADE
    ON DELETE RESTRICT,
  duration_minutes INTEGER NOT NULL
    CHECK (duration_minutes > 0),
  comment TEXT,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS task_time_entries_task_history_idx
ON task_time_entries (task_id, id DESC);
