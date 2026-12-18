//! AEF: application enhancement framework IR/spec contracts.
//!
//! AEF consumes the database IR (`dendro-ir`) types without making the
//! database IR depend on application-layer semantic, search, API projection,
//! query-governance or async-job contracts.  Text declarations remain the
//! authoritative source for AEF semantic objects; physical metadata stays in
//! `dendro-ir::meta`.

pub mod api_projection;
pub mod context;
pub mod import_export_job;
pub mod query_governance;
pub mod search;
pub mod semantic;
pub mod semantic_index;

pub use context::RewriteContext;
