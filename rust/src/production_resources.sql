SELECT DISTINCT executor.erp_id::integer AS resource_id
FROM task_assignees AS assignment
JOIN users AS executor ON executor.id = assignment.user_id
JOIN tasks AS task ON task.id = assignment.task_id
JOIN board_columns AS col ON col.id = task.column_id
JOIN boards AS board ON board.id = col.board_id
JOIN projects AS project ON project.id = board.project_id
JOIN project_members AS member
  ON member.project_id = project.id AND member.user_id = executor.id
WHERE task."deletedAt" IS NULL AND col."deletedAt" IS NULL
  AND board."deletedAt" IS NULL AND project."deletedAt" IS NULL
  AND task.time_norm_minutes > 0 AND executor.ban = false
  AND CASE WHEN executor.erp_id ~ '^[1-9][0-9]{0,9}$'
           THEN executor.erp_id::bigint <= 2147483647 ELSE false END
  AND CASE WHEN project.show_in_production AND cardinality(project.production_in_progress_column_ids) > 0
           THEN col.id = ANY(project.production_in_progress_column_ids)
           ELSE col.status IS NOT DISTINCT FROM 'in_progress' END
ORDER BY resource_id
