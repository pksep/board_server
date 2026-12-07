WITH roots AS MATERIALIZED (
    SELECT t.id,t.task_number,t.title,t.priority,t.start_date,t.due_date,t.column_id,t.created_by_id,
           t.controller_ids,t.responsible_ids,t.time_norm_minutes,t."order",t."updatedAt",
           c.board_id, c.status, c.color, c."order" AS column_order, b."order" AS board_order, b."createdAt" AS board_created
    FROM tasks t JOIN board_columns c ON c.id=t.column_id AND c."deletedAt" IS NULL
    JOIN boards b ON b.id=c.board_id AND b."deletedAt" IS NULL
    WHERE t."deletedAt" IS NULL AND t.parent_task_id IS NULL AND b.project_id=$1
), assignments AS MATERIALIZED (
    SELECT a.task_id, bool_or(a.user_id=ANY($3::int[])) AS matches_user,
           bool_or(a.user_id<>$2) AS has_other,
           CASE WHEN NOT $4 THEN jsonb_agg(jsonb_build_object('userId',a.user_id) ORDER BY a.user_id,a.id) END AS people
    FROM task_assignees a
    WHERE a.task_id=ANY(ARRAY(SELECT id FROM roots)) AND (NOT $4 OR cardinality($3)>0)
    GROUP BY a.task_id
), selected AS (
    SELECT r.*, a.people FROM roots r LEFT JOIN assignments a ON a.task_id=r.id
    WHERE cardinality($3::int[])=0 OR a.matches_user OR ($2=ANY($3) AND r.created_by_id=$2 AND a.has_other)
)
SELECT jsonb_build_object('total',count(*),'items',CASE WHEN $4 THEN '[]'::jsonb ELSE coalesce(
    jsonb_agg(jsonb_build_object('id',s.id,'taskNumber',s.task_number,'title',s.title,'priority',s.priority,
        'startDate',s.start_date,'dueDate',s.due_date,'columnId',s.column_id,'boardId',s.board_id,'columnStatus',s.status,
        'columnColor',s.color,'createdById',s.created_by_id,'controllerIds',s.controller_ids,'responsibleIds',s.responsible_ids,
        'timeNormMinutes',s.time_norm_minutes,'order',s."order",'updatedAt',s."updatedAt",'assignees',coalesce(s.people,'[]'))
        ORDER BY s.board_order,s.board_created,s.board_id,s.column_order,s."order",s.id) FILTER (WHERE NOT $4),'[]') END)
FROM selected s
