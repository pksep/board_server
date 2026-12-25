# Projects MCP

Board предоставляет stateless Streamable HTTP endpoint:

```text
POST /mcp/projects
```

Endpoint принимает только ERP Bearer token с audience, равным каноническому
URL ресурса (`https://board.example.ru/mcp/projects`), и одним или несколькими
scopes:

- `projects:read`
- `projects:create`
- `projects:update`
- `projects:members`
- `projects:delete`

Scopes относятся ко всему дереву проекта:

- `projects:read` — проекты, доски, колонки, задачи, подзадачи, теги,
  участники и комментарии;
- `projects:create` — создание нового проекта;
- `projects:update` — изменение проекта и участников рабочего дерева:
  создание/изменение/сортировка досок и колонок, создание/изменение/
  перемещение задач и создание комментариев;
- `projects:members` — замена состава участников;
- `projects:delete` — soft delete проекта, доски, колонки или задачи.

## Tools

Проекты:

- `projects_list`, `projects_get`, `projects_create`, `projects_update`,
  `projects_delete`;
- `project_members_list`, `project_members_update`;
- `project_boards_list`, `project_tags_list`.

Доски и колонки:

- `boards_get`, `boards_create`, `boards_update`, `boards_reorder`,
  `boards_delete`;
- `board_columns_list`, `columns_get`, `columns_create`, `columns_update`,
  `columns_reorder`, `columns_delete`.

Задачи:

- `board_tasks_list`, `column_tasks_list`, `tasks_get`
- `tasks_by_number_list` ищет задачи и подзадачи по видимому номеру `TEST-1108` или `1108` в доступных активных проектах. Возвращает до 20 совпадений с проектом, доской и колонкой. Если `hasMore` равен `true` или совпадений несколько, уточните префикс проекта. Для чтения карточки передайте в `tasks_get` поле `id` найденной задачи.
- `tasks_create`, `tasks_update`, `tasks_move`, `tasks_delete`;
- `task_subtasks_list`, `subtasks_create`;
- `task_comments_list`, `task_comments_create`.

`tasks_move` перемещает верхнеуровневую задачу вместе с иерархией подзадач.
`tasks_update` принимает `parentTaskId: null`, чтобы открепить подзадачу.
`task_comments_create` создаёт корневой комментарий либо reply, если переданы
`threadId` и, при необходимости, `answerCommentId`.

## Получение токена

Стандартный клиент получает токен через OAuth 2.1 Authorization Code + PKCE.
ERP публикует authorization-server metadata по адресу:

```text
/.well-known/oauth-authorization-server
```

OAuth-клиент должен быть заранее зарегистрирован в
`MCP_OAUTH_CLIENTS_JSON`. Параметр `resource` в authorization и token
requests должен совпадать с `MCP_PROJECTS_AUDIENCE`.

Для ручной диагностики пользователь с активной ERP-сессией может получить
токен через внутренний session endpoint:

```bash
curl -X POST https://erp.example.ru/api/auth/mcp/projects/session-token \
  --cookie "access_token=<ERP_ACCESS_TOKEN>" \
  -H "Content-Type: application/json" \
  -d '{
    "client_id": "codex",
    "scope": "projects:read projects:create projects:update projects:members"
  }'
```

Полученный `access_token` передаётся MCP-клиентом:

```text
Authorization: Bearer <MCP_ACCESS_TOKEN>
```

OAuth protected-resource metadata опубликованы по адресу:

```text
/.well-known/oauth-protected-resource/mcp/projects
```

## Write-операции

Каждый write-tool требует `idempotencyKey` длиной от 8 до 128 символов.
Повторный вызов с тем же ключом возвращает сохранённый результат и не
создаёт дубликат. Повторное использование ключа с другими параметрами
отклоняется. Операции сохраняются в `mcp_project_operations` вместе с
actor, client, project, action и результатом.

`projects_delete`, `boards_delete`, `columns_delete` и `tasks_delete`
дополнительно требуют `confirm: true` и выполняют soft delete.

Комментарии хранятся в существующем ERP comments/thread контуре. Board сначала
проверяет объектный доступ к задаче, затем пересылает исходный короткоживущий
MCP Bearer token только в `/api/comments`. ERP принимает такой token на этом
маршруте только с корректным audience и требуемым `projects:read`,
`projects:update` или `projects:delete`; token не записывается в MCP operation
audit.

## Конфигурация Board

```dotenv
ERP_API_URL=https://erp.example.ru
MCP_PROJECTS_AUDIENCE=https://board.example.ru/mcp/projects
MCP_PROJECTS_RESOURCE_URL=https://board.example.ru/mcp/projects
# Опционально; по умолчанию ERP_API_URL + /api/auth/check
MCP_PROJECTS_INTROSPECTION_URL=
# Публичный URL ERP; используется в OAuth metadata
MCP_AUTH_ISSUER=https://erp.example.ru
```

## Конфигурация ERP

```dotenv
MCP_PROJECTS_AUDIENCE=https://board.example.ru/mcp/projects
MCP_PROJECTS_TOKEN_TTL=15m
MCP_AUTH_ISSUER=https://erp.example.ru
MCP_OAUTH_CLIENTS_JSON=[{"clientId":"codex","redirectUris":["http://127.0.0.1:1455/callback"]}]
```
