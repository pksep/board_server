INSERT INTO users(initial,login,service_number,"createdAt","updatedAt") VALUES
('Column owner','column-owner','column-status-owner',now(),now()),('Column outsider','column-outsider','column-status-outsider',now(),now());
INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES('Column status QA','COLAB',1,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,1,now(),now());
INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES('Column status board',1,now(),now());
INSERT INTO board_columns(board_id,title,color,"order","createdAt","updatedAt") VALUES(1,'Original column','#123456',0,now(),now());
