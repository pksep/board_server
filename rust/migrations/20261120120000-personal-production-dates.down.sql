ALTER TABLE "public"."task_assignees" DROP COLUMN IF EXISTS "production_start_date";

DROP TABLE IF EXISTS "production_queue_versions";
