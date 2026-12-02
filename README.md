<p align="center">
  <a href="http://nestjs.com/" target="blank"><img src="https://nestjs.com/img/logo_text.svg" width="320" alt="Nest Logo" /></a>
</p>

[circleci-image]: https://img.shields.io/circleci/build/github/nestjs/nest/master?token=abc123def456
[circleci-url]: https://circleci.com/gh/nestjs/nest

</p>

## Description

`board-server` is a NestJS service for board management: projects, boards, columns, tasks, subtasks, users, websocket events, and ERP synchronization.

[План перехода сервера доски на Rust и проверка первого обработчика](docs/rust-migration.md).

## Авторизация через SEP Auth

После развёртывания SEP Auth с audience `board` задайте на сервере доски
`AUTH_SERVICE_URL=http://sep-auth:8080` (если оба сервиса в одном Kubernetes
namespace). Для другого namespace используйте
`http://sep-auth.<auth-namespace>.svc.cluster.local:8080`. Локально из Docker
значением может быть `http://host.docker.internal:8085`. Перезапустите Board
после изменения env. `ERP_API_URL` остаётся нужен для проверки старых ERP-токенов,
а `PRIVATE_KEY` — для режима без `AUTH_SERVICE_URL`.

В этом режиме HTTP API и WebSocket `/board` берут `access_token` из cookie ERP.
HTTP API также принимает Bearer-токен. Новые RS256-токены проверяются напрямую
через SEP Auth `/auth/introspect` с audience `board`; старые ERP-токены — через
ERP `/api/auth/check`. Пользователь сопоставляется с локальной записью Board по
`erpId` (или по табельному номеру, если `erpId` ещё не заполнен) и обновляется
только при изменении полей. SSE-маршруты также требуют общий токен. `board_token` больше не
выдаётся и не используется как обход общей сессии; если такая cookie есть,
HTTP-ответ удаляет её. Токены, выданные до добавления audience `board`, нужно
обновить через refresh или новый вход.

Порядок включения: обновить и проверить `/ready` Go-сервиса, затем развернуть
Board с `AUTH_SERVICE_URL`, выполнить login/refresh в ERP и проверить REST API,
WebSocket, logout и блокировку пользователя. Уже открытый WebSocket повторно
проверяется только после переподключения. Без `AUTH_SERVICE_URL` прежний режим
с локальным `board_token` сохраняется; если убрать переменную для отката,
пользователям может потребоваться повторный вход.

## Синхронизация пользователей ERP

### Чтение времени для недельного отчёта

`GET /api/tasks/time-report?start=<ISO>&end=<ISO>` читает существующие
`task_time_entries` за период не более 32 дней. Начало включительно, конец
не включается. `limit` ограничен 500, `beforeId` продолжает чтение без
повторения записей. Автор определяется сохранённым `user_id`, а не текущим
исполнителем или владельцем задачи. ERP ID возвращается отдельно от Board ID.

`ProjectAccessService.getReadableProjectIds` сохраняет правило владельца
или участника проекта. Время архивированной задачи остаётся доступным,
как в её истории; архивированный проект в отчёт не попадает. Запись времени
и производственные отметки не меняются. Клиент объединяет этот ответ с
существующим `/api/marks/resultworks`, используя фактическое `execution_time`
без повторного умножения на количество. Проверка настоящей PostgreSQL,
HTTP-валидации, прав и границ периода: `task-time-report.integration.spec.ts`.

### Пополнение справочника сотрудников

При чтении `/api/users/list` сервер доски сверяет справочник с ERP
`/api/users/list/true/false` по текущему `access_token` пользователя. Поэтому
действующие сотрудники, созданные до подключения доски, доступны для выбора
без предварительного входа. Нужен существующий `ERP_API_URL`, дополнительных
паролей или служебных прав не требуется.

Сверка использует тот же обработчик сопоставления, что `user.create`, но
добавляет только отсутствующие записи. Она не меняет существующие Board ID,
профили, роли, блокировки, участников проектов и назначения. Новая запись
не даёт сотруднику доступ ко всем проектам. События ERP продолжают обновлять
профиль и блокировку штатным способом.

Успешный снимок используется одну минуту, одновременные запросы объединяются.
При недоступности ERP остаётся доступен сохранённый справочник доски, а
следующее чтение повторяет сверку. В журнал записывается предупреждение без
токена и тела ответа. Неоднозначные или некорректные ответы проверяются до
первой записи. Запрос отключает прикладное сжатие ERP заголовком
`compress: no-compress` и запрещает перенаправления с учётными данными.

Регрессии: `user-directory.spec.ts`, `user-sync-create.spec.ts` и HTTP-сценарий
в `account-switch.integration.spec.ts`. Последний проверяет сотрудника без
предыдущего входа, настоящий Board ID, отсутствие автоматического членства
в проектах и повторное чтение без дубликатов в изолированной PostgreSQL.

`user.create` и проверка access-токена сопоставляют запись Board по `erpId` и табельному номеру
(`serviceNumber`). Если существующая запись найдена по табельному номеру,
обработчик обновляет её `erpId`, сохраняя Board ID и связи с задачами. Повторное
событие не создаёт пользователя и не выполняет лишний `UPDATE`. При гонке
`INSERT` обработчик делает только одну повторную попытку чтения.

