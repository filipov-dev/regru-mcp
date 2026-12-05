# regru-mcp

MCP-сервер и CLI для двух контуров **REG.RU**: облачных серверов [CloudVPS](https://api.cloudvps.reg.ru) (`api.cloudvps.reg.ru`) и основного кабинета [REG.API v2](https://api.reg.ru) (`api.reg.ru/api/regru2`: домены, DNS-зоны, услуги, баланс и счета).

- **Два независимых контура в одном профиле.** В системном хранилище профиля можно сохранить только Bearer-токен CloudVPS, только логин и пароль `api.reg.ru` или оба набора сразу.
- **Инструмент на каждую операцию.** Все 32 операции CloudVPS и 57 операций REG.API v2 (баланс, услуги, домены и контакты, DNS-зоны, счета, папки, хостинг/SSL-сервисы и опциональные финансовые заказы/оплата) генерируются при сборке из `crates/regru-api/spec/`. Редкие или скрытые маршруты доступны через `api_search` и `api_request`.
- **Только чтение по умолчанию.** Уровень доступа профиля (`read`, `write`, `destructive`) и разрешённые каталоги файлов меняются в `regru-mcp ui`; на macOS повышение прав сверх чтения требует подтверждения Touch ID или паролем пользователя.
- **Обязательный барьер подтверждения вне агента для `api.reg.ru`.** Любая `write` или `destructive` операция контура REG.API v2 (включая вызовы через `api_request`) на macOS перед отправкой HTTP-запроса показывает системное окно **Touch ID / пароля macOS** с именем операции и ключевыми параметрами и ждёт ответа владельца. На платформах/в режимах без интерактивного подтверждения мутации `api.reg.ru` заблокированы (*fail-closed*).
- **Безопасность секретов.** Токен CloudVPS, логин и пароль `api.reg.ru` хранятся только в macOS Keychain, Secret Service (Linux) или Credential Manager (Windows). Пароль `api.reg.ru` передаётся только в теле `POST` (`input_data`), никогда в URL. Секреты и поля, похожие на учётные данные, вырезаются (`[redacted]`) из любых ответов и ошибок.

## Установка

```sh
brew install filipov-dev/tap/regru-mcp
```

или через установочный скрипт (macOS и Linux):

```sh
curl -fsSL https://codeload.github.com/filipov-dev/regru-mcp/tar.gz/refs/heads/install | tar -xzO | sh
```

или из исходников:

```sh
cargo install --path crates/regru-mcp
```

## Быстрый старт

1. Подготовьте нужные учётные данные:
   - для **CloudVPS** — Bearer-токен в настройках панели CloudVPS;
   - для **REG.API v2** — логин и пароль (или API-пароль) REG.RU, добавив ваш исходящий IP в белый список API в личном кабинете REG.RU.
2. Зарегистрируйте сервер в MCP-клиенте:

   ```sh
   regru-mcp connect claude-code   # или: regru-mcp connect codex
   ```

   Команда по очереди спросит учётные данные нужных контуров (скрытым вводом), проверит их живыми read-only запросами, сохранит в системное хранилище под профилем `claude-code` (или `codex`) и зарегистрирует `regru-mcp serve --profile <профиль>`. Новый профиль — только чтение.
3. Чтобы разрешить `write` или `destructive` операции, запустите `regru-mcp ui`, поднимите уровень доступа, подтвердите его Touch ID/паролем на macOS и перезапустите MCP-клиент.

Для сохранения учётных данных без регистрации в клиенте используйте `regru-mcp auth login --profile <имя> [--contour both|cloudvps|regru2]`.

> **Важно для Codex / Claude:** при работе с мутациями `api.reg.ru` MCP-клиент ждёт, пока вы подтвердите операцию в окне Touch ID. В Codex рекомендуется выставить `tool_timeout_sec = 90` (или больше) в `$CODEX_HOME/config.toml`, чтобы вызов не оборвался по таймауту, пока вы подтверждаете действие.

## Команды

| Команда | Назначение |
| --- | --- |
| `serve [--profile <имя>]` | MCP-сервер через `stdio` с настройками профиля (по умолчанию `default`). |
| `serve --http-config <файл>` | Stateless Streamable HTTP (`/mcp`, `/health`) с `[[tokens]]`, `profile` или `credentials_file` и Docker; мутации `api.reg.ru` заблокированы (*fail-closed*). |
| `connect <claude-code\|codex>` | Сохраняет учётные данные и регистрирует сервер `regru` в клиенте. |
| `auth login`, `auth status`, `auth logout [--forget]` | Управление учётными данными обоих контуров; `--forget` удаляет профиль и одобренные права. |
| `ui` | Интерактивный редактор профилей (права, `allow_path`, toolsets, пределы, регистрации, проверка аккаунтов, запуск инструментов). |
| `call [<инструмент> k=v ...]` | Вызов инструмента из терминала с теми же проверками и секретами, что у агента. |
| `toolsets` | Список доступных наборов инструментов. |

Примеры `call`:

```sh
regru-mcp call cloudvps_get_balance_data
regru-mcp call regru_user_get_balance
regru-mcp call regru_zone_get_resource_records domain_name=example.com
regru-mcp call api_search query='домен'
```

## Уровни доступа и наборы инструментов

| Уровень | Что доступно |
| --- | --- |
| `read` (по умолчанию) | Чтение CloudVPS (серверы, планы, образы, снэпшоты, IP, VPC, баланс/прайс) и REG.API v2 (баланс, статистика, услуги, цены/подсказки/проверка доменов, NS, DNS-записи, счета, папки, хостинг/SSL). |
| `write` | CloudVPS: создание/переименование/действия серверов (`reboot`, `start`, `stop`, `resize`, `clone`, бэкапы, снэпшоты), SSH-ключи, PTR, доп. IP, VPC.<br>REG.API v2 (**каждый вызов под Touch ID**): DNS-записи (`A`, `AAAA`, `CNAME`, `MX`, `TXT`, `SRV`, `CAA`), автопродление, контакты и Private Person домена, папки (`create`, `rename`, перемещение услуг), параметры хостинга и повторная отправка почты/DCV (`service/resend_mail`), `service/resume`. |
| `destructive` | Требует `confirm: true`: удаление серверов, IP, снэпшотов, SSH-ключей, VPC, `rebuild`/`restore`/`password_reset`.<br>REG.API v2 (**`confirm: true` + Touch ID**): `zone/remove_record`, `zone/clear`, `domain/update_nss`, `service/suspend`, `folder/remove`, `folder/replace_services`; при явном включении opt-in наборов (`regru_domain_orders`, `regru_billing_pay`) — регистрация/трансфер/продление/удаление услуг и оплата/удаление счетов. |

### Наборы (`toolsets`)

| Набор | Инструментов | По умолчанию | Содержимое |
| --- | --- | --- | --- |
| `cloudvps_compute` | 8 | да | Серверы (`reglets`), статус заданий, операционные и разрушительные действия |
| `cloudvps_network` | 13 | да | Дополнительные IP, PTR, приватные сети (VPC) и участники |
| `cloudvps_ssh` | 4 | да | SSH-ключи CloudVPS |
| `cloudvps_images` | 4 | да | Образы ОС/приложений, снэпшоты, конвертация бэкапов |
| `cloudvps_billing` | 3 | да | Тарифы v2, прайс и баланс CloudVPS |
| `regru_account` | 2 | да | Баланс и статистика основного кабинета REG.RU |
| `regru_services` | 4 | да | Список, детали (`service/get_info`, `service/get_details`) и автопродление |
| `regru_domains` | 8 | да | Цены, проверка, подсказки, загрузка документов, NS, контакты и Private Person |
| `regru_dns` | 10 | да | Чтение, добавление, удаление записей и очистка DNS-зоны |
| `regru_billing` | 3 | да | Счета за период, счета услуги и неоплаченные счета |
| `regru_folders` | 9 | да | Папки основного кабинета и распределение услуг по папкам |
| `regru_hosting` | 12 | да | Хостинг, Jelastic, `service/get_servtype_details` и `service/resend_mail` (в т.ч. SSL) |
| `regru_domain_orders` | 3 | **нет** | Opt-in: регистрация/трансфер домена и заказ услуги (`destructive`, Touch ID) |
| `regru_billing_pay` | 6 | **нет** | Opt-in: продление/апгрейд/пополнение/удаление услуги, оплата/удаление счёта (`destructive`, Touch ID) |

Подробнее: [docs/tools.md](docs/tools.md), [docs/security.md](docs/security.md), [docs/cli.md](docs/cli.md), [docs/clients.md](docs/clients.md), [docs/http.md](docs/http.md).

## Сборка и проверки

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Тесты используют локальный `wiremock`, хранилище учётных данных в памяти и `FakePresence` — живые API, системный Keychain и Touch ID в автотестах не затрагиваются.
