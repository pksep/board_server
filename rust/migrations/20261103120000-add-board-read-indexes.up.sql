CREATE INDEX CONCURRENTLY IF NOT EXISTS "boards_project_order_idx"
ON "public"."boards" (project_id, "order", "createdAt");

CREATE INDEX CONCURRENTLY IF NOT EXISTS "board_columns_board_order_idx"
ON "public"."board_columns" (board_id, "order");

CREATE INDEX CONCURRENTLY IF NOT EXISTS "tasks_column_order_idx"
ON "public"."tasks" (column_id, "order", id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS "tasks_column_parent_order_idx"
ON "public"."tasks" (column_id, parent_task_id, "order", id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS "tasks_parent_order_idx"
ON "public"."tasks" (parent_task_id, "order", id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS "task_assignees_task_user_idx"
ON "public"."task_assignees" (task_id, user_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS "task_tags_task_tag_idx"
ON "public"."task_tags" (task_id, project_tag_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS "task_attachments_task_idx"
ON "public"."task_attachments" (task_id);
