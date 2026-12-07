INSERT INTO users(erp_id,login,initial,service_number,"createdAt","updatedAt") SELECT (98299+n)::text,'Activity '||label,'Activity '||label,'activity-'||label,now(),now() FROM unnest(ARRAY['owner','first','second','outsider']) WITH ORDINALITY AS u(label,n) ORDER BY n;
INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES('Activity QA','ACTA',1,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") SELECT 1,n,now(),now() FROM generate_series(1,3)n;
INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES('QA board',1,now(),now());
INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES('Queue',1,now(),now()),('Work',1,now(),now());
