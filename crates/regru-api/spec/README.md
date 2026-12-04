# Снимок спецификации REG.RU (`regru-api/spec`)

Снимок объединяет два независимых контура REG.RU:

- **`cloudvps`** (`https://api.cloudvps.reg.ru`): 32 операции (все 31 REST-эндпоинт из [docs/openapi.yaml](../../../docs/openapi.yaml), причём `POST /v1/reglets/{reglet_id}/actions` разделён на `cloudvps_reglet_action` уровня `write` и `cloudvps_reglet_destructive_action` уровня `destructive` с `confirm: true` для `rebuild`, `restore` и `password_reset`).
- **`regru2`** (`https://api.reg.ru/api/regru2`): 21 операция REG.API v2:
  - **Волна 1 (`read`)**: `user/get_balance`, `user/get_statistics`, `service/get_list`, `service/get_info`, `domain/get_prices`, `domain/check`, `domain/get_nss`, `zone/get_resource_records`, `bill/get_for_period`, `bill/get_not_payed`.
  - **Волна 2 (`write` / `destructive`, все под обязательным Touch ID-барьером `Presence`)**: `zone/add_alias`, `zone/add_aaaa`, `zone/add_cname`, `zone/add_mx`, `zone/add_txt`, `zone/add_srv`, `zone/add_caa`, `zone/remove_record`, `zone/clear`, `service/set_autorenew_flag`, `domain/update_nss`.

Источники контракта: `docs/openapi.yaml` (CloudVPS) и публичная документация REG.API v2 (`reg.ru/support/help/api2`).

## Правила снимка

- Каждая запись `catalog.json` требует записи в `overlay.json`; неиспользуемые служебные методы помечаются `access: "internal"` (`toolset: null`).
- Имена инструментов (`tool`) — строго `snake_case` и не конфликтуют со встроенными инструментами (`api_search`, `api_request`, `list_toolsets`, `enable_toolset`, `disable_toolset`).
- Все операции с `access: "destructive"` обязаны иметь `confirm: true`.
- Служебные аргументы `username`, `password`, Bearer-токен, `confirm`, `jq` и `save_to` в параметрах функций отсутствуют: учётные данные добавляет клиент из системного хранилища, остальное — ядро.
- Любая `write`/`destructive` операция контура `regru2` при выполнении проходит обязательный барьер подтверждения вне агента (`Presence`).
