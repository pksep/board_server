CREATE INDEX CONCURRENTLY IF NOT EXISTS "tasks_active_number_idx"
ON "public"."tasks" (task_number) WHERE "deletedAt" IS NULL;
