//! Async import/export job IR contract tests: spec validation, canonical hash,
//! status state machine and serde round-trip.

use dendro_aef::import_export_job::{
    async_job_spec_hash, validate_async_job_spec, AsyncJobFailurePolicy, AsyncJobKind,
    AsyncJobProgress, AsyncJobReceipt, AsyncJobSpec, AsyncJobStatus, ImportFieldMapping,
    ImportFormat, ASYNC_JOB_SPEC_VERSION,
};

#[test]
fn async_job_status_transitions_are_explicit_and_fail_closed() {
    use AsyncJobStatus::*;
    for (from, allowed) in [
        (Queued, vec![Running, Cancelled, RolledBack]),
        (Running, vec![Paused, Completed, Failed, Cancelled, RolledBack]),
        (Paused, vec![Running, Failed, Cancelled, RolledBack]),
        (Failed, vec![Running, Cancelled, RolledBack]),
        (Completed, vec![RolledBack]),
        (Cancelled, vec![]),
        (RolledBack, vec![]),
    ] {
        let all = [
            Queued,
            Running,
            Paused,
            Completed,
            Failed,
            Cancelled,
            RolledBack,
        ];
        for to in all {
            assert_eq!(
                from.can_transition_to(to),
                allowed.contains(&to),
                "{from:?} -> {to:?}"
            );
        }
    }
    assert!(Queued.is_terminal() == false);
    assert!(Running.is_terminal() == false);
    assert!(Paused.is_terminal() == false);
    assert!(Failed.is_terminal() == false);
    assert!(Completed.is_terminal());
    assert!(Cancelled.is_terminal());
    assert!(RolledBack.is_terminal());
    assert_eq!(AsyncJobKind::Import.as_str(), "import");
    assert_eq!(AsyncJobKind::Export.as_str(), "export");
    assert_eq!(ImportFormat::Json.as_str(), "json");
    assert_eq!(ImportFormat::Ndjson.as_str(), "ndjson");
    assert_eq!(ImportFormat::Csv.as_str(), "csv");
    assert_eq!(AsyncJobFailurePolicy::Pause.as_str(), "pause");
    assert_eq!(AsyncJobFailurePolicy::Rollback.as_str(), "rollback");
}

#[test]
fn async_job_spec_validation_and_hash_are_kind_specific() {
    let import = AsyncJobSpec::new(
        "job-import-1",
        AsyncJobKind::Import,
        "snap_v1",
        "hash_v1",
        "entity:sales.order",
        2,
    )
    .with_source_path("input.json")
    .with_import_format(ImportFormat::Json)
    .with_mappings(vec![
        ImportFieldMapping::new("id", "id").required(),
        ImportFieldMapping::new("number", "order_no"),
    ])
    .with_roles(["clerk"])
    .with_failure_policy(AsyncJobFailurePolicy::Rollback);
    validate_async_job_spec(&import).expect("valid import spec");
    let import_hash = async_job_spec_hash(&import);
    assert_eq!(import_hash.len(), 64);
    let mut changed = import.clone();
    changed.batch_size = 3;
    assert_ne!(async_job_spec_hash(&changed), import_hash);
    let json = serde_json::to_string(&import).unwrap();
    let round: AsyncJobSpec = serde_json::from_str(&json).unwrap();
    assert_eq!(round, import);
    assert_eq!(round.spec_version, ASYNC_JOB_SPEC_VERSION);

    let mut invalid = import.clone();
    invalid.output_path = Some("out.json".into());
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = import.clone();
    invalid.import_format = None;
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = import.clone();
    invalid.source_path = None;
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = import.clone();
    invalid.mappings = vec![
        ImportFieldMapping::new("a", "id"),
        ImportFieldMapping::new("A", "order_no"),
    ];
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = import.clone();
    invalid.mappings = vec![
        ImportFieldMapping::new("a", "id"),
        ImportFieldMapping::new("b", "ID"),
    ];
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = import.clone();
    invalid.batch_size = 0;
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = import;
    invalid.spec_version = 99;
    assert!(validate_async_job_spec(&invalid).is_err());

    let export = AsyncJobSpec::new(
        "job-export-1",
        AsyncJobKind::Export,
        "snap_v1",
        "hash_v1",
        "entity:sales.order",
        10,
    )
    .with_output_path("orders.json")
    .with_materialization_plan("mat_abc", "abc");
    validate_async_job_spec(&export).expect("valid export spec");
    let mut invalid = export.clone();
    invalid.materialization_plan_hash = None;
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = export.clone();
    invalid.source_path = Some("input.json".into());
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = export.clone();
    invalid.mappings = vec![ImportFieldMapping::new("a", "b")];
    assert!(validate_async_job_spec(&invalid).is_err());
    let mut invalid = export;
    invalid.target_object_id = "".into();
    assert!(validate_async_job_spec(&invalid).is_err());
}

#[test]
fn async_job_progress_and_receipt_serde_roundtrip() {
    let progress = AsyncJobProgress {
        job_id: "job-1".into(),
        kind: AsyncJobKind::Import,
        spec_hash: "hash".into(),
        snapshot_id: "snap".into(),
        content_hash: "content".into(),
        target_object_id: "entity:sales.order".into(),
        batch_size: 10,
        total_records: 25,
        total_batches: 3,
        completed_batches: 1,
        processed_records: 10,
        status: AsyncJobStatus::Paused,
        failure: None,
        output_digest: None,
        plan_id: None,
        plan_hash: None,
    };
    let json = serde_json::to_string(&progress).unwrap();
    let round: AsyncJobProgress = serde_json::from_str(&json).unwrap();
    assert_eq!(round, progress);
    let receipt = AsyncJobReceipt {
        job_id: "job-1".into(),
        kind: AsyncJobKind::Export,
        spec_hash: "hash".into(),
        snapshot_id: "snap".into(),
        content_hash: "content".into(),
        target_object_id: "entity:sales.order".into(),
        status: AsyncJobStatus::Completed,
        batches_executed: 1,
        resumed_from_batch: 0,
        processed_records: 3,
        total_records: 3,
        output_digest: Some("digest".into()),
        plan_id: Some("mat_abc".into()),
        plan_hash: Some("abc".into()),
        replayed: false,
        rolled_back: false,
        audit_recorded: true,
    };
    let json = serde_json::to_string(&receipt).unwrap();
    let round: AsyncJobReceipt = serde_json::from_str(&json).unwrap();
    assert_eq!(round, receipt);
}
