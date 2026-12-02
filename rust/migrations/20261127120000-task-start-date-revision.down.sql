LOCK TABLE tasks IN ACCESS EXCLUSIVE MODE;

ALTER TABLE "public"."tasks" DROP COLUMN IF EXISTS "start_date_revision";
