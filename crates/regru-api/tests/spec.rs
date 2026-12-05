use std::collections::HashSet;

use regru_api::spec::{AccessLevel, Api, HttpMethod, find_route_with_method, operations, toolsets};

#[test]
fn all_operations_have_valid_toolsets_and_destructive_confirm() {
    let ts_slugs: HashSet<&str> = toolsets().iter().map(|t| t.slug).collect();
    let ops = operations();
    assert_eq!(
        ops.len(),
        89,
        "expected 32 CloudVPS + 57 REG.API v2 operations"
    );

    let cloudvps_count = ops.iter().filter(|op| op.api == Api::CloudVps).count();
    let regru2_count = ops.iter().filter(|op| op.api == Api::RegRu2).count();
    assert_eq!(cloudvps_count, 32);
    assert_eq!(regru2_count, 57);

    let opt_in: Vec<&str> = toolsets()
        .iter()
        .filter(|t| !t.default)
        .map(|t| t.slug)
        .collect();
    assert_eq!(opt_in, vec!["regru_domain_orders", "regru_billing_pay"]);

    for op in ops {
        assert!(
            ts_slugs.contains(op.toolset),
            "missing toolset for {}",
            op.tool_name
        );
        if op.access == AccessLevel::Destructive {
            assert!(
                op.confirm,
                "destructive tool {} must require confirm",
                op.tool_name
            );
        }
        if op.api == Api::RegRu2 {
            assert_eq!(op.method, HttpMethod::Post, "regru2 must use POST");
            if op.access != AccessLevel::Read {
                assert!(
                    op.requires_presence(),
                    "regru2 write/destructive must require presence"
                );
            } else {
                assert!(!op.requires_presence());
            }
        } else {
            assert!(!op.requires_presence());
        }
    }

    // Shared path POST /v1/reglets/{id}/actions must resolve to Destructive in api_request.
    let shared =
        find_route_with_method(Api::CloudVps, HttpMethod::Post, "/v1/reglets/6867/actions")
            .unwrap();
    assert_eq!(shared.access, AccessLevel::Destructive);
    assert!(shared.confirm);
}
