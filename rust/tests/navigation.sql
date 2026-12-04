INSERT INTO users (id,initial,login,service_number,"createdAt","updatedAt") VALUES (2,'Owner','owner','T2',now(),now());
SELECT setval(pg_get_serial_sequence('users','id'),2);
INSERT INTO projects (id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES
(10,'Owned','AAA',1,now(),now()),(11,'Member','BBB',2,now(),now()),(13,'Hidden','CCC',2,now(),now());
INSERT INTO project_members (project_id,user_id,"order","createdAt","updatedAt") VALUES
(10,1,1,now(),now()),(11,1,0,now(),now()),(11,2,0,now(),now());
INSERT INTO boards (id,project_id,title,"createdAt","updatedAt") VALUES (20,11,'Board',now(),now());
INSERT INTO board_columns (id,board_id,title,"createdAt","updatedAt") VALUES (30,20,'Work',now(),now());
INSERT INTO tasks (id,title,task_number,column_id,created_by_id,parent_task_id,"createdAt","updatedAt") VALUES
(50,'Task',1,30,2,NULL,now(),now()),(51,'Subtask',2,30,1,50,now(),now());
INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES (50,2,now(),now()),(50,1,now(),now());
