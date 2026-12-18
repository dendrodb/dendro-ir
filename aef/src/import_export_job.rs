//! Async import/export job contracts shared by semantic runtimes and API/CLI
//! layers.
//!
//! Jobs are explicit, content-addressed and resumable: a job spec binds the
//! semantic snapshot, target object, batch size, failure policy and (for
//! export) the materialization plan identity.  The status state machine is
//! deterministic and fail-closed for terminal states; runtime persistence and
//! file/SQL execution live in `dendro-semantic` (never implicitly triggered by
//! compile/sync/activate).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use dendro_ir::crypto::sha256;
use dendro_ir::meta::{MetaError, MetaResult};

/// Version stamped on serialized async job specs/checkpoints.
pub const ASYNC_JOB_SPEC_VERSION: u32 = 1;
/// Version stamped on persisted async job checkpoints.
pub const ASYNC_JOB_CHECKPOINT_FORMAT_VERSION: u32 = 1;

/// Direction of an asynchronous import/export job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsyncJobKind {
    Import,
    Export,
}

impl AsyncJobKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Export => "export",
        }
    }
}

/// Persistent async job state machine.
///
/// Allowed transitions:
/// - `queued -> running | cancelled | rolled_back`
/// - `running -> paused | completed | failed | cancelled | rolled_back`
/// - `paused -> running | failed | cancelled | rolled_back`
/// - `failed -> running | cancelled | rolled_back`
/// - `completed -> rolled_back` (explicit rollback only)
/// - `cancelled | rolled_back` are terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsyncJobStatus {
    Queued,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
    RolledBack,
}

impl AsyncJobStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::RolledBack => "rolled_back",
        }
    }

    /// Whether this status is terminal for queued/run/resume operations.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::RolledBack)
    }

    /// Deterministic transition table; every other transition fails closed.
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Queued, Self::Running | Self::Cancelled | Self::RolledBack)
                | (
                    Self::Running,
                    Self::Paused
                        | Self::Completed
                        | Self::Failed
                        | Self::Cancelled
                        | Self::RolledBack
                )
                | (
                    Self::Paused,
                    Self::Running | Self::Failed | Self::Cancelled | Self::RolledBack
                )
                | (
                    Self::Failed,
                    Self::Running | Self::Cancelled | Self::RolledBack
                )
                | (Self::Completed, Self::RolledBack)
        )
    }
}

/// Supported import source formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportFormat {
    /// JSON array of row objects or export envelope with `rows` array.
    Json,
    /// Newline-delimited JSON objects.
    Ndjson,
    /// RFC 4180 CSV with a header row.
    Csv,
}

impl ImportFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Ndjson => "ndjson",
            Self::Csv => "csv",
        }
    }
}

/// Error policy when a batch/operation fails mid-job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsyncJobFailurePolicy {
    /// Persist failed checkpoint so caller can inspect/resume or rollback.
    Pause,
    /// Discard checkpoint/staged progress; explicit sink/artifact rollback is
    /// invoked for the failed job.
    Rollback,
}

impl Default for AsyncJobFailurePolicy {
    fn default() -> Self {
        Self::Pause
    }
}

impl AsyncJobFailurePolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Rollback => "rollback",
        }
    }
}

/// One explicit source-column/key to target semantic field mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFieldMapping {
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub required: bool,
}

impl ImportFieldMapping {
    pub fn new(source: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            target: target.into(),
            required: false,
        }
    }

    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }
}

/// Content-addressed async job specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncJobSpec {
    pub spec_version: u32,
    pub job_id: String,
    pub kind: AsyncJobKind,
    pub snapshot_id: String,
    pub content_hash: String,
    pub target_object_id: String,
    pub batch_size: usize,
    #[serde(default)]
    pub failure_policy: AsyncJobFailurePolicy,
    /// Source artifact path for `kind: import`.
    #[serde(default)]
    pub source_path: Option<String>,
    /// Destination artifact path for `kind: export`.
    #[serde(default)]
    pub output_path: Option<String>,
    #[serde(default)]
    pub import_format: Option<ImportFormat>,
    #[serde(default)]
    pub mappings: Vec<ImportFieldMapping>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub materialization_plan_id: Option<String>,
    #[serde(default)]
    pub materialization_plan_hash: Option<String>,
}

