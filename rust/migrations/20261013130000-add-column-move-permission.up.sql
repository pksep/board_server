ALTER TABLE "public"."board_columns" ADD COLUMN IF NOT EXISTS "move_permission" VARCHAR(32) NOT NULL DEFAULT 'any_actions';
