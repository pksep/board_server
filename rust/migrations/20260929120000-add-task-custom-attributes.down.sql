ALTER TABLE "public"."tasks" DROP COLUMN IF EXISTS "custom_attribute_values";

ALTER TABLE "public"."tasks" DROP COLUMN IF EXISTS "start_date";

ALTER TABLE "public"."projects" DROP COLUMN IF EXISTS "task_attribute_definitions";
