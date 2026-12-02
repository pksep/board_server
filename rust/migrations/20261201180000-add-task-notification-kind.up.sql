ALTER TABLE activity_event_recipients
ADD COLUMN notification_kind VARCHAR(16),
ADD COLUMN history_visible BOOLEAN NOT NULL DEFAULT true;
