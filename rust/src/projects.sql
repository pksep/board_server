SELECT jsonb_build_object(
    'id',p.id,'createdById',p.created_by_id,'title',p.title,'prefix',p.prefix,
    'description',p.description,'taskCounter',p.task_counter,'taskPermissions',p.task_permissions,
    'showInProduction',p.show_in_production,'productionInProgressColumnIds',p.production_in_progress_column_ids,
    'attributesOwnerOnly',p.attributes_owner_only,'taskAttributeDefinitions',p.task_attribute_definitions,
    'createdAt',p."createdAt",'updatedAt',p."updatedAt",'deletedAt',p."deletedAt",
    'members',coalesce((SELECT jsonb_agg(jsonb_build_object('userId',m.user_id) ORDER BY m.user_id)
                        FROM project_members m WHERE m.project_id=p.id),'[]'),
    'tags',coalesce((SELECT jsonb_agg(jsonb_build_object('id',t.id,'label',t.label,'color',t.color,'description',t.description) ORDER BY t.id)
                    FROM project_tags t WHERE t.project_id=p.id AND t."deletedAt" IS NULL),'[]')
) || CASE WHEN $2::int IS NULL THEN jsonb_build_object('favorites',
        coalesce((SELECT jsonb_agg(jsonb_build_object('id',f.id)) FROM user_favorites f WHERE f.user_id=$1 AND f.project_id=p.id),'[]'))
    ELSE '{}'::jsonb END
FROM projects p
LEFT JOIN project_members mine ON mine.project_id=p.id AND mine.user_id=$1
WHERE p."deletedAt" IS NULL AND (mine.id IS NOT NULL OR p.created_by_id=$1) AND ($2 IS NULL OR p.id=$2)
ORDER BY mine."order" ASC NULLS LAST,p."createdAt" DESC,p.id
