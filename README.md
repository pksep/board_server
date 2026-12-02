# Сервер доски

Доски, колонки, задачи, вложения, права участников и обновления в реальном времени обслуживает один процесс `board-server`. Он также обрабатывает сообщения для производственного планирования. Данные хранятся в PostgreSQL, вложения в MinIO, обмен сообщениями между сервисами идёт через RabbitMQ.

## Запуск

```sh
docker compose up --build -d
```

Порт API по умолчанию 5000. Описание методов доступно по пути `/api/docs/`, машиночитаемое описание по `/api/docs-json`. Пользовательский интерфейс доски входит в ERP-клиент. Для входа нужны настроенные адреса ERP и сервиса авторизации. Пример настроек для Compose находится в `env/docker.env.example`.

Для запуска без контейнера задайте переменные подключения из `.env.example` и выполните `cargo run --locked --release`. Переменные процесса имеют приоритет. Путь к файлу настроек можно явно передать в `BOARD_ENV_FILE`. Docker-сборка поддерживает существующий аргумент `ENV_FILE` для поставок с файлом настроек.

## Обслуживание

```sh
board-server migrate status
board-server migrate up
board-server migrate down
board-server seed
board-server sync-users --url=https://erp.example/api/users/list/true/false --dry
board-server import-huly-board --projectId=1 --boardId=1 --hulyBoardId=source --dry
```

При старте сервер применяет ожидающие миграции. Команда `down` откатывает последнюю применённую миграцию. Параметры подключения для импорта и синхронизации задаются через окружение или аргументы команды.

[Порядок проверки перехода на Rust](docs/rust-migration.md) · [Настройка прокси и WebSocket](DEPLOYMENT.md) · [Инструменты MCP для проектов](doc/PROJECTS_MCP.md)
