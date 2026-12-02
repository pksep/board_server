ALTER TABLE "public"."projects" ADD COLUMN IF NOT EXISTS "attributes_owner_only" BOOLEAN NOT NULL DEFAULT true;
