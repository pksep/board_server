WITH assignments AS (
    SELECT a.task_id,a.user_id,max(a.production_start_date) AS personal_start
    FROM task_assignees a GROUP BY a.task_id,a.user_id
), facts AS (
    SELECT CASE WHEN u.erp_id ~ '^[1-9][0-9]{0,9}$' THEN
        CASE WHEN u.erp_id::bigint<=2147483647 THEN u.erp_id::int END END AS "executorId",
        t.id AS "taskId",p.id AS "projectId",p.title AS "projectName",
        coalesce(a.personal_start,t.start_date) AS "startDate",t.due_date AS "dueDate",t.time_norm_minutes AS "timeNormMinutes"
    FROM assignments a JOIN users u ON u.id=a.user_id AND u.ban=false
    JOIN tasks t ON t.id=a.task_id AND t."deletedAt" IS NULL
    JOIN board_columns c ON c.id=t.column_id AND c."deletedAt" IS NULL
    JOIN boards b ON b.id=c.board_id AND b."deletedAt" IS NULL
    JOIN projects p ON p.id=b.project_id AND p."deletedAt" IS NULL
    WHERE EXISTS (SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=u.id)
      AND (NOT $5 OR p.show_in_production)
      AND CASE WHEN $5 AND cardinality(p.production_in_progress_column_ids)>0 THEN c.id=ANY(p.production_in_progress_column_ids)
          ELSE c.status IS NULL OR c.status NOT IN ('completed','in_review','archived') END
)
SELECT to_jsonb(f)||jsonb_build_object('isDebt',coalesce(f."startDate"<$4::text::timestamptz,false)) FROM facts f
WHERE "executorId" IS NOT NULL AND (cardinality($1::int[])=0 OR "executorId"=ANY($1))
AND (("startDate">=$2::text::timestamptz AND "startDate"<$3::text::timestamptz)
    OR ("dueDate">=$2::text::timestamptz AND "dueDate"<$3::text::timestamptz) OR "startDate"<$4::text::timestamptz)
AND ("timeNormMinutes">0 OR "startDate"<$4::text::timestamptz) ORDER BY "taskId","executorId"
