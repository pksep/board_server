WITH page AS MATERIALIZED (
    SELECT e.*,u.login,u.initial,u.image,u.erp_id,u.service_number,
        t.title AS task_title,t.task_number,t.time_norm_minutes,c.status AS column_status,
        p.id AS project_id,p.title AS project_title,p.prefix
    FROM task_time_entries e JOIN users u ON u.id=e.user_id
    LEFT JOIN tasks t ON t.id=e.task_id LEFT JOIN board_columns c ON c.id=t.column_id
    LEFT JOIN boards b ON b.id=c.board_id LEFT JOIN projects p ON p.id=b.project_id
    WHERE (e.task_id IS NULL)=$6 AND e."createdAt">=$2::text::timestamptz AND e."createdAt"<$3::text::timestamptz
      AND ($4::bigint IS NULL OR e.id<$4) AND ($6 OR (p."deletedAt" IS NULL AND (p.created_by_id=$1 OR
        EXISTS(SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=$1))))
    ORDER BY e.id DESC LIMIT $5
), totals AS (
    SELECT e.task_id,sum(e.duration_minutes) AS total FROM task_time_entries e
    JOIN (SELECT DISTINCT task_id FROM page WHERE task_id IS NOT NULL) p USING(task_id) GROUP BY e.task_id
)
SELECT jsonb_build_object('id',e.id,'taskId',e.task_id,'userId',e.user_id,'createdById',e.created_by_id,
    'durationMinutes',e.duration_minutes,'comment',e.comment,'createdAt',e."createdAt",'erpUserId',e.erp_id,
    'serviceNumber',e.service_number,'actor',jsonb_build_object('id',e.user_id,'initial',e.initial,'login',e.login,'image',e.image))
    || CASE WHEN $6 THEN '{}'::jsonb ELSE jsonb_build_object('taskTitle',task_title,'taskNumber',task_number,'projectId',project_id,
    'projectTitle',project_title,'projectPrefix',prefix,'timeNormMinutes',time_norm_minutes,'taskTotalMinutes',totals.total,
    'columnStatus',CASE WHEN column_status='in_review' THEN 'completed' ELSE column_status END) END
FROM page e LEFT JOIN totals ON totals.task_id=e.task_id ORDER BY e.id DESC