Для очереди `BOARD_USER_EVENTS_QUEUE` (по умолчанию
`board-service.user-events`) **до развёртывания этой версии** нужно настроить
RabbitMQ dead-letter policy и долговечную DLQ. Ошибки обработки теперь приводят
к `NACK` без повторной постановки: это останавливает бесконечный цикл, но без
DLQ RabbitMQ удалит ошибочное сообщение. Политика позволяет сохранить событие
для анализа и повторной отправки после исправления данных. Если два разных
пользователя Board одновременно совпадают с `erpId` и `serviceNumber` события,
обработчик не объединяет их автоматически — такое сообщение попадёт в DLQ и
потребует ручной сверки.

Если после выкладки понадобится разовая сверка stage, сначала запускайте
`bun run sync:users -- --url=<ERP_USERS_URL> --dry`. Скрипт теперь сверяет
пользователей без отдельного запроса к Board БД на каждого человека и выводит
число конфликтов; при конфликтах он завершается с кодом `1` и не пытается
автоматически объединять разные Board ID. После проверки повторите без `--dry`.

## Installation

```bash
$ bun install
$ cp .env.docker.example .env
$ docker compose --env-file .env -f docker-compose.yml up -d
```

Сборка контейнера приложения выполняется прямо из каталога `board_server`.

Используйте:

```bash
$ bun run docker:build
```

Эквивалентная ручная команда:

```bash
$ docker build -f Dockerfile -t board-server:local .
```

Вместо docker можно использовать и другие менеджеры контейнеров, такие как [podman](https://podman.io) или [nerdctl](https://github.com/containerd/nerdctl)

При инициализации (Если база данных абсолютли пустая), необходимо выполнить сидирования в строгом порядке.
Семена и описание определны в файле app-init.service.ts.
Важно, должен быть установлен модуль sequelize глобально.

```bash
$ bun run init
```

## Running the app

```bash
# development
$ bun run start

# watch mode
$ bun run start:dev

# production mode
$ bun run start:prod
```

## Postman

You can use the button to start a collection based on the SEP ERP server APIs

[<img src="https://run.pstmn.io/button.svg" alt="Run In Postman" style="width: 128px; height: 32px;">](https://app.getpostman.com/run-collection/31775278-1bc760a8-584c-4c65-90d9-4539722ddc5f?action=collection%2Ffork&source=rip_markdown&collection-url=entityId%3D31775278-1bc760a8-584c-4c65-90d9-4539722ddc5f%26entityType%3Dcollection%26workspaceId%3D3c3fd690-ce25-4668-8282-b7973fa7d803)

## Описание

```bash
# Для генерации документации проекта
$ bun run docs
```

## Code Style

1. Controller

- Контроллер должен иметь название соответствующее функции к которой он обращается в Сервисе.
  Предварительно необходимо установить:
  Postgres - последнюю версию
  NodeJS - 20 версия

## Code Style Git

Правило работы с задачами:
Новая задача в youtrack = новая ветка в репрозитории
ветка должна называться по номеру задачи.

Правило написания коммита: #НазваниеПроекта-НомерЗадачи здесь описываем что мы делали в коде, понятным языком
Например:

```
#SEP-1123 Оптимизировал SQL запрос на 100ms
```

Коммит должен относиться к конкретной задаче и выполнять конкретное действие необходимое для выполнения задачи.
Язык написания коммита желательно использовать Английский, но можно Русский

## Testing

Для запуска юнит тестов:

```
bun run test:unit
```

Для запуска тестов контроллеров:

```
bun run test:e2e
```

`test:e2e` запускает интеграционные проверки Board: HTTP API, права, архив,
историю задач, сроки, Гант и отчёт времени. Для сценариев PostgreSQL задайте
`BOARD_ARCHIVE_TEST_DATABASE_URL` с именем отдельной базы `board_archive_test_*`;
тесты создают в ней таблицы и записи. Для проверки доставки WebSocket между
экземплярами задайте `REDIS_TEST_URL` отдельного тестового Redis. Без этих
переменных соответствующие сценарии пропускаются. Устаревшая ERP E2E-точка
входа не используется.

Для запуска всех тестов:

```
bun run test
```

## Migrations

Для запуска миграций

```
bun run migrate:up
bun run migrate:down
bun run migrate:status
```

Также есть возможность указать конкретную миграцию:

```
pnpm run migrate:up -- --name=***
```

Миграции должны храниться в папке с текущей датой их создания, путь до миграции должен выглядеть так: 
```
migrations/YYYY/DD.MM.YYYY/HASH-CustomNameMigration.js
```

день в названии папки - крайний перед сдачей задачи. 
Сгенерировать миграцию к определенной папке можно так, если у sequelize установлен глобально: 
```
sequelize migration:generate --name delete-old-field-detal-mass-zag --migrations-path ./migrations/2024/25.03.2024/
```

Если локально в проекте:

```
bunx sequelize-cli migration:generate --name delete-old-field-detal-mass-zag --migrations-path ./migrations/2024/2
```
