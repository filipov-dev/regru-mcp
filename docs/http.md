# HTTP-режим и Docker

Обычно MCP-клиент сам запускает `regru-mcp serve` на машине агента через stdio. HTTP-режим (`serve --http-config <файл>`) нужен, когда у клиента нет локального бинарника (удалённый агент, веб-инструмент) или один сервер обслуживает нескольких клиентов.

Учётные данные REG.RU остаются на сервере и по сети не передаются. Клиенты приходят со своими токенами доступа к MCP (`Authorization: Bearer <токен>`); у каждого токена свой уровень доступа и наборы инструментов.

> [!IMPORTANT]
> В HTTP-режиме нет интерактивного подтверждения владельца (Touch ID / пароля macOS). Поэтому все серверные варианты HTTP-режима работают с *fail-closed* `UnavailablePresence`: через HTTP доступны **CloudVPS** (согласно `access` и `toolsets` токена) и операции чтения **REG.API v2**, а любые мутации `api.reg.ru/api/regru2` (включая `api_request`) отклоняются на барьере подтверждения.

## Как это устроено

- `POST /mcp` — Streamable HTTP без сессий: каждый запрос обрабатывается независимо, ответы в JSON. `GET /health` — проверка готовности без токена.
- Настройки задаются одним TOML-файлом при запуске. Неизвестное поле — ошибка запуска.
- Адрес по умолчанию — `127.0.0.1:8769` (`listen`), то есть только локальные подключения.
- Учётные данные REG.RU берутся либо из системного хранилища по `profile`, либо в контейнере из `credentials_file` с правами `0600` или `0400`.
- Клиент передаёт `Authorization: Bearer <токен доступа>`. Сервер хранит только SHA-256 токенов (`[[tokens]]`); отсутствие, неизвестный или короткий токен — HTTP `401`.
- Проверка `Host` (DNS rebinding) и `Origin` браузерных клиентов — несовпадение даёт HTTP `403`.
- Потолок прав `access` сервера ограничивает уровни всех токенов. Динамических наборов в HTTP-режиме нет.
- `save_to` работает только внутри каталогов `allow_path` из файла настроек; без `allow_path` запись локальных файлов отключена.

## Файл настроек

Скопируйте `http.example.toml` в `http.toml`:

```toml
listen = "127.0.0.1:8769"
allowed_hosts = ["regru.example.com"]
allowed_origins = ["http://localhost:6274"]
max_request_bytes = 1048576

# Вариант 1: профиль на хосте (ключ в системном хранилище, права ограничены профилем/одобрением)
profile = "default"
# Вариант 2: файл секрета для контейнера (`0600` или `0400`)
# credentials_file = "/run/secrets/regru-credentials"

access = "read"
# allow_path = ["/srv/regru-data"]
# toolsets = ["cloudvps_compute", "cloudvps_network", "regru_domains", "regru_dns"]
timeout = 60
max_response_bytes = 262144
log_level = "info"

[[tokens]]
name = "reader"
sha256 = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"

[[tokens]]
name = "cloudvps-ops"
sha256 = "60303ae22b998861bce3b28f33eec1be758a213c86c93c076dbe9f558c11c752"
access = "write"
toolsets = ["cloudvps_compute", "cloudvps_network", "regru_domains"]
```

Поля:

| Поле | Что задаёт | По умолчанию |
| --- | --- | --- |
| `listen` | Адрес `<IP>:<порт>`. | `127.0.0.1:8769` |
| `allowed_hosts` | Дополнительные значения `Host` (сверх loopback и `listen`). | нет |
| `allowed_origins` | Разрешённые `Origin` (`схема://хост[:порт]` или `:*`). Пусто — все `Origin` отклоняются. | нет |
| `max_request_bytes` | Максимум тела запроса `/mcp`, байты. | `1048576` |
| `profile` | Имя профиля с учётными данными в системном хранилище (не совмещается с `credentials_file`). | `default` |
| `credentials_file` | TOML-файл секрета с `cloudvps_token` и/или `[regru2]` (`username`/`password`), права `0600` или `0400`. | нет |
| `access` | Максимум прав сервера: `read`, `write`, `destructive`. | `read` |
| `allow_path` | Каталоги сервера для `save_to`. | нет (запись отключена) |
| `toolsets` | Наборы инструментов для токенов без собственного списка (`["all"]` включает и opt-in наборы). | default-enabled наборы |
| `[[tokens]]` | Доступ клиентов: `name`, `sha256`, опционально `access` и `toolsets`. | обязательно |

## Файл учётных данных (`credentials_file`)

В контейнере используйте TOML-файл секрета с правами `0600` или `0400` для владельца `10001`:

```toml
cloudvps_token = "your-cloudvps-bearer-token"

[regru2]
username = "ops@example.com"
password = "your-regru2-password"
```

Можно указать один контур или оба сразу. Сервер проверяет права открытого файла (`fstat`) до чтения.

## Запуск в Docker

В корне репозитория лежат `Dockerfile`, `compose.yaml` и `http.example.toml`:

```bash
cp http.example.toml http.toml
mkdir -p secrets
# Запишите secrets/credentials.toml, задайте владельца 10001 и права 0600
chmod 600 secrets/credentials.toml
TOKEN="$(openssl rand -hex 32)"
printf '%s' "$TOKEN" | sha256sum
# Впишите SHA-256 в http.toml
docker compose up --build -d
curl http://127.0.0.1:8769/health
```

Контейнер запускается от непривилегированного пользователя `10001`, с `read_only: true`, `cap_drop: [ALL]` и статическим musl-бинарником. На хосте порт публикуется только на `127.0.0.1`: для внешнего доступа ставьте перед ним reverse proxy с TLS и добавьте его имя в `allowed_hosts`.
