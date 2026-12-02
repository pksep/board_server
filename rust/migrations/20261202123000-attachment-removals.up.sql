CREATE TABLE board_attachment_removals(object_name text PRIMARY KEY, retry_at timestamptz NOT NULL DEFAULT now());
