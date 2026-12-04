ALTER TABLE "public"."task_assignees" ADD COLUMN IF NOT EXISTS "production_start_date" TIMESTAMP WITH TIME ZONE;

CREATE TABLE IF NOT EXISTS "production_queue_versions" ("resource_id" INTEGER , "version" BIGINT NOT NULL, PRIMARY KEY ("resource_id"));
