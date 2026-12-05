# Инструменты `regru-mcp`

Сервер предоставляет **89 операционных инструментов** (`32` для CloudVPS и `57` для REG.API v2) плюс встроенные:

- `api_search` — поиск по всем операциям на русском и английском языках (включая выключенные наборы, opt-in финансовые операции и операции выше уровня доступа).
- `api_request` — вызов произвольного пути в контурах `cloudvps` и `regru2` в пределах уровня доступа профиля (неизвестный путь считается `destructive` и требует `confirm: true`; мутации `regru2` требуют Touch ID).
- `list_toolsets`, `enable_toolset`, `disable_toolset` — в режиме `dynamic_toolsets`.

## Два набора по умолчанию выключены (`DEFAULT = no`)

Финансовые и необратимые операции основного кабинета (`regru_domain_orders`: `domain/create`, `domain/transfer`, `service/create`; `regru_billing_pay`: `service/renew`, `service/upgrade`, `service/refill`, `service/delete`, `bill/change_pay_type`, `bill/delete`) не включаются по умолчанию даже при уровне `destructive`. Их нужно явно выбрать в `regru-mcp ui`, конфиге HTTP или передать `*`. Все они требуют `confirm: true` и подтверждения **Touch ID** с суммой, валютой и доменом/ID в начале строки.

## SSL-сертификаты, папки и хостинг (`regru_folders`, `regru_hosting`)

В REG.API v2 нет отдельного namespace `ssl/*`: каталог сертификатов и настройки читаются через `regru_service_get_servtype_details` (`servtype = "srv_ssl_certificate"`), `regru_service_get_details` и `regru_service_get_prices`, а повторная отправка писем DCV/выпуска выполняется через `regru_service_resend_mail` (`mailtype = "approver_email"` или `"certificate_email"`). Папки кабинета (`folder/*`) находятся в наборе `regru_folders`, а методы `hosting/*` и управление жизненным циклом услуг — в `regru_hosting`.

## Два разных баланса

- `cloudvps_get_balance_data` (`GET /v1/balance_data` на `api.cloudvps.reg.ru`) — баланс и почасовая/месячная детализация **облака CloudVPS**.
- `regru_user_get_balance` (`POST /user/get_balance` на `api.reg.ru/api/regru2`) — баланс **основного лицевого счёта REG.RU** (домены, хостинг, общие счета).

## Аргументы ответа

Каждый операционный инструмент и `api_request` принимают необязательные параметры:

- `jq` — фильтр в диалекте `jaq`, выполняемый в изолированном дочернем процессе `jq-worker` после вырезания секретов.
- `save_to` — путь нового файла (внутри рабочего каталога сервера, `TMPDIR` или `allow_path` профиля) для сохранения JSON-результата без перезаписи существующих файлов.
