WITH roots(id,position) AS (
    SELECT * FROM unnest($1::integer[]) WITH ORDINALITY
), cards AS (
    SELECT id,position,true AS is_root FROM roots
    UNION ALL
    SELECT t.id,roots.position,false FROM roots JOIN tasks t ON t.parent_task_id=roots.id
    JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id
    WHERE b.project_id=$4 AND ($3 OR (t."deletedAt" IS NOT NULL)=$2)
)
    SELECT cards.is_root,c.description,
        jsonb_build_object('id',c.id,'createdById',c.created_by_id,'controllerIds',c.controller_ids,
            'responsibleIds',c.responsible_ids,'timeNormMinutes',c.time_norm_minutes,'taskNumber',c.task_number,
            'title',c.title,'priority',c.priority,'approvalStatus',c.approval_status,
            'dueDate',c.due_date,'startDate',c.start_date,'customAttributeValues',c.custom_attribute_values,
            'linkedEntity',c.linked_entity,'parentTaskId',c.parent_task_id,'columnId',c.column_id,'order',c."order",
            'deletedAt',c."deletedAt",'updatedAt',c."updatedAt",
            'assignees',coalesce((
                SELECT jsonb_agg(jsonb_build_object('id',a.id,'taskId',c.id,'userId',a.user_id,
                    'productionStartDate',a.production_start_date,'createdAt',a."createdAt",'updatedAt',a."updatedAt",
                    'user',CASE WHEN u.id IS NOT NULL THEN jsonb_build_object('id',u.id,'login',u.login,'initial',u.initial)
                        || CASE WHEN cards.is_root THEN jsonb_build_object('image',u.image) ELSE '{}'::jsonb END END)
                    ORDER BY a.user_id,a.id)
                FROM task_assignees a LEFT JOIN users u ON u.id=a.user_id WHERE a.task_id=c.id),'[]'),
            'tags',coalesce((
                SELECT jsonb_agg(jsonb_build_object('id',a.id,'taskId',c.id,'projectTagId',a.project_tag_id,
                    'createdAt',a."createdAt",'updatedAt',a."updatedAt",
                    'projectTag',CASE WHEN tag.id IS NOT NULL THEN jsonb_build_object('id',tag.id,'label',tag.label,'color',tag.color)
                        || CASE WHEN cards.is_root THEN jsonb_build_object('description',tag.description) ELSE '{}'::jsonb END END)
                    ORDER BY a.id)
                FROM task_tags a LEFT JOIN project_tags tag ON tag.id=a.project_tag_id AND tag."deletedAt" IS NULL
                WHERE a.task_id=c.id),'[]')
        ) || CASE WHEN cards.is_root THEN jsonb_build_object('createdAt',c."createdAt",'startDateRevision',c.start_date_revision,
            'attachments',coalesce((
                SELECT jsonb_agg(jsonb_build_object('id',a.id,'fileName',a.file_name,'objectName',a.object_name,'mimeType',a.mime_type,'size',a.size) ORDER BY a.id)
                FROM task_attachments a WHERE a.task_id=c.id),'[]'))
        ELSE '{}'::jsonb END AS card
    FROM cards JOIN tasks c ON c.id=cards.id
    ORDER BY cards.position,cards.is_root DESC,c."order",c.id
