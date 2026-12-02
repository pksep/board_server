ALTER TABLE "public"."tasks" ADD COLUMN IF NOT EXISTS "responsible_ids" INTEGER[] NOT NULL DEFAULT ARRAY[]::INTEGER[];

ALTER TABLE "public"."tasks" ADD COLUMN IF NOT EXISTS "time_norm_minutes" INTEGER DEFAULT NULL;

DO $$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'tasks'::regclass AND conname = 'tasks_responsibles_valid') THEN
    ALTER TABLE tasks ADD CONSTRAINT tasks_responsibles_valid CHECK (
      array_position(responsible_ids, NULL) IS NULL AND 0 < ALL(responsible_ids)
    );
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'tasks'::regclass AND conname = 'tasks_time_norm_positive') THEN
    ALTER TABLE tasks ADD CONSTRAINT tasks_time_norm_positive CHECK (time_norm_minutes IS NULL OR time_norm_minutes > 0);
  END IF;
END $$;
