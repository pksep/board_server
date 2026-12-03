INSERT INTO users(initial,login,service_number,"createdAt","updatedAt") VALUES
('Gantt Owner','Gantt Owner','gantt-owner',now(),now()),('Gantt Outsider','Gantt Outsider','gantt-outsider',now(),now());
INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES ('Gantt QA','GNTAA',1,now(),now());
INSERT INTO boards(title,project_id,"order","createdAt","updatedAt") VALUES ('First',1,3,now(),now());
INSERT INTO board_columns(board_id,title,status,"order","createdAt","updatedAt") VALUES
(1,'queued','queued',2,now(),now()),(1,'in_progress','in_progress',0,now(),now()),(1,'completed','completed',1,now(),now());
INSERT INTO tasks(title,description,task_number,column_id,created_by_id,controller_ids,"order",start_date,due_date,"createdAt","updatedAt")
SELECT 'Root '||(id-1),'<p>Do not download this body for Gantt</p>',id,id,1,ARRAY[1],id-1,'2026-10-01','2026-10-04',now(),now() FROM board_columns ORDER BY id;
INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(1,1,now(),now()),(1,2,now(),now()),(2,2,now(),now());
INSERT INTO task_attachments(task_id,uploaded_by_id,file_name,object_name,mime_type,size,"createdAt","updatedAt") VALUES(1,1,'private-attachment.txt','gantt-qa/test-only.txt','text/plain',12,now(),now());
