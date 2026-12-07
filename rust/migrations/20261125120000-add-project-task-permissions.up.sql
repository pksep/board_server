ALTER TABLE "public"."projects" ADD COLUMN IF NOT EXISTS "task_permissions" JSONB DEFAULT NULL;
