CREATE TABLE projects (id integer PRIMARY KEY, show_in_production boolean,
    production_in_progress_column_ids integer[], "deletedAt" timestamptz);
CREATE TABLE boards (id integer PRIMARY KEY, project_id integer, "deletedAt" timestamptz);
CREATE TABLE board_columns (id integer PRIMARY KEY, board_id integer, status text, "deletedAt" timestamptz);
CREATE TABLE tasks (id integer PRIMARY KEY, column_id integer, time_norm_minutes integer, "deletedAt" timestamptz);
CREATE TABLE users (id integer PRIMARY KEY, erp_id text, ban boolean);
CREATE TABLE project_members (project_id integer, user_id integer);
CREATE TABLE task_assignees (task_id integer, user_id integer, production_start_date timestamptz);

INSERT INTO projects VALUES (1, true, '{11}', NULL);
INSERT INTO boards VALUES (5, 1, NULL);
INSERT INTO board_columns VALUES (11, 5, 'todo', NULL), (12, 5, 'in_progress', NULL);
INSERT INTO tasks VALUES (21, 11, 10, NULL), (22, 11, 0, NULL), (23, 12, 15, NULL), (24, 11, 8, NULL);
INSERT INTO users VALUES (1,'45',false), (2,'8',false), (3,'9',false), (4,'9999999999',false),
    (5,'unmapped',false), (6,'11',true), (7,'12',false), (8,'13',false), (9,'42',false),
    (10,NULL,false), (11,'012',false), (12,'2147483647',false);
INSERT INTO project_members SELECT 1, id FROM users WHERE id <> 7;
INSERT INTO task_assignees (task_id, user_id) VALUES (21,1), (24,1), (21,2), (22,3), (21,4),
    (21,5), (21,6), (21,7), (23,8), (21,10), (21,11), (21,12);
