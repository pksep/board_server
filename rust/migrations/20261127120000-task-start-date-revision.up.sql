LOCK TABLE tasks IN ACCESS EXCLUSIVE MODE;

ALTER TABLE "public"."tasks" ADD COLUMN IF NOT EXISTS "start_date_revision" INTEGER NOT NULL DEFAULT 0;

DO $migration$ BEGIN
  IF to_regclass('activity_events') IS NOT NULL THEN
    UPDATE tasks task SET start_date_revision = source.revision
FROM (
  SELECT entity_id, MAX(id) AS revision FROM activity_events
  WHERE entity_type = 'task' AND action_type = 'updated'
    AND changes @> '[{"field":"startDate"}]'::jsonb
  GROUP BY entity_id
) source
WHERE source.entity_id = task.id::text AND task.start_date_revision = 0;
  END IF;
END $migration$;
