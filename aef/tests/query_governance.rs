//! Keyset cursor and query safety-governance contract tests.

use dendro_aef::query_governance::{
    decode_keyset_cursor, encode_keyset_cursor, query_filter_fingerprint, validate_number_literal,
    KeysetCursorBinding, KeysetCursorPayload, KeysetCursorValue, KeysetOrderKey, QueryCancelToken,
    QueryGovernanceError, QueryGovernor, QueryLimitKind, QueryLimits, QueryStreamPage,
    QueryStreamSink, SortDirection, KEYSET_CURSOR_VERSION, QUERY_GOVERNANCE_VERSION,
};

fn order() -> Vec<KeysetOrderKey> {
    vec![
        KeysetOrderKey {
            field: "order_no".to_string(),
            direction: SortDirection::Desc,
        },
        KeysetOrderKey {
            field: "id".to_string(),
            direction: SortDirection::Asc,
        },
    ]
}

fn payload() -> KeysetCursorPayload {
    KeysetCursorPayload::new(
        "snap_test",
        "content_test",
        "entity:sales.order",
        order(),
        query_filter_fingerprint(Some("state eq 'open'"), Some("urgent")),
        "pg|prod|tenant-a",
        vec![
            KeysetCursorValue::Text("SO-3".to_string()),
            KeysetCursorValue::Int(42),
        ],
    )
}

#[test]
fn keyset_cursor_roundtrips_and_binds_query_shape() {
    assert_eq!(KEYSET_CURSOR_VERSION, "dendro.keyset-cursor/v1");
    assert_eq!(QUERY_GOVERNANCE_VERSION, "dendro.query-governance/v1");
    assert_eq!(SortDirection::Asc.comparison_op(), ">");
    assert_eq!(SortDirection::Desc.comparison_op(), "<");

    let payload = payload();
    let token = encode_keyset_cursor(&payload).expect("encode cursor");
    assert!(token.starts_with("dck1."));
    let decoded = decode_keyset_cursor(&token).expect("decode cursor");
    assert_eq!(decoded, payload);
    let binding = KeysetCursorBinding {
        snapshot_id: payload.snapshot_id.clone(),
        content_hash: payload.content_hash.clone(),
        object_id: payload.object_id.clone(),
        order: payload.order.clone(),
        filter_fingerprint: payload.filter_fingerprint.clone(),
        scope: payload.scope.clone(),
    };
    decoded.validate_binding(&binding).expect("matching binding");

    let mut wrong_snapshot = binding.clone();
    wrong_snapshot.snapshot_id = "snap_other".to_string();
    assert!(decoded
        .validate_binding(&wrong_snapshot)
        .unwrap_err()
        .contains("different snapshot"));
    let mut wrong_content = binding.clone();
    wrong_content.content_hash = "other".to_string();
    assert!(decoded
        .validate_binding(&wrong_content)
        .unwrap_err()
        .contains("content hash"));
    let mut wrong_target = binding.clone();
    wrong_target.object_id = "entity:sales.other".to_string();
    assert!(decoded
        .validate_binding(&wrong_target)
        .unwrap_err()
        .contains("targets"));
    let mut wrong_scope = binding.clone();
    wrong_scope.scope = "pg|prod|tenant-b".to_string();
    assert!(decoded
        .validate_binding(&wrong_scope)
        .unwrap_err()
        .contains("scope"));
    let mut wrong_filter = binding.clone();
    wrong_filter.filter_fingerprint = query_filter_fingerprint(Some("state eq 'closed'"), None);
    assert!(decoded
        .validate_binding(&wrong_filter)
        .unwrap_err()
        .contains("filter/search"));
    let mut wrong_order = binding;
    wrong_order.order[0].direction = SortDirection::Asc;
    assert!(decoded
        .validate_binding(&wrong_order)
        .unwrap_err()
        .contains("order keys"));

    let fingerprint_a = query_filter_fingerprint(Some(" state eq 'open' "), Some("urgent "));
    let fingerprint_b = query_filter_fingerprint(Some("state eq 'open'"), Some("urgent"));
    assert_eq!(fingerprint_a, fingerprint_b);
    assert_ne!(
        fingerprint_a,
        query_filter_fingerprint(Some("state eq 'open'"), Some("delivery"))
    );
    assert_ne!(
        fingerprint_a,
        query_filter_fingerprint(Some("state eq 'closed'"), Some("urgent"))
    );
}

