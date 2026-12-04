WITH visible AS MATERIALIZED (
    SELECT b.id,b.project_id AS "projectId",b.title,b.members_ids AS "membersIds",
           b.start_date AS "startDate",b.end_date AS "endDate",b."order",b."createdAt",b."updatedAt",b."deletedAt"
    FROM boards b WHERE b.project_id=$1 AND (b."deletedAt" IS NOT NULL)=$2
), page AS (
    SELECT * FROM visible ORDER BY "order","createdAt",id LIMIT $4 OFFSET $5
), items AS (
    SELECT to_jsonb(b) || jsonb_build_object('columns',coalesce((
        SELECT jsonb_agg(jsonb_build_object('id',c.id) || CASE WHEN $3 THEN jsonb_build_object('title',c.title) ELSE '{}'::jsonb END ORDER BY c."order",c.id)
        FROM board_columns c WHERE c.board_id=b.id AND c."deletedAt" IS NULL),'[]'),
        'tasksCount',(SELECT count(*) FROM tasks t JOIN board_columns c ON c.id=t.column_id
                     WHERE c.board_id=b.id AND c."deletedAt" IS NULL AND t.parent_task_id IS NULL AND ($2 OR t."deletedAt" IS NULL))) AS board,
        b."order",b."createdAt",b.id
    FROM page b
)
SELECT coalesce(jsonb_agg(board ORDER BY "order","createdAt",id),'[]'),(SELECT count(*) FROM visible) FROM items
