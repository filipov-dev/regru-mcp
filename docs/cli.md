# CLI `regru-mcp`

- `regru-mcp serve [--profile <имя>]` — запуск MCP-сервера поверх `stdio`. Флагов доступа у `serve` нет: все настройки профиля задаются через `regru-mcp ui`.
- `regru-mcp serve --http-config <файл>` — запуск MCP-сервера поверх stateless Streamable HTTP (`POST /mcp`, `GET /health`, по умолчанию `127.0.0.1:8769`). Подробнее: [HTTP-режим и Docker](http.md).
- `regru-mcp connect <claude-code|codex> [--profile <имя>] [--scope user|project] [-y] [--skip-check]` — сохранение учётных данных (если их ещё нет) и регистрация команды `serve --profile <имя>` в клиенте.
- `regru-mcp auth login [--profile <имя>] [--contour both|cloudvps|regru2] [--skip-check]` — ввод и проверка учётных данных. При обновлении одного контура данные второго контура в профиле сохраняются.
- `regru-mcp auth status [--profile <имя>]` — статус учётных данных (без значений), эффективный уровень доступа, наборы инструментов и статус барьера `REG.API v2`.
- `regru-mcp auth logout [--profile <имя>] [--forget]` — удаление учётных данных; `--forget` также удаляет профиль из `profiles.toml` и одобрение в Keychain.
- `regru-mcp ui` — интерактивный TUI для настройки прав, `allow_path`, наборов инструментов, лимитов, проверки подключений и запуска инструментов.
- `regru-mcp call [--profile <имя>] [<инструмент> k=v ...]` — вызов инструментов из консоли.
- `regru-mcp toolsets` — таблица всех наборов инструментов.
