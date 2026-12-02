ALTER TABLE "public"."projects" ADD COLUMN IF NOT EXISTS "production_in_progress_column_ids" INTEGER[] NOT NULL DEFAULT ARRAY[]::INTEGER[];
