DROP INDEX IF EXISTS project_members_user_order_idx;

ALTER TABLE project_members DROP COLUMN IF EXISTS "order";
