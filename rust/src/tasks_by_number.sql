SELECT jsonb_build_object(
    'id',t.id,'taskNumber',t.task_number,'taskCode',p.prefix || '-' || t.task_number,
    'title',t.title,'createdByMe',t.created_by_id=$1,'parentTaskId',t.parent_task_id,
    'projectId',p.id,'projectTitle',p.title,'boardId',b.id,'boardTitle',b.title,
    'columnId',c.id,'columnTitle',c.title
)
FROM tasks t
JOIN board_columns c ON c.id=t.column_id AND c."deletedAt" IS NULL
JOIN boards b ON b.id=c.board_id AND b."deletedAt" IS NULL
JOIN projects p ON p.id=b.project_id AND p."deletedAt" IS NULL
WHERE t."deletedAt" IS NULL AND t.task_number=$2
    AND ($3::text IS NULL OR p.prefix=$3)
    AND (p.created_by_id=$1 OR EXISTS (
        SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=$1
    ))
ORDER BY p.prefix,t.id
LIMIT $4
