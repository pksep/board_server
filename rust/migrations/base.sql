CREATE TYPE enum_tasks_priority AS ENUM ('', 'low', 'medium', 'high', 'urgent');
CREATE TYPE enum_tasks_approval_status AS ENUM ('', 'yes', 'no');

CREATE TABLE IF NOT EXISTS "users" (
    "id"  SERIAL UNIQUE ,
    "erp_id" VARCHAR(255) UNIQUE,
    "initial" VARCHAR(255) NOT NULL,
    "service_number" VARCHAR(255) NOT NULL UNIQUE,
    "login" VARCHAR(255) NOT NULL,
    "image" VARCHAR(255) DEFAULT NULL,
    "ban" BOOLEAN DEFAULT false,
    "role" VARCHAR(255) DEFAULT '-',
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "projects" (
    "id"  SERIAL ,
    "title" VARCHAR(255) NOT NULL,
    "prefix" VARCHAR(10) NOT NULL UNIQUE,
    "description" TEXT,
    "task_counter" INTEGER NOT NULL DEFAULT 0,
    "created_by_id" INTEGER NOT NULL REFERENCES "users" ("id") ON DELETE NO ACTION ON UPDATE CASCADE,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "deletedAt" TIMESTAMP WITH TIME ZONE, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "project_members" (
    "id"  SERIAL ,
    "project_id" INTEGER NOT NULL REFERENCES "projects" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "user_id" INTEGER NOT NULL REFERENCES "users" ("id") ON DELETE NO ACTION ON UPDATE CASCADE,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "user_favorites" (
    "id"  SERIAL ,
    "user_id" INTEGER NOT NULL REFERENCES "users" ("id") ON DELETE NO ACTION ON UPDATE CASCADE,
    "project_id" INTEGER NOT NULL REFERENCES "projects" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL, PRIMARY KEY ("id")
);

CREATE UNIQUE INDEX "user_favorites_user_id_project_id" ON "user_favorites" (
    "user_id",
    "project_id");

CREATE TABLE IF NOT EXISTS "project_tags" (
    "id"  SERIAL ,
    "project_id" INTEGER NOT NULL REFERENCES "projects" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "label" VARCHAR(255) NOT NULL,
    "color" VARCHAR(255) NOT NULL,
    "description" VARCHAR(255),
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "deletedAt" TIMESTAMP WITH TIME ZONE, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "boards" (
    "id"  SERIAL ,
    "project_id" INTEGER NOT NULL REFERENCES "projects" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "title" VARCHAR(255) NOT NULL,
    "start_date" TIMESTAMP WITH TIME ZONE,
    "end_date" TIMESTAMP WITH TIME ZONE,
    "order" INTEGER NOT NULL DEFAULT 0,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "deletedAt" TIMESTAMP WITH TIME ZONE, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "board_columns" (
    "id"  SERIAL ,
    "board_id" INTEGER NOT NULL REFERENCES "boards" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "title" VARCHAR(255) NOT NULL,
    "color" VARCHAR(255) DEFAULT NULL,
    "order" INTEGER NOT NULL DEFAULT 0,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "deletedAt" TIMESTAMP WITH TIME ZONE, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "tasks" (
    "id"  SERIAL ,
    "task_number" INTEGER NOT NULL,
    "title" VARCHAR(255) NOT NULL,
    "description" TEXT DEFAULT '',
    "priority" "public"."enum_tasks_priority" NOT NULL DEFAULT '',
    "approval_status" "public"."enum_tasks_approval_status" NOT NULL DEFAULT '',
    "due_date" TIMESTAMP WITH TIME ZONE,
    "column_id" INTEGER NOT NULL REFERENCES "board_columns" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "parent_task_id" INTEGER REFERENCES "tasks" ("id") ON DELETE SET NULL ON UPDATE CASCADE,
    "order" INTEGER NOT NULL DEFAULT 0,
    "created_by_id" INTEGER NOT NULL REFERENCES "users" ("id") ON DELETE NO ACTION ON UPDATE CASCADE,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "deletedAt" TIMESTAMP WITH TIME ZONE, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "task_assignees" (
    "id"  SERIAL ,
    "task_id" INTEGER NOT NULL REFERENCES "tasks" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "user_id" INTEGER NOT NULL REFERENCES "users" ("id") ON DELETE NO ACTION ON UPDATE CASCADE,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "task_tags" (
    "id"  SERIAL ,
    "task_id" INTEGER NOT NULL REFERENCES "tasks" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "project_tag_id" INTEGER NOT NULL REFERENCES "project_tags" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL, PRIMARY KEY ("id")
);

CREATE TABLE IF NOT EXISTS "task_attachments" (
    "id"  SERIAL ,
    "task_id" INTEGER NOT NULL REFERENCES "tasks" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
    "file_name" VARCHAR(255) NOT NULL,
    "object_name" VARCHAR(255) NOT NULL,
    "mime_type" VARCHAR(255) NOT NULL,
    "size" INTEGER NOT NULL,
    "uploaded_by_id" INTEGER NOT NULL REFERENCES "users" ("id") ON DELETE NO ACTION ON UPDATE CASCADE,
    "createdAt" TIMESTAMP WITH TIME ZONE NOT NULL,
    "updatedAt" TIMESTAMP WITH TIME ZONE NOT NULL, PRIMARY KEY ("id")
);