impl AsyncJobSpec {
    pub fn new(
        job_id: impl Into<String>,
        kind: AsyncJobKind,
        snapshot_id: impl Into<String>,
        content_hash: impl Into<String>,
        target_object_id: impl Into<String>,
        batch_size: usize,
    ) -> Self {
        Self {
            spec_version: ASYNC_JOB_SPEC_VERSION,
            job_id: job_id.into(),
            kind,
            snapshot_id: snapshot_id.into(),
            content_hash: content_hash.into(),
            target_object_id: target_object_id.into(),
            batch_size,
            failure_policy: AsyncJobFailurePolicy::Pause,
            source_path: None,
            output_path: None,
            import_format: None,
            mappings: Vec::new(),
            roles: Vec::new(),
            materialization_plan_id: None,
            materialization_plan_hash: None,
        }
    }

    pub fn with_failure_policy(mut self, policy: AsyncJobFailurePolicy) -> Self {
        self.failure_policy = policy;
        self
    }

    pub fn with_source_path(mut self, path: impl Into<String>) -> Self {
        self.source_path = Some(path.into());
        self
    }

    pub fn with_output_path(mut self, path: impl Into<String>) -> Self {
        self.output_path = Some(path.into());
        self
    }

    pub fn with_import_format(mut self, format: ImportFormat) -> Self {
        self.import_format = Some(format);
        self
    }

    pub fn with_mappings(mut self, mappings: Vec<ImportFieldMapping>) -> Self {
        self.mappings = mappings;
        self
    }

