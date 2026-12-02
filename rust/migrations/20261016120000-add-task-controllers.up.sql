ALTER TABLE "public"."tasks" ADD COLUMN IF NOT EXISTS "controller_ids" INTEGER[];

UPDATE tasks SET controller_ids = ARRAY[created_by_id] WHERE controller_ids IS NULL;

ALTER TABLE tasks ALTER COLUMN controller_ids SET NOT NULL;
DO $$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'tasks'::regclass AND conname = 'tasks_controllers_nonempty') THEN
    ALTER TABLE tasks ADD CONSTRAINT tasks_controllers_nonempty CHECK (cardinality(controller_ids) > 0 AND array_position(controller_ids, NULL) IS NULL AND 0 < ALL(controller_ids));
  END IF;
END $$;
