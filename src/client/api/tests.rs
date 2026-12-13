use super::*;

/// A row shape shared by both cases below, so the assertions differ only in
/// where the rows were found.
#[derive(Debug, Deserialize, PartialEq)]
struct Row {
    id: u32,
}

#[test]
fn a_page_reads_the_standard_envelope() {
    let page: Page<Row> = serde_json::from_str(
        r#"{"success":true,"httpStatusCode":200,"errors":null,
            "data":[{"id":1}],"page":0,"pageSize":25,"count":1,"total":1,
            "totalPages":1,"remainingItems":0,"remainingPages":0,"hasMore":false}"#,
    )
    .expect("the standard envelope must parse");

    assert_eq!(page.items, vec![Row { id: 1 }]);
    assert_eq!(page.total, 1);
    assert_eq!(page.size, 25);
}

#[test]
fn a_page_still_reads_the_older_shape() {
    // An installed semctl talks to whatever server it finds. Until every
    // deployment has moved, that is sometimes one that still says `items`.
    let page: Page<Row> = serde_json::from_str(
        r#"{"success":true,"items":[{"id":1}],"total":1,"page":0,"pageSize":25}"#,
    )
    .expect("the older shape must still parse");

    assert_eq!(page.items, vec![Row { id: 1 }]);
}

#[test]
fn tenants_read_the_standard_envelope() {
    let envelope: TenantsEnvelope = serde_json::from_str(
        r#"{"success":true,"data":[{"id":"t1","name":"Napbat","slug":"napbat"}],
            "page":0,"pageSize":1000,"total":1}"#,
    )
    .expect("the standard envelope must parse");

    let rows = envelope.data.map_or_default(TenantsPage::into_rows);

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].slug, "napbat");
}

#[test]
fn tenants_still_read_the_older_shape() {
    // Tenant selection happens during `semctl auth login`. If this stopped
    // parsing, the only fix available to the person holding the binary
    // would be to upgrade it before they could authenticate.
    let envelope: TenantsEnvelope = serde_json::from_str(
        r#"{"success":true,"data":{"items":[{"id":"t1","name":"Napbat","slug":"napbat"}],
            "total":1,"page":0,"pageSize":1000}}"#,
    )
    .expect("the older shape must still parse");

    let rows = envelope.data.map_or_default(TenantsPage::into_rows);

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].slug, "napbat");
}

#[test]
fn catalog_status_uses_verified_names_and_keeps_legacy_or_future_values_unknown() {
    for (status, expected) in [
        (serde_json::json!("Pending"), "pending"),
        (serde_json::json!("Embedded"), "ready"),
        (serde_json::json!("Failed"), "failed"),
        (serde_json::json!("Skipped"), "skipped"),
        (serde_json::json!("NewBackendState"), "unknown"),
        (serde_json::json!(0), "unknown"),
        (serde_json::json!(999), "unknown"),
    ] {
        let file: CodebaseFile = serde_json::from_value(serde_json::json!({
            "path":"a.rs", "size":1, "status":status
        }))
        .unwrap();
        assert_eq!(file.status.unwrap().indexing(), expected);
    }
    let file: CodebaseFile = serde_json::from_str(r#"{"path":"a.rs","size":1}"#).unwrap();
    assert!(file.status.is_none());
}
