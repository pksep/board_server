WITH RECURSIVE roots AS (
    SELECT t.id,t.parent_task_id,t."order" FROM tasks t WHERE t.column_id=$1
    AND ($3 OR (t."deletedAt" IS NOT NULL)=$2) AND ($4 OR t.parent_task_id IS NULL)
), candidates(root,id) AS (
    SELECT id,id FROM roots
    UNION
    SELECT k.root,t.id FROM candidates k JOIN tasks t ON t.parent_task_id=k.id AND t."deletedAt" IS NULL
    JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id AND b.project_id=$15
    WHERE $5 AND NOT $4
), matches AS (
    SELECT r.* FROM roots r WHERE
    ($6='' OR EXISTS (SELECT FROM tasks t WHERE t.column_id=$1 AND ($3 OR (t."deletedAt" IS NOT NULL)=$2)
       AND (CASE WHEN $4 THEN t.id ELSE coalesce(t.parent_task_id,t.id) END)=r.id
       AND (t.title ILIKE '%'||$6||'%' OR t.description ILIKE '%'||$6||'%' OR t.task_number=$7)))
    AND EXISTS (SELECT FROM candidates k JOIN tasks t ON t.id=k.id WHERE k.root=r.id
        AND (cardinality($8::int[])=0 OR EXISTS(SELECT FROM task_assignees a WHERE a.task_id=t.id AND a.user_id=ANY($8)))
        AND (cardinality($9::int[])=0 OR t.created_by_id=ANY($9))
        AND (cardinality($10::text[])=0 OR t.priority::text=ANY($10))
        AND (cardinality($11::int[])=0 OR EXISTS(SELECT FROM task_tags a WHERE a.task_id=t.id AND a.project_tag_id=ANY($11)))
        AND ($12::text IS NULL OR t.start_date>=$12::text::timestamptz) AND ($13::text IS NULL OR t.start_date<=$13::text::timestamptz)
        AND ($14::text IS NULL OR t.due_date>=$14::text::timestamptz) AND ($16::text IS NULL OR t.due_date<=$16::text::timestamptz))
)
SELECT count(*)::bigint,count(*) FILTER(WHERE parent_task_id IS NULL)::bigint,
    ARRAY(SELECT id FROM matches ORDER BY "order",id LIMIT $17 OFFSET $18) FROM matches
