use super::*;

#[test]
fn tenants_read_the_standard_envelope() {
    let envelope: TenantsEnvelope = serde_json::from_str(
        r#"{"success":true,"data":[{"id":"t1","name":"Napbat","slug":"napbat"}],
            "page":0,"pageSize":1000,"total":1}"#,
    )
    .expect("the standard envelope must parse");

    let rows = envelope.data.expect("the rows");

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].slug, "napbat");
}

#[test]
fn a_catalog_status_without_an_output_of_its_own_is_unknown() {
    for (status, expected) in [
        (serde_json::json!("Pending"), "pending"),
        (serde_json::json!("Embedded"), "ready"),
        (serde_json::json!("Failed"), "failed"),
        (serde_json::json!("Skipped"), "skipped"),
        (serde_json::json!("Removing"), "unknown"),
    ] {
        let file: CodebaseFile = serde_json::from_value(serde_json::json!({
            "path":"a.rs", "size":1, "status":status
        }))
        .unwrap();
        assert_eq!(file.status.indexing(), expected);
    }
}
