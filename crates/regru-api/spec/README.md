# Снимок спецификации REG.RU (`regru-api/spec`)

Снимок объединяет два независимых контура REG.RU:

- **`cloudvps`** (`https://api.cloudvps.reg.ru`): 32 операции (все 31 REST-эндпоинт из [docs/openapi.yaml](../../../docs/openapi.yaml), причём `POST /v1/reglets/{reglet_id}/actions` разделён на `cloudvps_reglet_action` уровня `write` и `cloudvps_reglet_destructive_action` уровня `destructive` с `confirm: true` для `rebuild`, `restore` и `password_reset`).
- **`regru2`** (`https://api.reg.ru/api/regru2`): 57 операций REG.API v2 (4 волны):
  - **Волна 1 (`read`, 10 операций)**: `user/get_balance`, `user/get_statistics`, `service/get_list`, `service/get_info`, `domain/get_prices`, `domain/check`, `domain/get_nss`, `zone/get_resource_records`, `bill/get_for_period`, `bill/get_not_payed`.
  - **Волна 2 (`write` / `destructive`, 11 операций, под Touch ID `Presence`)**: `zone/add_alias`, `zone/add_aaaa`, `zone/add_cname`, `zone/add_mx`, `zone/add_txt`, `zone/add_srv`, `zone/add_caa`, `zone/remove_record`, `zone/clear`, `service/set_autorenew_flag`, `domain/update_nss`.
  - **Волна 3 (`destructive` + `confirm: true` + Touch ID `Presence`, opt-in наборы `regru_domain_orders` и `regru_billing_pay` с `default: false`, 9 операций)**: `domain/create`, `domain/transfer`, `service/create`, `service/renew` (в т.ч. продление доменов), `service/upgrade`, `service/refill`, `service/delete`, `bill/change_pay_type` (оплата счёта с баланса / смена способа оплаты), `bill/delete`.
  - **Волна 4 (SSL через `service/*`, хостинг, папки и контакты, 27 операций; мутации под `Presence`)**: `domain/get_suggest`, `domain/get_docs_upload_uri`, `domain/update_contacts`, `domain/update_private_person_flag`, `service/get_details`, `service/get_folders`, `service/get_prices`, `service/get_servtype_details` (включая `srv_ssl_certificate`), `service/get_bills`, `service/get_dedicated_server_list`, `service/get_depreciated_period`, `service/update`, `service/suspend`, `service/resume`, `service/resend_mail` (`approver_email` / `certificate_email`), `hosting/nop`, `hosting/get_jelastic_refill_url`, `hosting/set_jelastic_refill_url`, `hosting/get_parallelswpb_constructor_url`, `folder/create`, `folder/remove`, `folder/rename`, `folder/get_services`, `folder/add_services`, `folder/remove_services`, `folder/replace_services`, `folder/move_services`.

Источники контракта: `docs/openapi.yaml` (CloudVPS) и документация/официальные SDK REG.API v2 (`reg.ru/support/help/api2`, `regru/regru-api-perl`, `regru/reg_api2-ruby`). Note: REG.API v2 не имеет отдельного namespace `ssl/*` — операции сертификатов выполняются через `service/*` (`srv_ssl_certificate`), оплата счёта — `bill/change_pay_type`, продление домена — `service/renew`, удаление услуги — `service/delete`.

## Правила снимка

- Каждая запись `catalog.json` требует записи в `overlay.json`; неиспользуемые служебные методы помечаются `access: "internal"` (`toolset: null`).
- Имена инструментов (`tool`) — строго `snake_case` и не конфликтуют со встроенными инструментами (`api_search`, `api_request`, `list_toolsets`, `enable_toolset`, `disable_toolset`).
- Все операции с `access: "destructive"` обязаны иметь `confirm: true`.
- Служебные аргументы `username`, `password`, Bearer-токен, `confirm`, `jq` и `save_to` в параметрах функций отсутствуют: учётные данные добавляет клиент из системного хранилища, остальное — ядро.
- Любая `write`/`destructive` операция контура `regru2` при выполнении проходит обязательный барьер подтверждения вне агента (`Presence`).
