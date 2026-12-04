use std::process::Command;

use regru_mcp_core::JqRunner;
use regru_mcp_core::jq::JqFilter;
use serde_json::json;

#[tokio::test]
async fn jq_worker_evaluates_filters_blocks_env_and_survives_recursion() {
    let bin = env!("CARGO_BIN_EXE_regru-mcp");
    let runner = JqRunner::subprocess(bin, ["jq-worker"]);

    let filter = JqFilter::parse("[.items[] | .name]").unwrap();
    let out = runner
        .run(
            &filter,
            json!({"items": [{"name": "a"}, {"name": "b"}]}),
            4096,
        )
        .await
        .unwrap();
    assert_eq!(out.text, r#"["a","b"]"#);

    assert!(JqFilter::parse("env").is_err());

    let boom = JqFilter::parse("def f: f; f").unwrap();
    let err = runner.run(&boom, json!(null), 4096).await.unwrap_err();
    assert!(err.contains("crashed") || err.contains("finish"), "{err}");
}

#[test]
fn binary_help_toolsets_and_removed_flags_work() {
    let bin = env!("CARGO_BIN_EXE_regru-mcp");

    let help = Command::new(bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("regru-mcp"));

    let toolsets = Command::new(bin).arg("toolsets").output().unwrap();
    assert!(toolsets.status.success());
    let ts_out = String::from_utf8_lossy(&toolsets.stdout);
    assert!(ts_out.contains("cloudvps_compute"));
    assert!(ts_out.contains("regru_dns"));

    let removed = Command::new(bin)
        .args(["serve", "--allow-write"])
        .output()
        .unwrap();
    assert_eq!(removed.status.code(), Some(2));
}