#[test]
fn keyset_cursor_fails_closed_on_corruption_and_invalid_payloads() {
    let payload = payload();
    let token = encode_keyset_cursor(&payload).expect("encode");
    let mut parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let corrupted_payload = format!("{}A", parts[1]);
    let bad = format!("{}.{}.{}", parts[0], corrupted_payload, parts[2]);
    let error = decode_keyset_cursor(&bad).expect_err("corrupt payload");
    assert!(
        error.contains("checksum mismatch") || error.contains("base64url"),
        "{error}"
    );
    let mut bad_checksum = parts[2].to_string();
    bad_checksum.replace_range(0..1, if parts[2].starts_with('0') { "1" } else { "0" });
    let bad = format!("{}.{}.{}", parts[0], parts[1], bad_checksum);
    assert!(decode_keyset_cursor(&bad)
        .expect_err("bad checksum")
        .contains("checksum mismatch"));
    assert!(decode_keyset_cursor("dcx1.a.b").unwrap_err().contains("prefix"));
    assert!(decode_keyset_cursor("dck1.a").unwrap_err().contains("checksum"));
    assert!(decode_keyset_cursor("dck1.a.b.c")
        .unwrap_err()
        .contains("trailing"));
    parts[0] = "dck1";

    let mut bad_version = payload.clone();
    bad_version.version = "dendro.keyset-cursor/v0".to_string();
    assert!(encode_keyset_cursor(&bad_version)
        .unwrap_err()
        .contains("unsupported keyset cursor version"));

    let mut no_order = payload.clone();
    no_order.order.clear();
    no_order.values.clear();
    assert!(encode_keyset_cursor(&no_order)
        .unwrap_err()
        .contains("at least one order key"));

    let mut duplicate = payload.clone();
    duplicate.order.push(KeysetOrderKey {
        field: "ID".to_string(),
        direction: SortDirection::Desc,
    });
    duplicate.values.push(KeysetCursorValue::Int(1));
    assert!(encode_keyset_cursor(&duplicate)
        .unwrap_err()
        .contains("repeats order field"));

    let mut mismatch = payload.clone();
    mismatch.values.pop();
    assert!(encode_keyset_cursor(&mismatch)
        .unwrap_err()
        .contains("order keys but"));

    let mut null_value = payload.clone();
    null_value.values[0] = KeysetCursorValue::Null;
    assert!(encode_keyset_cursor(&null_value)
        .unwrap_err()
        .contains("NULL"));

    let mut bad_number = payload.clone();
    bad_number.values[1] = KeysetCursorValue::Number("1; DROP".to_string());
    assert!(encode_keyset_cursor(&bad_number).is_err());
    assert!(validate_number_literal("12.50").is_ok());
    assert!(validate_number_literal("-1e3").is_ok());
    assert!(validate_number_literal("+0.5").is_ok());
    for invalid in ["", "NaN", "Infinity", " 1", "1 ", "1..2", "1e", "1 OR 1"] {
        assert!(validate_number_literal(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn query_limits_and_governor_enforce_timeout_rows_bytes_page_and_cancel() {
    assert!(QueryLimits::default().validate().is_ok());
    for limits in [
        QueryLimits::default().with_timeout_ms(0),
        QueryLimits::default().with_max_rows(0),
        QueryLimits::default().with_max_bytes(0),
        QueryLimits::default().with_max_page_size(0),
    ] {
        assert!(limits.validate().is_err());
    }

    let cancel = QueryCancelToken::new();
    assert!(!cancel.is_cancelled());
    let limits = QueryLimits::default()
        .with_timeout_ms(1000)
        .with_max_rows(3)
        .with_max_bytes(100)
        .with_max_page_size(2);
    let governor = QueryGovernor::new(limits, cancel.clone(), 10_000).expect("governor");
    assert_eq!(governor.deadline_ms(), Some(11_000));
    governor.check(10_999).expect("before timeout");
    let error: QueryGovernanceError = governor.check(11_000).expect_err("timeout boundary");
    assert_eq!(error.kind, QueryLimitKind::Timeout);
    assert_eq!(error.code(), "query_timeout");
    assert!(error.to_string().contains("limit=1000"), "{error}");

    assert!(governor.check_page_size(2).is_ok());
    let error = governor.check_page_size(3).expect_err("page size limit");
    assert_eq!(error.kind, QueryLimitKind::MaxPageSize);
    assert_eq!(error.code(), "query_max_page_size");

    let mut governor = QueryGovernor::new(
        QueryLimits::default()
            .with_timeout_ms(1000)
            .with_max_rows(3)
            .with_max_bytes(100),
        cancel.clone(),
        0,
    )
    .expect("governor");
    governor.observe_rows(2, 100).expect("rows within limit");
    governor.observe_bytes(40, 100).expect("bytes within limit");
    governor.observe_rows(1, 100).expect("rows at limit");
    let error = governor.observe_rows(1, 100).expect_err("rows limit");
    assert_eq!(error.kind, QueryLimitKind::MaxRows);
    assert_eq!(error.limit, 3);
    assert_eq!(error.observed, 4);
    assert_eq!(governor.rows(), 4);
    let error = governor.observe_bytes(61, 100).expect_err("bytes limit");
    assert_eq!(error.kind, QueryLimitKind::MaxBytes);
    assert_eq!(error.observed, 101);
    assert_eq!(governor.bytes(), 101);

    let mut governor = QueryGovernor::new(
        QueryLimits::default().with_max_rows(5).with_max_bytes(500),
        cancel.clone(),
        0,
    )
    .expect("governor");
    let page = QueryStreamPage {
        rows: 2,
        bytes: 100,
        has_more: true,
        next_cursor: Some("dck1.next".to_string()),
    };
    page.validate().expect("valid page");
    governor.observe_page(&page, 10).expect("page 1");
    assert_eq!(governor.pages(), 1);
    assert_eq!(governor.rows(), 2);
    assert_eq!(governor.bytes(), 100);
    let mut sink: Box<dyn QueryStreamSink> = Box::new(governor);
    let page2 = QueryStreamPage {
        rows: 2,
        bytes: 100,
        has_more: false,
        next_cursor: None,
    };
    sink.on_page(&page2).expect("sink page");
    let invalid = QueryStreamPage {
        rows: 1,
        bytes: 10,
        has_more: true,
        next_cursor: None,
    };
    assert!(invalid.validate().unwrap_err().contains("next_cursor"));
    let mut governor = QueryGovernor::new(QueryLimits::default(), cancel.clone(), 0).unwrap();
    let error = governor.observe_page(&invalid, 1).expect_err("invalid page");
    assert!(error.message.contains("invalid stream page"));

    let empty_cursor = QueryStreamPage {
        rows: 0,
        bytes: 0,
        has_more: false,
        next_cursor: Some("  ".to_string()),
    };
    assert!(empty_cursor.validate().unwrap_err().contains("must not be empty"));

    let mut governor = QueryGovernor::new(QueryLimits::default(), cancel.clone(), 0).unwrap();
    cancel.cancel();
    let error = governor.observe_rows(1, 1).expect_err("cancelled");
    assert_eq!(error.kind, QueryLimitKind::Cancelled);
    assert_eq!(error.code(), "query_cancelled");
    assert!(error.to_string().contains("cancelled"));
}
