ALTER TABLE activity_event_recipients
ADD COLUMN IF NOT EXISTS notification_kind VARCHAR(16),
ADD COLUMN IF NOT EXISTS history_visible BOOLEAN NOT NULL DEFAULT true;
