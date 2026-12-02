WITH selected AS (
    SELECT t.*, c.board_id, c.status, c.color, c."order" AS column_order, b."order" AS board_order, b."createdAt" AS board_created
    FROM tasks t JOIN board_columns c ON c.id=t.column_id AND c."deletedAt" IS NULL
    JOIN boards b ON b.id=c.board_id AND b."deletedAt" IS NULL
    WHERE t."deletedAt" IS NULL AND t.parent_task_id IS NULL AND b.project_id=$1
      AND (cardinality($3::int[])=0 OR EXISTS (SELECT FROM task_assignees a WHERE a.task_id=t.id
          AND (a.user_id=ANY($3) OR ($2=ANY($3) AND t.created_by_id=$2 AND a.user_id<>$2))))
)
SELECT jsonb_build_object('total',count(*),'items',CASE WHEN $4 THEN '[]'::jsonb ELSE coalesce(
    jsonb_agg(jsonb_build_object('id',s.id,'taskNumber',s.task_number,'title',s.title,'priority',s.priority,
        'startDate',s.start_date,'dueDate',s.due_date,'columnId',s.column_id,'boardId',s.board_id,'columnStatus',s.status,
        'columnColor',s.color,'createdById',s.created_by_id,'controllerIds',s.controller_ids,'responsibleIds',s.responsible_ids,
        'timeNormMinutes',s.time_norm_minutes,'order',s."order",'updatedAt',s."updatedAt",'assignees',coalesce((
            SELECT jsonb_agg(jsonb_build_object('userId',a.user_id) ORDER BY a.user_id,a.id)
            FROM task_assignees a WHERE a.task_id=s.id),'[]'))
        ORDER BY s.board_order,s.board_created,s.board_id,s.column_order,s."order",s.id) FILTER (WHERE NOT $4),'[]') END)
FROM selected s
