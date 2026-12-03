INSERT INTO users(initial,login,service_number,"createdAt","updatedAt") VALUES('Owner','Owner','archive-owner',now(),now()),('Outsider','Outsider','archive-outsider',now(),now());
INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES('Archive QA','ARCAA',1,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,1,now(),now());
INSERT INTO boards(title,project_id,"order","createdAt","updatedAt") VALUES('Original board',1,3,now(),now());
INSERT INTO board_columns(board_id,title,"order",color,"createdAt","updatedAt") VALUES(1,'First',0,'#548CF6',now(),now()),(1,'Second',1,'#548CF6',now(),now());
INSERT INTO tasks(title,description,task_number,column_id,parent_task_id,created_by_id,custom_attribute_values,"order","createdAt","updatedAt","deletedAt") VALUES
('Root archive task','<p>Original text</p>',1,1,NULL,1,'{"score":123}',7,now(),now(),NULL),
('Child archive task','',2,2,1,1,'{}',9,now(),now(),NULL),('Already archived','',3,1,NULL,1,'{}',0,now(),now(),now());
INSERT INTO project_tags(project_id,label,color,"createdAt","updatedAt") VALUES(1,'QA','#548CF6',now(),now());
INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(1,1,now(),now());
INSERT INTO task_tags(task_id,project_tag_id,"createdAt","updatedAt") VALUES(1,1,now(),now());
INSERT INTO task_attachments(task_id,uploaded_by_id,file_name,object_name,mime_type,size,"createdAt","updatedAt") VALUES(1,1,'qa.txt','qa/test-only.txt','text/plain',12,now(),now());
