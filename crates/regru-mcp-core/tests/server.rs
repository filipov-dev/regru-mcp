use std::sync::Arc;

use regru_api::credentials::{CredentialStore, InMemoryStore, RegRu2Credentials, RegRuCredentials};
use regru_api::spec::AccessLevel;
use regru_api::{DEFAULT_MAX_RESPONSE_BYTES, RegRuClient, SCRUBBED};
use regru_mcp_core::{FakePresence, FilePolicy, RegRuServer, ServerOptions, UnavailablePresence};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, JsonObject};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_server(
    mock: &MockServer,
    max_access: AccessLevel,
    dynamic_toolsets: bool,
    presence: Arc<dyn regru_mcp_core::Presence>,
) -> RegRuServer {
    make_server_with_files(
        mock,
        max_access,
        dynamic_toolsets,
        presence,
        FilePolicy::disabled(),
    )
}

fn make_server_with_files(
    mock: &MockServer,
    max_access: AccessLevel,
    dynamic_toolsets: bool,
    presence: Arc<dyn regru_mcp_core::Presence>,
    files: FilePolicy,
) -> RegRuServer {
    let store = Arc::new(InMemoryStore::new());
    store
        .save(
            "test",
            &RegRuCredentials::new(
                Some("tok-cloud-secret-123".into()),
                Some(RegRu2Credentials::new(
                    "user@example.com",
                    "pw-regru2-secret-456",
                )),
            ),
        )
        .unwrap();
    let cloudvps_base: regru_api::Url = mock.uri().parse().unwrap();
    let regru2_base: regru_api::Url = format!("{}/api/regru2", mock.uri()).parse().unwrap();
    let client = RegRuClient::new(
        cloudvps_base,
        regru2_base,
        store,
        "test".to_owned(),
        DEFAULT_MAX_RESPONSE_BYTES,
    )
    .unwrap();
    RegRuServer::new(
        client,
        ServerOptions {
            max_access,
            dynamic_toolsets,
            profile: Some("test".into()),
            ..ServerOptions::default()
        },
        files,
        presence,
    )
    .unwrap()
}

fn obj(v: Value) -> JsonObject {
    match v {
        Value::Object(m) => m,
        _ => JsonObject::new(),
    }
}

fn text_of(res: &rmcp::model::CallToolResult) -> String {
    res.content
        .iter()
        .filter_map(|b| b.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn regru2_mutation_via_api_request_is_blocked_without_presence_approval() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/regru2/zone/add_alias"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
        .expect(0)
        .mount(&mock)
        .await;

    let presence = Arc::new(FakePresence::deny("user canceled Touch ID"));
    let server = make_server(&mock, AccessLevel::Destructive, false, presence.clone());
    let res = server
        .call(
            "api_request",
            obj(json!({
                "api": "regru2",
                "path": "/zone/add_alias",
                "params": {"domains": [{"dname": "example.com"}], "subdomain": "@", "ipaddr": "192.0.2.1"},
                "confirm": true
            })),
        )
        .await
        .unwrap();
    assert_eq!(res.is_error, Some(true));
    assert!(text_of(&res).contains("owner confirmation denied"));
    assert_eq!(presence.reasons().len(), 1);
    assert!(presence.reasons()[0].contains("domains=example.com"));

    let server_unavail = make_server(
        &mock,
        AccessLevel::Destructive,
        false,
        Arc::new(UnavailablePresence),
    );
    let res2 = server_unavail
        .call(
            "api_request",
            obj(json!({
                "api": "regru2",
                "path": "/zone/add_alias",
                "params": {"dname": "example.com"},
                "confirm": true
            })),
        )
        .await
        .unwrap();
    assert_eq!(res2.is_error, Some(true));
    assert!(text_of(&res2).contains("unavailable"));
}

#[tokio::test]
async fn dedicated_regru2_tools_require_confirm_and_presence_in_right_order() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/regru2/zone/remove_record"))
        .and(body_string_contains("example.com"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/regru2/service/set_autorenew_flag"))
        .and(body_string_contains("flag_value"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
        .expect(1)
        .mount(&mock)
        .await;

    let presence = Arc::new(FakePresence::allow());
    let server = make_server(&mock, AccessLevel::Destructive, false, presence.clone());

    // Without confirm: true, Presence is NOT even prompted and HTTP is NOT sent.
    let no_confirm = server
        .call(
            "regru_zone_remove_record",
            obj(json!({
                "domain_name": "example.com",
                "subdomain": "www",
                "record_type": "A"
            })),
        )
        .await
        .unwrap();
    assert_eq!(no_confirm.is_error, Some(true));
    assert!(text_of(&no_confirm).contains("confirm: true"));
    assert!(presence.reasons().is_empty());

    // With confirm: true -> Presence runs with formatted reason -> HTTP succeeds.
    let ok_del = server
        .call(
            "regru_zone_remove_record",
            obj(json!({
                "domain_name": "example.com",
                "subdomain": "www",
                "record_type": "A",
                "confirm": true
            })),
        )
        .await
        .unwrap();
    assert_ne!(ok_del.is_error, Some(true), "{}", text_of(&ok_del));
    assert_eq!(presence.reasons().len(), 1);
    assert!(presence.reasons()[0].contains("zone/remove_record"));
    assert!(presence.reasons()[0].contains("example.com"));

    // Write tool (autorenew): requires Presence (no confirm needed).
    let ok_write = server
        .call(
            "regru_service_set_autorenew_flag",
            obj(json!({
                "dname": "example.com",
                "flag_value": 1
            })),
        )
        .await
        .unwrap();
    assert_ne!(ok_write.is_error, Some(true), "{}", text_of(&ok_write));
    assert_eq!(presence.reasons().len(), 2);
    assert!(presence.reasons()[1].contains("service/set_autorenew_flag"));
}

#[tokio::test]
async fn regru2_mutation_succeeds_after_presence_approval_and_reads_skip_presence() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/regru2/zone/add_alias"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/regru2/user/get_balance"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"result": "success", "answer": {"prepay": "100"}})),
        )
        .expect(1)
        .mount(&mock)
        .await;

    let presence = Arc::new(FakePresence::allow());
    let server = make_server(&mock, AccessLevel::Destructive, false, presence.clone());

    let read_res = server
        .call("regru_user_get_balance", obj(json!({})))
        .await
        .unwrap();
    assert_ne!(read_res.is_error, Some(true));
    assert!(
        presence.reasons().is_empty(),
        "read must not prompt Touch ID"
    );

    let write_res = server
        .call(
            "api_request",
            obj(json!({
                "api": "regru2",
                "path": "/zone/add_alias",
                "params": {"domains": [{"dname": "example.com"}], "subdomain": "www", "ipaddr": "192.0.2.2"},
                "confirm": true
            })),
        )
        .await
        .unwrap();
    assert_ne!(write_res.is_error, Some(true), "{}", text_of(&write_res));
    assert_eq!(presence.reasons().len(), 1);
}

