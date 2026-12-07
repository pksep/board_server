INSERT INTO users(initial,login,service_number,"createdAt","updatedAt") VALUES
('Date Owner','Date Owner','date-owner',now(),now()),
('Date Outsider','Date Outsider','date-outsider',now(),now()),
('Date second executor','Date second executor','date-second-executor',now(),now());
INSERT INTO projects(title,prefix,created_by_id,task_counter,"createdAt","updatedAt")
VALUES('Date order QA','DTAAB',1,1,now(),now());
INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES('Date order board',1,now(),now());
INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES('Date order column',1,now(),now());
INSERT INTO tasks(title,task_number,column_id,created_by_id,controller_ids,start_date,due_date,"createdAt","updatedAt")
VALUES('Existing task',1,1,1,ARRAY[1],'2026-10-10T00:00:00Z','2026-10-20T00:00:00Z',now(),now());
