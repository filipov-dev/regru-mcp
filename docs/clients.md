# Подключение к MCP-клиентам

## Claude Code

```sh
regru-mcp connect claude-code
```

Регистрирует `regru-mcp serve --profile claude-code` через `claude mcp add`.

## OpenAI Codex

```sh
regru-mcp connect codex
```

Записывает секцию `[mcp_servers.regru]` в `$CODEX_HOME/config.toml`:

```toml
[mcp_servers.regru]
command = "/opt/homebrew/bin/regru-mcp"
args = ["serve", "--profile", "codex"]
tool_timeout_sec = 90
```

> Параметр `tool_timeout_sec = 90` (или больше) рекомендуется задать в `config.toml`, чтобы при операциях изменения в `api.reg.ru` у вас было достаточно времени подтвердить действие в окне Touch ID.

## Перезапуск после смены настроек

После изменения уровня доступа, `allow_path` или `toolsets` в `regru-mcp ui` перезапустите MCP-клиент, чтобы новая конфигурация профиля вступила в силу.
