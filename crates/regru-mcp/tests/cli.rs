use std::process::Command;

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn cli_auth_status_reports_defaults_without_touching_host_config() {
    let dir = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_regru-mcp");
    let out = Command::new(bin)
        .env("REGRU_MCP_CONFIG_DIR", dir.path())
        .args(["auth", "status", "--profile", "ci-test"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Profile:      ci-test"), "{stdout}");
    assert!(stdout.contains("Access:       read"), "{stdout}");
}

#[tokio::test]
async fn wiremock_smoke_stays_local() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/balance_data"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
}