#[tokio::test]
async fn cloudvps_defaults_validation_redaction_and_save_to() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v2/plans"))
        .and(query_param("region", "msk1"))
        .and(query_param("page", "1"))
        .and(query_param("items_per_page", "25"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "plans": [
                {"slug": "cloud-1", "password": "leaked-response-pw", "echo": "tok-cloud-secret-123"},
                {"slug": "cloud-2"}
            ]
        })))
        .expect(2)
        .mount(&mock)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let files = FilePolicy::new(std::slice::from_ref(&root))
        .unwrap()
        .with_base_dir(&root);

    let presence = Arc::new(FakePresence::allow());
    let server = make_server_with_files(&mock, AccessLevel::Write, false, presence.clone(), files);

    // create_ip rejects missing ipv4_count & ipv6_count before HTTP.
    let bad_ip = server
        .call("cloudvps_create_ip", obj(json!({"reglet_id": 10})))
        .await
        .unwrap();
    assert_eq!(bad_ip.is_error, Some(true));
    assert!(text_of(&bad_ip).contains("ipv4_count"));

    // list_plans applies default page=1, items_per_page=25, scrubs secrets, applies jq, saves to file.
    let ok_plans = server
        .call(
            "cloudvps_list_plans",
            obj(json!({
                "region": "msk1",
                "jq": "[.plans[] | .slug]",
                "save_to": "plans.json"
            })),
        )
        .await
        .unwrap();
    assert_ne!(ok_plans.is_error, Some(true), "{}", text_of(&ok_plans));
    let saved = std::fs::read_to_string(root.join("plans.json")).unwrap();
    assert_eq!(saved, r#"["cloud-1","cloud-2"]"#);

    // Without jq, password & known token are redacted.
    let unredacted_check = server
        .call("cloudvps_list_plans", obj(json!({"region": "msk1"})))
        .await
        .unwrap();
    let txt = text_of(&unredacted_check);
    assert!(!txt.contains("leaked-response-pw"));
    assert!(!txt.contains("tok-cloud-secret-123"));
    assert!(txt.contains(SCRUBBED));
    assert!(
        presence.reasons().is_empty(),
        "cloudvps read must not prompt Touch ID"
    );
}

#[tokio::test]
async fn api_search_and_dynamic_toolsets_work() {
    let mock = MockServer::start().await;
    let server = make_server(
        &mock,
        AccessLevel::Read,
        true,
        Arc::new(FakePresence::allow()),
    );

    let search_res = server
        .call("api_search", obj(json!({"query": "баланс"})))
        .await
        .unwrap();
    let txt = text_of(&search_res);
    assert!(txt.contains("cloudvps_get_balance_data"), "{txt}");
    assert!(txt.contains("regru_user_get_balance"), "{txt}");

    let list_res = server.call("list_toolsets", obj(json!({}))).await.unwrap();
    assert!(text_of(&list_res).contains("cloudvps_billing"));

    let enable_res = server
        .call(
            "enable_toolset",
            obj(json!({"toolset": "cloudvps_billing"})),
        )
        .await
        .unwrap();
    assert!(text_of(&enable_res).contains("cloudvps_get_balance_data"));
    assert!(server.registry().get("cloudvps_get_balance_data").is_some());
}

#[tokio::test]
async fn mcp_duplex_handshake_lists_tools_and_blocks_disabled_operations() {
    let mock = MockServer::start().await;
    let server = make_server(
        &mock,
        AccessLevel::Read,
        false,
        Arc::new(FakePresence::allow()),
    );
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        let running = server.serve(server_io).await.unwrap();
        let _ = running.waiting().await;
    });
    let client = ().serve(client_io).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|t| t.name == "cloudvps_list_reglets"));
    assert!(tools.iter().any(|t| t.name == "regru_user_get_balance"));
    assert!(!tools.iter().any(|t| t.name == "cloudvps_delete_reglet"));

    let disabled_call = client
        .call_tool(CallToolRequestParams::new("cloudvps_delete_reglet"))
        .await
        .unwrap();
    assert_eq!(disabled_call.is_error, Some(true));
    assert!(text_of(&disabled_call).contains("`destructive` access"));

    client.cancel().await.unwrap();
    server_task.abort();
}
