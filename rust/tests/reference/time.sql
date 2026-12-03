INSERT INTO users(erp_id,initial,login,service_number,role,"createdAt","updatedAt") VALUES
('88001','TO','Time owner','time-owner','-',now(),now()),('88002','TM','Time member','time-member','-',now(),now()),
('88003','TX','Time outsider','time-outsider','admin',now(),now());
INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES('Time reporting','QATIME',1,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,2,now(),now());
INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES('Time board',1,now(),now());
INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES('Time column',1,now(),now());
INSERT INTO tasks(title,task_number,column_id,created_by_id,"createdAt","updatedAt") VALUES('Persisted time',1,1,1,now(),now());
INSERT INTO task_time_entries(task_id,user_id,duration_minutes,"createdAt") VALUES
(1,2,20,'2026-10-18T21:00:00Z'),(1,2,40,'2026-10-20T10:00:00Z'),(1,2,90,'2026-10-25T21:00:00Z');