    pub fn with_roles<I, S>(mut self, roles: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.roles = roles.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_materialization_plan(
        mut self,
        plan_id: impl Into<String>,
        plan_hash: impl Into<String>,
    ) -> Self {
        self.materialization_plan_id = Some(plan_id.into());
        self.materialization_plan_hash = Some(plan_hash.into());
        self
    }

    /// Validate structural/kind-specific invariants and fail closed.
    pub fn validate(&self) -> MetaResult<()> {
        if self.spec_version != ASYNC_JOB_SPEC_VERSION {
            return Err(MetaError::new(format!(
                "unsupported async job spec version {} (expected {})",
                self.spec_version, ASYNC_JOB_SPEC_VERSION
            )));
        }
        if self.job_id.trim().is_empty() {
            return Err(MetaError::new("async job_id must be non-empty"));
        }
        if self.job_id.contains('\0') {
            return Err(MetaError::new("async job_id must not contain NUL bytes"));
        }
        if self.snapshot_id.trim().is_empty() || self.content_hash.trim().is_empty() {
            return Err(MetaError::new(
                "async job requires non-empty snapshot_id and content_hash",
            ));
        }
        if self.target_object_id.trim().is_empty() {
            return Err(MetaError::new("async job target_object_id must be non-empty"));
        }
        if self.batch_size == 0 {
            return Err(MetaError::new("async job batch_size must be positive"));
        }
        if self.roles.iter().any(|role| role.trim().is_empty()) {
            return Err(MetaError::new("async job roles must be non-empty"));
        }
        match self.kind {
            AsyncJobKind::Import => {
                let source = self
                    .source_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| {
                        MetaError::new("import job requires a non-empty source_path")
                    })?;
                if source.contains('\0') {
                    return Err(MetaError::new("import source_path must not contain NUL bytes"));
                }
                if self.output_path.is_some() {
                    return Err(MetaError::new(
                        "import job must not declare an output_path",
                    ));
                }
                if self.import_format.is_none() {
                    return Err(MetaError::new("import job requires import_format"));
                }
                if self.materialization_plan_id.is_some()
                    || self.materialization_plan_hash.is_some()
                {
                    return Err(MetaError::new(
                        "import job must not declare a materialization plan",
                    ));
                }
                let mut sources = BTreeSet::new();
                let mut targets = BTreeSet::new();
                for mapping in &self.mappings {
                    if mapping.source.trim().is_empty() || mapping.target.trim().is_empty() {
                        return Err(MetaError::new(
                            "import field mapping requires non-empty source and target",
                        ));
                    }
                    if !sources.insert(mapping.source.to_ascii_lowercase()) {
                        return Err(MetaError::new(format!(
                            "import field mapping repeats source `{}`",
                            mapping.source
                        )));
                    }
                    if !targets.insert(mapping.target.to_ascii_lowercase()) {
                        return Err(MetaError::new(format!(
                            "import field mapping repeats target `{}`",
                            mapping.target
                        )));
                    }
                }
            }
            AsyncJobKind::Export => {
                let output = self
                    .output_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| {
                        MetaError::new("export job requires a non-empty output_path")
                    })?;
                if output.contains('\0') {
                    return Err(MetaError::new("export output_path must not contain NUL bytes"));
                }
                if self.source_path.is_some() || self.import_format.is_some() {
                    return Err(MetaError::new(
                        "export job must not declare source_path or import_format",
                    ));
                }
                if !self.mappings.is_empty() {
                    return Err(MetaError::new(
                        "export job must not declare import field mappings",
                    ));
                }
                if self
                    .materialization_plan_id
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
                    || self
                        .materialization_plan_hash
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(str::is_empty)
                {
                    return Err(MetaError::new(
                        "export job requires materialization_plan_id and materialization_plan_hash",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Canonical SHA-256 hash binding the full job spec (idempotency/checkpoint
/// identity).
pub fn async_job_spec_hash(spec: &AsyncJobSpec) -> String {
    let json = serde_json::to_vec(spec).unwrap_or_default();
    sha256(&json)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Validate an async job spec (IR contract entry point).
pub fn validate_async_job_spec(spec: &AsyncJobSpec) -> MetaResult<()> {
    spec.validate()
}

/// Observable persisted progress of an async job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncJobProgress {
    pub job_id: String,
    pub kind: AsyncJobKind,
    pub spec_hash: String,
    pub snapshot_id: String,
    pub content_hash: String,
    pub target_object_id: String,
    pub batch_size: usize,
    pub total_records: usize,
    pub total_batches: usize,
    pub completed_batches: usize,
    pub processed_records: usize,
    pub status: AsyncJobStatus,
    #[serde(default)]
    pub failure: Option<String>,
    #[serde(default)]
    pub output_digest: Option<String>,
    #[serde(default)]
    pub plan_id: Option<String>,
    #[serde(default)]
    pub plan_hash: Option<String>,
}

/// Result returned by an explicit async job run/resume/rollback/cancel call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncJobReceipt {
    pub job_id: String,
    pub kind: AsyncJobKind,
    pub spec_hash: String,
    pub snapshot_id: String,
    pub content_hash: String,
    pub target_object_id: String,
    pub status: AsyncJobStatus,
    pub batches_executed: usize,
    pub resumed_from_batch: usize,
    pub processed_records: usize,
    pub total_records: usize,
    #[serde(default)]
    pub output_digest: Option<String>,
    #[serde(default)]
    pub plan_id: Option<String>,
    #[serde(default)]
    pub plan_hash: Option<String>,
    #[serde(default)]
    pub replayed: bool,
    #[serde(default)]
    pub rolled_back: bool,
    #[serde(default)]
    pub audit_recorded: bool,
}

/// Persistent audit event for async job lifecycle/batch transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncJobAuditEvent {
    pub action: String,
    pub job_id: String,
    pub kind: AsyncJobKind,
    pub status: AsyncJobStatus,
    #[serde(default)]
    pub batch_index: Option<usize>,
    pub completed_batches: usize,
    pub processed_records: usize,
    #[serde(default)]
    pub message: Option<String>,
}
