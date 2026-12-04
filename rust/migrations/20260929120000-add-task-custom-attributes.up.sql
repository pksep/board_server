ALTER TABLE "public"."projects" ADD COLUMN IF NOT EXISTS "task_attribute_definitions" JSONB NOT NULL DEFAULT '[]';

ALTER TABLE "public"."tasks" ADD COLUMN IF NOT EXISTS "start_date" TIMESTAMP WITH TIME ZONE;

UPDATE "tasks" SET "start_date" = "createdAt" WHERE "start_date" IS NULL;

ALTER TABLE "tasks" ALTER COLUMN "start_date" SET NOT NULL;ALTER TABLE "tasks" ALTER COLUMN "start_date" SET DEFAULT CURRENT_TIMESTAMP;ALTER TABLE "tasks" ALTER COLUMN "start_date" TYPE TIMESTAMP WITH TIME ZONE;

ALTER TABLE "public"."tasks" ADD COLUMN IF NOT EXISTS "custom_attribute_values" JSONB NOT NULL DEFAULT '{}';
