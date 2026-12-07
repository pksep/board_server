DROP INDEX CONCURRENTLY IF EXISTS "public"."task_attachments_task_idx";

DROP INDEX CONCURRENTLY IF EXISTS "public"."task_tags_task_tag_idx";

DROP INDEX CONCURRENTLY IF EXISTS "public"."task_assignees_task_user_idx";

DROP INDEX CONCURRENTLY IF EXISTS "public"."tasks_parent_order_idx";

DROP INDEX CONCURRENTLY IF EXISTS "public"."tasks_column_parent_order_idx";

DROP INDEX CONCURRENTLY IF EXISTS "public"."tasks_column_order_idx";

DROP INDEX CONCURRENTLY IF EXISTS "public"."board_columns_board_order_idx";

DROP INDEX CONCURRENTLY IF EXISTS "public"."boards_project_order_idx";
