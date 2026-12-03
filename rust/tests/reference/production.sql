INSERT INTO users(initial,login,service_number,"createdAt","updatedAt") VALUES
('Production Owner','Production Owner','production-owner',now(),now()),('Production Member','Production Member','production-member',now(),now()),
('Production Outsider','Production Outsider','production-outsider',now(),now());
INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES('Existing production project','LEGACYPRD',1,now(),now());
ALTER TABLE projects DROP COLUMN show_in_production;
