source AS (
    SELECT t.id,t.parent_task_id,t.column_id,t.start_date,t.due_date,t.time_norm_minutes,t.title,p.id AS project_id,p.title AS project_title,p.prefix,
        p.task_attribute_definitions,p.task_permissions,p.attributes_owner_only,b.id AS board_id,b.title AS board_title,
        c.status::text AS status,c.title AS column_title,
        -- NULL keeps all assignments when the project has no active column filter.
        CASE WHEN p.show_in_production AND cardinality(p.production_in_progress_column_ids)>0
            THEN c.id=ANY(p.production_in_progress_column_ids) END AS selected_for_production,
        rights.can_read
    FROM input CROSS JOIN tasks t JOIN board_columns c ON c.id=t.column_id AND c."deletedAt" IS NULL
    JOIN boards b ON b.id=c.board_id AND b."deletedAt" IS NULL JOIN projects p ON p.id=b.project_id AND p."deletedAt" IS NULL
    CROSS JOIN LATERAL (SELECT p.created_by_id=input.viewer OR EXISTS (SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=input.viewer) AS can_read) rights
    WHERE t."deletedAt" IS NULL AND CASE WHEN input.executor::text IS NOT NULL THEN EXISTS (
        SELECT FROM task_assignees a JOIN users e ON e.id=a.user_id AND e.ban=false AND e.erp_id=input.executor
        JOIN project_members m ON m.project_id=p.id AND m.user_id=e.id WHERE a.task_id=t.id)
        ELSE rights.can_read AND CASE WHEN input.assigned THEN EXISTS (SELECT FROM task_assignees a WHERE a.task_id=t.id AND a.user_id=input.viewer)
        ELSE t.created_by_id=input.viewer END END
), filtered AS (
    SELECT source.*, CASE input.sort_by::text
        WHEN 'startDate' THEN extract(epoch FROM start_date)
        WHEN 'dueDate' THEN extract(epoch FROM due_date)
        WHEN 'productionDelay' THEN CASE WHEN NOT input.ids_only AND start_date IS NOT NULL AND due_date IS NOT NULL
            AND time_norm_minutes > 0 AND coalesce(status,'') NOT IN ('completed','in_review','archived') THEN (
            -- Available working minutes between start and deadline, less the task's required effort.
            SELECT round(sum(direction * (workdays * 480 + CASE WHEN weekday <= 5 THEN
                least(greatest(clock_minutes - 300, 0), 300) + least(greatest(clock_minutes - 630, 0), 180)
                ELSE 0 END)) - time_norm_minutes)
            FROM (VALUES (start_date, -1), (due_date, 1)) AS endpoints(stamp, direction)
            CROSS JOIN LATERAL (SELECT date_trunc('milliseconds',stamp AT TIME ZONE 'UTC') AS utc_stamp) utc
            -- The shared calendar skips January 1-14 each year (exactly ten weekdays).
            CROSS JOIN LATERAL (SELECT greatest(utc_stamp,date_trunc('year',utc_stamp) + interval '14 days') AS moment) work
            CROSS JOIN LATERAL (SELECT extract(isodow FROM moment) AS weekday, extract(epoch FROM moment::time)/60 AS clock_minutes) clock
            CROSS JOIN LATERAL (SELECT floor((moment::date - date '2000-01-03') / 7.0) * 5
                + least(weekday - 1,5) - (extract(year FROM moment) - 2000) * 10 AS workdays) calendar
        ) END END AS sortdate
    FROM source CROSS JOIN input
    WHERE (input.executor IS NULL OR selected_for_production IS NOT FALSE)
        AND (cardinality(input.column_ids::int[])=0 OR column_id=ANY(input.column_ids)) AND (cardinality(input.statuses::text[])=0 OR status=ANY(input.statuses))
        AND (cardinality(input.project_ids::int[])=0 OR project_id=ANY(input.project_ids))
        AND (cardinality(input.assignee_ids::int[])=0 OR EXISTS (
            SELECT FROM task_assignees a WHERE a.task_id=source.id AND a.user_id=ANY(input.assignee_ids)))
        AND (input.search_term='' OR strpos(lower(title),lower(input.search_term))>0)
), page AS (
    SELECT filtered.* FROM filtered CROSS JOIN input WHERE NOT input.ids_only ORDER BY CASE WHEN input.descending THEN sortdate END DESC NULLS LAST,
        CASE WHEN NOT input.descending THEN sortdate END ASC NULLS LAST,id LIMIT (SELECT page_limit FROM input) OFFSET (SELECT page_offset FROM input)
), options AS (
    SELECT c.id AS column_id,c.title AS column_title,b.title AS board_title,p.id AS project_id,p.title AS project_title
    FROM input CROSS JOIN projects p JOIN boards b ON b.project_id=p.id JOIN board_columns c ON c.board_id=b.id
    WHERE input.with_options AND p."deletedAt" IS NULL AND b."deletedAt" IS NULL AND c."deletedAt" IS NULL
        AND (p.created_by_id=input.viewer OR EXISTS (SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=input.viewer))
), items AS (
    SELECT s.id,s.sortdate,jsonb_build_object('task',
        jsonb_build_object('id',t.id,'taskNumber',t.task_number,'title',t.title,'createdById',t.created_by_id,'controllerIds',t.controller_ids,
            'responsibleIds',t.responsible_ids,'timeNormMinutes',t.time_norm_minutes,'priority',t.priority,'approvalStatus',t.approval_status,
            'startDate',t.start_date,'dueDate',t.due_date,'columnId',t.column_id,'parentTaskId',t.parent_task_id,'order',t."order",
            'createdAt',t."createdAt",'updatedAt',t."updatedAt",'assignees',coalesce((
                SELECT jsonb_agg(jsonb_build_object('id',a.id,'taskId',a.task_id,'userId',a.user_id,'productionStartDate',a.production_start_date,
                    'createdAt',a."createdAt",'updatedAt',a."updatedAt",'user',jsonb_build_object('id',u.id,'login',u.login,'initial',u.initial,'image',u.image))
                    ORDER BY a.user_id,a.id) FROM task_assignees a JOIN users u ON u.id=a.user_id WHERE a.task_id=t.id),'[]'),
            'tags',coalesce((SELECT jsonb_agg(jsonb_build_object('id',a.id,'taskId',a.task_id,'projectTagId',a.project_tag_id,
                'createdAt',a."createdAt",'updatedAt',a."updatedAt",'projectTag',CASE WHEN tag.id IS NOT NULL THEN
                jsonb_build_object('id',tag.id,'label',tag.label,'description',tag.description,'color',tag.color) END) ORDER BY a.id)
                FROM task_tags a LEFT JOIN project_tags tag ON tag.id=a.project_tag_id AND tag."deletedAt" IS NULL WHERE a.task_id=t.id),'[]'))
        || CASE WHEN input.executor IS NOT NULL THEN jsonb_build_object('description',t.description,'linkedEntity',t.linked_entity,'customAttributeValues',t.custom_attribute_values) ELSE '{}' END,
        'projectId',s.project_id,'projectPrefix',s.prefix,'columnStatus',s.status,'subtaskCounter',
        (SELECT jsonb_build_object('total',count(*),'completed',count(*) FILTER(WHERE c.status='completed'))
            FROM tasks child JOIN board_columns c ON c.id=child.column_id AND c."deletedAt" IS NULL
            JOIN boards b ON b.id=c.board_id AND b."deletedAt" IS NULL JOIN projects p ON p.id=b.project_id AND p."deletedAt" IS NULL
            WHERE s.parent_task_id IS NULL AND child.parent_task_id=s.id AND child."deletedAt" IS NULL
            AND (p.created_by_id=input.viewer OR EXISTS(SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=input.viewer))))
        || CASE WHEN input.executor IS NOT NULL THEN jsonb_build_object('attributesOwnerOnly',s.attributes_owner_only,
            'isProductionInProgress',coalesce(s.selected_for_production,s.status IS NOT DISTINCT FROM 'in_progress'),
            'canReadTask',s.can_read,'displayContext',jsonb_build_object('projectTitle',s.project_title,'boardId',s.board_id,'boardTitle',s.board_title,
            'columnTitle',s.column_title,'taskAttributeDefinitions',s.task_attribute_definitions,'users',coalesce((
                SELECT jsonb_agg(jsonb_build_object('id',u.id,'login',u.login,'initial',u.initial,'image',u.image) ORDER BY u.id)
                FROM users u WHERE u.id=ANY(coalesce(t.controller_ids,ARRAY[t.created_by_id])) OR u.id=ANY(t.responsible_ids)
                    OR EXISTS(SELECT FROM task_assignees a WHERE a.task_id=t.id AND a.user_id=u.id)
                    OR EXISTS(SELECT FROM jsonb_each(coalesce(t.custom_attribute_values,'{}')) attr
                        CROSS JOIN LATERAL jsonb_array_elements_text(CASE WHEN jsonb_typeof(attr.value)='array' THEN attr.value ELSE '[]' END) v
                        WHERE v.value=u.id::text)),'[]'))
            || coalesce((SELECT jsonb_build_object('parentTask',jsonb_build_object('id',par.id,'title',par.title,'taskNumber',par.task_number,'parentTaskId',par.parent_task_id))
                FROM tasks par JOIN board_columns pc ON pc.id=par.column_id JOIN boards pb ON pb.id=pc.board_id AND pb.project_id=s.project_id
                WHERE par.id=t.parent_task_id AND par."deletedAt" IS NULL),'{}'))
            || CASE WHEN s.can_read THEN jsonb_build_object('taskPermissions',coalesce((
                SELECT v FROM jsonb_array_elements(s.task_permissions->'boards') v WHERE v->>'boardId'=s.board_id::text LIMIT 1),s.task_permissions)) ELSE '{}' END
            ELSE '{}' END AS item
    FROM input CROSS JOIN page s JOIN tasks t ON t.id=s.id
)
SELECT CASE WHEN input.ids_only THEN coalesce((SELECT jsonb_agg(id ORDER BY id) FROM filtered),'[]') ELSE
    jsonb_build_object('total',(SELECT count(*) FROM filtered),'items',coalesce((SELECT jsonb_agg(item
        ORDER BY CASE WHEN input.descending THEN sortdate END DESC NULLS LAST,CASE WHEN NOT input.descending THEN sortdate END ASC NULLS LAST,id) FROM items),'[]'))
    || CASE WHEN input.with_options THEN jsonb_build_object('columnOptions',coalesce((SELECT jsonb_agg(jsonb_build_object('id',column_id,'title',column_title,
        'boardTitle',board_title,'projectId',project_id,'projectTitle',project_title) ORDER BY project_title,board_title,column_title,column_id) FROM options),'[]')) ELSE '{}' END END FROM input
