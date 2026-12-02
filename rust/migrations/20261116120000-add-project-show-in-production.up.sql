ALTER TABLE "public"."projects" ADD COLUMN IF NOT EXISTS "show_in_production" BOOLEAN NOT NULL DEFAULT false;
