//! Git-like transaction and branch model.
//!
//! Dendro stores immutable commits per branch instead of locking rows: a write
//! transaction records the commit it read (`base`) and commits a new commit whose
//! parent is that base.  A commit is accepted only when the branch head is still
//! the base (fast-forward); otherwise the caller must merge, exactly like a
//! non-fast-forward push.  Reads are snapshots and never block writers.
//!
//! Merging is a three-way diff from the merge base: a key changed on both sides
//! conflicts unless both sides produced the same row image.  Conflicts carry the
//! base/ours/theirs images, and a [`MergeCheck`] can reject a merge that would
//! break invariants spanning tables.

use std::collections::BTreeMap;

use crate::catalog_ir::{merge_ddl, DdlConflict, DdlStatement};
use crate::plan_key::fnv1a64;
use crate::scalar::Value;

pub use crate::meta::{MergePolicy, MergePolicyCatalog};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitId(pub u64);

/// A row image: the values of the row's columns in schema order.
pub type RowImage = Vec<Value>;

#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub id: CommitId,
    pub parents: Vec<CommitId>,
    pub branch: String,
    pub message: String,
    /// Commit time in epoch milliseconds; 0 when the writer did not record one.
    /// `AS OF <timestamp>` walks the first-parent chain using this field.
    pub at_ms: u64,
    /// Row-level changes carried by this commit (git-like patch).
    pub changes: Vec<Change>,
    /// Conflicts this merge could not apply.  They stay active until a later
    /// commit on the branch resolves them.
    pub conflicts: Vec<MergeConflict>,
    /// Conflicts this commit resolved.
    pub resolutions: Vec<Resolution>,
    /// Catalog changes (currently merge policies) carried by this commit.
    pub catalog: Vec<CatalogChange>,
    /// DDL statements carried by this commit.
    pub ddl: Vec<DdlStatement>,
    /// Catalog entries this merge could not apply.
    pub catalog_conflicts: Vec<CatalogConflict>,
    /// Catalog conflicts this commit resolved.
    pub catalog_resolutions: Vec<CatalogResolution>,
}

/// A catalog conflict resolution recorded on a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogResolution {
    pub table: Option<u32>,
}

/// One entry of a branch's catalog change log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogHistoryEntry {
    pub commit: CommitId,
    /// `None` for the global catalog-conflict policy.
    pub table: Option<u32>,
    /// `None` means the entry was cleared (back to "never set").
    pub policy: Option<MergePolicy>,
    pub at_ms: u64,
}

/// A catalog-level change carried by a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogChange {
    SetMergePolicy { table: u32, policy: MergePolicy },
    ClearMergePolicy { table: u32 },
    SetCatalogConflictPolicy { policy: MergePolicy },
    ClearCatalogConflictPolicy,
}

/// How a catalog conflict is settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogResolutionAction {
    /// Keep the target branch's state (no catalog change).
    Keep,
    Set(MergePolicy),
    /// Restore the "never set" state.
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeOp {
    Insert,
    Update,
    Delete,
}

/// One row-level change: `(table, key)`, the operation, and the row image
/// before and after it.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub table: u32,
    pub key: i64,
    pub op: ChangeOp,
    /// Row before the change; `None` for an insert or when the writer did not
    /// record it.
    pub before: Option<RowImage>,
    /// Row after the change; `None` for a delete or when the writer did not
    /// record it.
    pub after: Option<RowImage>,
}

impl Change {
    pub fn insert(table: u32, key: i64, row: RowImage) -> Self {
        Self {
            table,
            key,
            op: ChangeOp::Insert,
            before: None,
            after: Some(row),
        }
    }

    pub fn update(table: u32, key: i64, before: RowImage, after: RowImage) -> Self {
        Self {
            table,
            key,
            op: ChangeOp::Update,
            before: Some(before),
            after: Some(after),
        }
    }

    pub fn delete(table: u32, key: i64, before: RowImage) -> Self {
        Self {
            table,
            key,
            op: ChangeOp::Delete,
            before: Some(before),
            after: None,
        }
    }

    /// An operation-only change (no row images).  A merge treats these
    /// conservatively: two unknown updates or inserts on the same key conflict,
    /// because equality cannot be proven.
    pub fn op_only(table: u32, key: i64, op: ChangeOp) -> Self {
        Self {
            table,
            key,
            op,
            before: None,
            after: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// Reads see the commit they started from; writes never block reads.
    Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadTxn {
    pub branch: String,
    pub snapshot: CommitId,
    pub isolation: Isolation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteTxn {
    pub branch: String,
    /// Commit the transaction read from.
    pub base: CommitId,
    /// Head observed at begin; the commit must still be on top of it.
    pub expected_head: CommitId,
    pub isolation: Isolation,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TxnError {
    UnknownBranch(String),
    UnknownCommit(CommitId),
    BranchExists(String),
    EmptyCommit,
    /// The branch moved since the transaction began: merge before committing.
    NonFastForward {
        expected: CommitId,
        actual: CommitId,
    },
    /// A commit must reference at least one parent that exists.
    DanglingParent(CommitId),
    /// Two branches changed the same row differently.  Every conflict is
    /// returned with the merge base and both sides' row images.
    Conflicts(Vec<MergeConflict>),
    /// A merge validator rejected the merged change set (invariant across
    /// tables, e.g. an entity whose parent row disappeared).
    InvariantViolation(String),
    /// `RESOLVE` named a row that has no active conflict on this branch.
    UnknownConflict { table: u32, key: i64 },
    /// `RESOLVE CATALOG` named a table with no active catalog conflict.
    UnknownCatalogConflict { table: Option<u32> },
    /// Both branches changed the same DDL object differently.
    DdlConflicts(Vec<DdlConflict>),
    /// A literal resolution row does not match the existing row's shape.
    RowImageMismatch { expected: usize, actual: usize },
    /// Two branches changed the same catalog entry differently.
    CatalogConflicts(Vec<CatalogConflict>),
    /// The chosen side of a conflict carries no row image, so it cannot be
    /// applied without inventing one.
    MissingRowImage { table: u32, key: i64 },
    /// `main` cannot be dropped: it is the root of every branch.
    ProtectedBranch(String),
    /// An `AS OF` literal that is neither a commit id nor a timestamp.
    BadAsOf(String),
}

impl std::fmt::Display for TxnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TxnError::UnknownBranch(name) => write!(f, "unknown branch `{name}`"),
            TxnError::UnknownCommit(id) => write!(f, "unknown commit {id:?}"),
            TxnError::BranchExists(name) => write!(f, "branch `{name}` already exists"),
            TxnError::EmptyCommit => write!(f, "a commit must add at least one parent"),
            TxnError::NonFastForward { expected, actual } => write!(
                f,
                "branch moved: expected head {expected:?}, found {actual:?}"
            ),
            TxnError::DanglingParent(id) => write!(f, "parent {id:?} does not exist"),
            TxnError::Conflicts(conflicts) => match conflicts.first() {
                Some(first) => write!(
                    f,
                    "merge conflicts on {} row(s); first: table {} key {}",
                    conflicts.len(),
                    first.table,
                    first.key
                ),
                None => write!(f, "merge conflicts"),
            },
            TxnError::InvariantViolation(message) => {
                write!(f, "merge would break an invariant: {message}")
            }
            TxnError::UnknownConflict { table, key } => {
                write!(f, "no active conflict on table {table} key {key}")
            }
            TxnError::UnknownCatalogConflict { table } => match table {
                Some(table) => write!(f, "no active catalog conflict on table {table}"),
                None => write!(f, "no active catalog conflict on the global policy"),
            },
            TxnError::RowImageMismatch { expected, actual } => write!(
                f,
                "resolution row has {actual} columns, expected {expected}"
            ),
            TxnError::DdlConflicts(conflicts) => match conflicts.first() {
                Some(first) => write!(
                    f,
                    "DDL conflicts on {} object(s); first: {}",
                    conflicts.len(),
                    first.table
                ),
                None => write!(f, "DDL conflicts"),
            },
            TxnError::CatalogConflicts(conflicts) => match conflicts.first() {
                Some(first) => write!(
                    f,
                    "catalog conflicts on {} entry(ies); first: {} base {} ours {} theirs {}",
                    conflicts.len(),
                    first
                        .table
                        .map_or_else(|| "global policy".to_string(), |table| format!("table {table}")),
                    show_policy(first.base),
                    show_policy(first.ours),
                    show_policy(first.theirs)
                ),
                None => write!(f, "catalog conflicts"),
            },
            TxnError::MissingRowImage { table, key } => write!(
                f,
                "conflict on table {table} key {key} has no row image for the chosen side"
            ),
            TxnError::ProtectedBranch(name) => write!(f, "cannot drop branch `{name}`"),
            TxnError::BadAsOf(raw) => write!(
                f,
                "`AS OF {raw}` is neither a commit id nor a timestamp"
            ),
        }
    }
}

impl std::error::Error for TxnError {}

/// A conflict resolution recorded on a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub table: u32,
    pub key: i64,
}

/// Result of a merge that records conflicts instead of aborting.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeOutcome {
    pub commit: CommitId,
    /// Changes that merged cleanly and were applied by the commit.
    pub changes: Vec<Change>,
    /// Conflicts left for `RESOLVE`.
    pub conflicts: Vec<MergeConflict>,
    /// Catalog conflicts left for `RESOLVE CATALOG`.
    pub catalog_conflicts: Vec<CatalogConflict>,
}

/// One row that both sides changed differently.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeConflict {
    pub table: u32,
    pub key: i64,
    /// Row at the merge base, when the history still knows it.
    pub base: Option<RowImage>,
    pub ours: Option<RowImage>,
    pub theirs: Option<RowImage>,
    pub ours_op: ChangeOp,
    pub theirs_op: ChangeOp,
}

/// A catalog entry both sides changed differently.  `table = None` means the
/// global catalog-conflict policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogConflict {
    pub table: Option<u32>,
    /// `None` = the entry was never set on that side.
    pub base: Option<MergePolicy>,
    pub ours: Option<MergePolicy>,
    pub theirs: Option<MergePolicy>,
}

/// Outcome of merging two change sets.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MergeResult {
    pub changes: Vec<Change>,
    pub conflicts: Vec<MergeConflict>,
    /// Catalog changes the merge must apply to the merge commit.
    pub catalog: Vec<CatalogChange>,
    /// Catalog entries both sides changed differently.
    pub catalog_conflicts: Vec<CatalogConflict>,
}

/// Pre-commit validator for a merge.
///
/// It sees the whole merge diff across tables, which is where cross-table
/// invariants can be checked; returning an error aborts the merge.
pub trait MergeCheck {
    fn check(&self, graph: &CommitGraph, merged: &[Change]) -> Result<(), TxnError>;
}

impl<F> MergeCheck for F
where
    F: Fn(&CommitGraph, &[Change]) -> Result<(), TxnError>,
{
    fn check(&self, graph: &CommitGraph, merged: &[Change]) -> Result<(), TxnError> {
        self(graph, merged)
    }
}

/// Default validator: every conflict-free merge is accepted.
pub struct AcceptAll;

impl MergeCheck for AcceptAll {
    fn check(&self, _graph: &CommitGraph, _merged: &[Change]) -> Result<(), TxnError> {
        Ok(())
    }
}

/// The resolution of a `LAST_WRITER_WINS` conflict: the winning side's change.
fn winner_change(conflict: &MergeConflict, ours_wins: bool) -> Change {
    let (op, after) = if ours_wins {
        (conflict.ours_op, conflict.ours.clone())
    } else {
        (conflict.theirs_op, conflict.theirs.clone())
    };
    Change {
        table: conflict.table,
        key: conflict.key,
        op,
        before: conflict.base.clone(),
        after,
    }
}

fn show_policy(policy: Option<MergePolicy>) -> String {
    policy.map_or_else(|| "unset".to_string(), |policy| format!("{policy:?}"))
}

/// Effective change for a merge's unresolved conflict: the target branch's row
/// stays, so folds and diffs must not let the other side's history overwrite it.
fn conflict_pin(conflict: &MergeConflict) -> Change {
    match &conflict.ours {
        Some(row) => Change {
            table: conflict.table,
            key: conflict.key,
            op: ChangeOp::Update,
            before: conflict.base.clone(),
            after: Some(row.clone()),
        },
        None => Change {
            table: conflict.table,
            key: conflict.key,
            op: ChangeOp::Delete,
            before: conflict.base.clone(),
            after: None,
        },
    }
}

/// Two changes converge only when they have the same effect.  Operation-only
/// changes have no row image, so only deletes can be proven equal.
fn same_effect(left: &Change, right: &Change) -> bool {
    if left.op != right.op {
        return false;
    }
    match (&left.after, &right.after) {
        (Some(left), Some(right)) => left == right,
        (None, None) => left.op == ChangeOp::Delete,
        _ => false,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommitGraph {
    commits: BTreeMap<CommitId, Commit>,
    branches: BTreeMap<String, CommitId>,
    /// Catalog state loaded from storage; branch commits carry deltas on top.
    base_catalog: MergePolicyCatalog,
}

impl CommitGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn head(&self, branch: &str) -> Option<CommitId> {
        self.branches.get(branch).copied()
    }

    pub fn commit(&self, id: CommitId) -> Option<&Commit> {
        self.commits.get(&id)
    }

    pub fn branch_names(&self) -> Vec<&str> {
        self.branches.keys().map(String::as_str).collect()
    }

    /// Record a merge-policy change as a commit on `branch` (the catalog entry
    /// is versioned and auditable like any other commit).
    pub fn set_merge_policy(
        &mut self,
        branch: &str,
        table: u32,
        policy: MergePolicy,
    ) -> Result<CommitId, TxnError> {
        self.set_merge_policy_at(branch, table, policy, 0)
    }

    /// Same as [`Self::set_merge_policy`] with an explicit commit timestamp.
    pub fn set_merge_policy_at(
        &mut self,
        branch: &str,
        table: u32,
        policy: MergePolicy,
        at_ms: u64,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .head(branch)
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        let message = format!("set merge policy table {table} {policy:?}");
        self.new_commit_full(
            vec![head],
            branch,
            &message,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![CatalogChange::SetMergePolicy { table, policy }],
            Vec::new(),
            Vec::new(),
            at_ms,
        )
    }

    /// Drop an explicit table policy, restoring "never set".
    pub fn clear_merge_policy(&mut self, branch: &str, table: u32) -> Result<CommitId, TxnError> {
        let head = self
            .head(branch)
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        self.new_commit_full(
            vec![head],
            branch,
            &format!("clear merge policy table {table}"),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![CatalogChange::ClearMergePolicy { table }],
            Vec::new(),
            Vec::new(),
            0,
        )
    }

    /// Drop the explicit global catalog-conflict policy.
    pub fn clear_catalog_conflict_policy(
        &mut self,
        branch: &str,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .head(branch)
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        self.new_commit_full(
            vec![head],
            branch,
            "clear catalog conflict policy",
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![CatalogChange::ClearCatalogConflictPolicy],
            Vec::new(),
            Vec::new(),
            0,
        )
    }

    /// Effective merge policy at the branch head.
    pub fn merge_policy(&self, branch: &str, table: u32) -> MergePolicy {
        self.catalog_at(branch).get(table)
    }

    /// Record the policy that arbitrates catalog (policy-vs-policy) conflicts.
    pub fn set_catalog_conflict_policy(
        &mut self,
        branch: &str,
        policy: MergePolicy,
    ) -> Result<CommitId, TxnError> {
        self.set_catalog_conflict_policy_at(branch, policy, 0)
    }

    /// Same as [`Self::set_catalog_conflict_policy`] with an explicit timestamp.
    pub fn set_catalog_conflict_policy_at(
        &mut self,
        branch: &str,
        policy: MergePolicy,
        at_ms: u64,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .head(branch)
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        let message = format!("set catalog conflict policy {policy:?}");
        self.new_commit_full(
            vec![head],
            branch,
            &message,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![CatalogChange::SetCatalogConflictPolicy { policy }],
            Vec::new(),
            Vec::new(),
            at_ms,
        )
    }

    /// Effective policy for catalog conflicts at the branch head.
    pub fn catalog_conflict_policy(&self, branch: &str) -> MergePolicy {
        self.catalog_at(branch).conflict_policy()
    }

    /// Catalog snapshot at a branch head: the installed base catalog plus every
    /// catalog change on the branch's first-parent chain.
    pub fn catalog_at(&self, branch: &str) -> MergePolicyCatalog {
        self.head(branch)
            .map_or_else(|| self.base_catalog.clone(), |head| self.catalog_at_commit(head))
    }

    /// Catalog snapshot at a specific commit (its first-parent state).
    pub fn catalog_at_commit(&self, commit: CommitId) -> MergePolicyCatalog {
        let mut catalog = self.base_catalog.clone();
        for id in self.first_parent_history(commit) {
            let Some(entry) = self.commits.get(&id) else {
                continue;
            };
            for change in &entry.catalog {
                match change {
                    CatalogChange::SetMergePolicy { table, policy } => catalog.set(*table, *policy),
                    CatalogChange::ClearMergePolicy { table } => catalog.clear(*table),
                    CatalogChange::SetCatalogConflictPolicy { policy } => {
                        catalog.set_conflict_policy(*policy);
                    }
                    CatalogChange::ClearCatalogConflictPolicy => catalog.clear_conflict_policy(),
                }
            }
        }
        catalog
    }

    /// Three-way merge of catalog entries: value-level comparison of the
    /// snapshot at the merge base, ours and theirs.
    fn merge_catalog(
        &self,
        base: Option<CommitId>,
        ours: CommitId,
        theirs: CommitId,
    ) -> (Vec<CatalogChange>, Vec<CatalogConflict>) {
        let base_catalog = base.map_or_else(
            || self.base_catalog.clone(),
            |base| self.catalog_at_commit(base),
        );
        let ours_catalog = self.catalog_at_commit(ours);
        let theirs_catalog = self.catalog_at_commit(theirs);
        let mut tables: std::collections::BTreeSet<u32> =
            ours_catalog.entries().keys().copied().collect();
        tables.extend(theirs_catalog.entries().keys().copied());
        tables.extend(base_catalog.entries().keys().copied());

        let mut changes = Vec::new();
        let mut conflicts = Vec::new();
        for table in tables {
            // Raw values: unset and an explicit `Abort` are different states.
            let base_raw = base_catalog.raw(table);
            let ours_raw = ours_catalog.raw(table);
            let theirs_raw = theirs_catalog.raw(table);
            match (ours_raw != base_raw, theirs_raw != base_raw) {
                (false, false) => {}
                (true, false) => {
                    if let Some(policy) = ours_raw {
                        changes.push(CatalogChange::SetMergePolicy { table, policy });
                    }
                }
                (false, true) => match theirs_raw {
                    Some(policy) => changes.push(CatalogChange::SetMergePolicy { table, policy }),
                    None => changes.push(CatalogChange::ClearMergePolicy { table }),
                },
                (true, true) if ours_raw == theirs_raw => {
                    if let Some(policy) = ours_raw {
                        changes.push(CatalogChange::SetMergePolicy { table, policy });
                    }
                }
                (true, true) => conflicts.push(CatalogConflict {
                    table: Some(table),
                    base: base_raw,
                    ours: ours_raw,
                    theirs: theirs_raw,
                }),
            }
        }

        // The global catalog-conflict policy is merged the same way.
        let base_raw = base_catalog.conflict_policy_raw();
        let ours_raw = ours_catalog.conflict_policy_raw();
        let theirs_raw = theirs_catalog.conflict_policy_raw();
        match (ours_raw != base_raw, theirs_raw != base_raw) {
            (false, false) => {}
            (true, false) => {}
            (false, true) => match theirs_raw {
                Some(policy) => changes.push(CatalogChange::SetCatalogConflictPolicy { policy }),
                None => changes.push(CatalogChange::ClearCatalogConflictPolicy),
            },
            (true, true) if ours_raw == theirs_raw => {}
            (true, true) => conflicts.push(CatalogConflict {
                table: None,
                base: base_raw,
                ours: ours_raw,
                theirs: theirs_raw,
            }),
        }
        (changes, conflicts)
    }

    /// Install a catalog loaded from storage.  Branch commits apply on top, so
    /// calling this with the latest snapshot is idempotent.
    pub fn install_catalog(&mut self, catalog: MergePolicyCatalog) {
        self.base_catalog = catalog;
    }

    pub fn base_catalog(&self) -> &MergePolicyCatalog {
        &self.base_catalog
    }

    fn first_parent_history(&self, head: CommitId) -> Vec<CommitId> {
        let mut chain = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut current = Some(head);
        while let Some(id) = current {
            if !seen.insert(id) {
                break;
            }
            chain.push(id);
            current = self
                .commits
                .get(&id)
                .and_then(|commit| commit.parents.first().copied());
        }
        chain.reverse();
        chain
    }

    /// Create a branch pointing at `from` (or at nothing for a new root).
    pub fn create_branch(
        &mut self,
        name: impl Into<String>,
        from: Option<CommitId>,
    ) -> Result<CommitId, TxnError> {
        let name = name.into();
        if self.branches.contains_key(&name) {
            return Err(TxnError::BranchExists(name));
        }
        let head = match from {
            Some(id) => {
                if !self.commits.contains_key(&id) {
                    return Err(TxnError::UnknownCommit(id));
                }
                id
            }
            None => self.new_commit(Vec::new(), &name, "root")?,
        };
        self.branches.insert(name, head);
        Ok(head)
    }

    /// Commit on top of the current head; fails when `parents` does not extend
    /// the branch head (the git non-fast-forward case).
    pub fn commit_on(
        &mut self,
        branch: &str,
        parents: Vec<CommitId>,
        message: impl Into<String>,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .branches
            .get(branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        if !parents.contains(&head) {
            return Err(TxnError::NonFastForward {
                expected: head,
                actual: parents.first().copied().unwrap_or(head),
            });
        }
        self.new_commit(parents, branch, &message.into())
    }

    fn new_commit(
        &mut self,
        parents: Vec<CommitId>,
        branch: &str,
        message: &str,
    ) -> Result<CommitId, TxnError> {
        self.new_commit_with(parents, branch, message, Vec::new())
    }

    fn new_commit_with(
        &mut self,
        parents: Vec<CommitId>,
        branch: &str,
        message: &str,
        changes: Vec<Change>,
    ) -> Result<CommitId, TxnError> {
        self.new_commit_at(parents, branch, message, changes, 0)
    }

    fn new_commit_at(
        &mut self,
        parents: Vec<CommitId>,
        branch: &str,
        message: &str,
        changes: Vec<Change>,
        at_ms: u64,
    ) -> Result<CommitId, TxnError> {
        self.new_commit_full(
            parents,
            branch,
            message,
            changes,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            at_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_commit_full(
        &mut self,
        parents: Vec<CommitId>,
        branch: &str,
        message: &str,
        changes: Vec<Change>,
        conflicts: Vec<MergeConflict>,
        resolutions: Vec<Resolution>,
        catalog: Vec<CatalogChange>,
        catalog_conflicts: Vec<CatalogConflict>,
        catalog_resolutions: Vec<CatalogResolution>,
        at_ms: u64,
    ) -> Result<CommitId, TxnError> {
        if !parents.is_empty() {
            for parent in &parents {
                if !self.commits.contains_key(parent) {
                    return Err(TxnError::DanglingParent(*parent));
                }
            }
        }
        let mut seed = String::new();
        for parent in &parents {
            seed.push_str(&format!("{:016x}:", parent.0));
        }
        seed.push_str(branch);
        seed.push(':');
        seed.push_str(message);
        let mut id = CommitId(fnv1a64(seed.as_bytes()));
        // Content-addressed ids can collide for identical messages; nudge until
        // the id is free so two commits never alias.
        while self.commits.contains_key(&id) {
            id = CommitId(id.0.wrapping_add(1));
        }
        let commit = Commit {
            id,
            parents,
            branch: branch.to_string(),
            message: message.to_string(),
            at_ms,
            changes,
            conflicts,
            resolutions,
            catalog,
            ddl: Vec::new(),
            catalog_conflicts,
            catalog_resolutions,
        };
        self.commits.insert(id, commit);
        self.branches.insert(branch.to_string(), id);
        Ok(id)
    }

    /// Commit DDL statements on a branch (the catalog change is part of the
    /// commit, so it merges like any other branch state).
    pub fn commit_ddl_on(
        &mut self,
        branch: &str,
        parents: Vec<CommitId>,
        message: impl Into<String>,
        ddl: Vec<DdlStatement>,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .branches
            .get(branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        if !parents.contains(&head) {
            return Err(TxnError::NonFastForward {
                expected: head,
                actual: parents.first().copied().unwrap_or(head),
            });
        }
        let id = self.new_commit_with(parents, branch, &message.into(), Vec::new())?;
        if let Some(commit) = self.commits.get_mut(&id) {
            commit.ddl = ddl;
        }
        Ok(id)
    }

    /// DDL statements visible at a branch head (first-parent state).
    pub fn ddl_at(&self, branch: &str) -> Vec<DdlStatement> {
        self.head(branch)
            .map(|head| self.ddl_of_commit(head))
            .unwrap_or_default()
    }

    /// Ordered DDL replay for a branch: every DDL statement in commit order,
    /// with exact duplicates suppressed.  Use this (not [`Self::ddl_at`]) when
    /// applying DDL to a catalog, because CREATE and ALTER share one DDL key.
    pub fn ddl_history(&self, branch: &str) -> Vec<DdlStatement> {
        self.head(branch)
            .map(|head| self.ddl_history_of_commit(head))
            .unwrap_or_default()
    }

    fn ddl_history_of_commit(&self, commit: CommitId) -> Vec<DdlStatement> {
        let mut statements: Vec<DdlStatement> = Vec::new();
        for id in self.first_parent_history(commit) {
            if let Some(entry) = self.commits.get(&id) {
                for statement in &entry.ddl {
                    if !statements.contains(statement) {
                        statements.push(statement.clone());
                    }
                }
            }
        }
        statements
    }

    fn ddl_of_commit(&self, commit: CommitId) -> Vec<DdlStatement> {
        // Preserve first-seen order: applying DDL must see CREATE before ALTER.
        // Later statements on the same key replace earlier ones (last write wins)
        // without changing the key's position.
        let mut order: Vec<crate::catalog_ir::DdlKey> = Vec::new();
        let mut statements: BTreeMap<crate::catalog_ir::DdlKey, DdlStatement> = BTreeMap::new();
        for id in self.first_parent_history(commit) {
            if let Some(entry) = self.commits.get(&id) {
                for statement in &entry.ddl {
                    let key = crate::catalog_ir::ddl_key(statement);
                    if !statements.contains_key(&key) {
                        order.push(key.clone());
                    }
                    statements.insert(key, statement.clone());
                }
            }
        }
        order
            .into_iter()
            .filter_map(|key| statements.remove(&key))
            .collect()
    }

    fn merged_ddl(&self, head: CommitId, other: CommitId) -> Result<Vec<DdlStatement>, TxnError> {
        let base = self.merge_base(head, other);
        let base_ddl = base.map(|base| self.ddl_of_commit(base)).unwrap_or_default();
        let merge = merge_ddl(&base_ddl, &self.ddl_of_commit(head), &self.ddl_of_commit(other));
        if !merge.conflicts.is_empty() {
            return Err(TxnError::DdlConflicts(merge.conflicts));
        }
        Ok(merge.statements)
    }

    /// Commit with row-level changes attached (a patch).
    pub fn commit_changes_on(
        &mut self,
        branch: &str,
        parents: Vec<CommitId>,
        message: impl Into<String>,
        changes: Vec<Change>,
    ) -> Result<CommitId, TxnError> {
        self.commit_changes_on_at(branch, parents, message, changes, 0)
    }

    /// Patch commit with an explicit timestamp (used by `LAST_WRITER_WINS`).
    pub fn commit_changes_on_at(
        &mut self,
        branch: &str,
        parents: Vec<CommitId>,
        message: impl Into<String>,
        changes: Vec<Change>,
        at_ms: u64,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .branches
            .get(branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        if !parents.contains(&head) {
            return Err(TxnError::NonFastForward {
                expected: head,
                actual: parents.first().copied().unwrap_or(head),
            });
        }
        self.new_commit_at(parents, branch, &message.into(), changes, at_ms)
    }

    pub fn changes_of(&self, commit: CommitId) -> &[Change] {
        self.commits
            .get(&commit)
            .map(|commit| commit.changes.as_slice())
            .unwrap_or(&[])
    }

    /// Three-way merge: diff `ours` and `theirs` against their merge base and
    /// union the two change sets.  A key changed on both sides is a conflict
    /// unless both sides produced exactly the same row image.
    pub fn merge_changes(&self, ours: CommitId, theirs: CommitId) -> MergeResult {
        let base = self.merge_base(ours, theirs);
        let left = self.diff_from(base, ours);
        let right = self.diff_from(base, theirs);
        let keys: std::collections::BTreeSet<(u32, i64)> =
            left.keys().chain(right.keys()).copied().collect();
        let mut changes = Vec::new();
        let mut conflicts = Vec::new();
        for key in keys {
            match (left.get(&key), right.get(&key)) {
                (Some(left), None) => changes.push(left.clone()),
                (None, Some(right)) => changes.push(right.clone()),
                (Some(left), Some(right)) => {
                    if same_effect(left, right) {
                        changes.push(left.clone());
                    } else {
                        conflicts.push(MergeConflict {
                            table: key.0,
                            key: key.1,
                            base: base.and_then(|base| self.row_at(base, key.0, key.1)),
                            ours: left.after.clone(),
                            theirs: right.after.clone(),
                            ours_op: left.op,
                            theirs_op: right.op,
                        });
                    }
                }
                (None, None) => {}
            }
        }
        let (catalog, catalog_conflicts) = self.merge_catalog(base, ours, theirs);
        MergeResult {
            changes,
            conflicts,
            catalog,
            catalog_conflicts,
        }
    }

    /// Net changes of `tip` relative to `base` (or to the root when `base` is
    /// `None`).  Later commits win for the same key.
    fn diff_from(
        &self,
        base: Option<CommitId>,
        tip: CommitId,
    ) -> BTreeMap<(u32, i64), Change> {
        let mut out = BTreeMap::new();
        for commit in self.history_since(base, tip) {
            let Some(entry) = self.commits.get(&commit) else {
                continue;
            };
            for change in &entry.changes {
                out.insert((change.table, change.key), change.clone());
            }
            // A merge keeps ours for every unresolved conflict: without this
            // pin the second parent's change would win when the history is
            // folded in parent order.
            for conflict in &entry.conflicts {
                out.insert(
                    (conflict.table, conflict.key),
                    conflict_pin(conflict),
                );
            }
        }
        out
    }

    /// Commits reachable from `tip` but not from `base`, parents first.
    fn history_since(&self, base: Option<CommitId>, tip: CommitId) -> Vec<CommitId> {
        let excluded = base.map(|id| self.ancestors(id)).unwrap_or_default();
        let mut seen = std::collections::BTreeSet::new();
        let mut order = Vec::new();
        self.collect_history(tip, &excluded, &mut seen, &mut order);
        order
    }

    fn collect_history(
        &self,
        id: CommitId,
        excluded: &std::collections::BTreeSet<CommitId>,
        seen: &mut std::collections::BTreeSet<CommitId>,
        order: &mut Vec<CommitId>,
    ) {
        if excluded.contains(&id) || !seen.insert(id) {
            return;
        }
        if let Some(commit) = self.commits.get(&id) {
            for parent in &commit.parents {
                self.collect_history(*parent, excluded, seen, order);
            }
        }
        order.push(id);
    }

    /// Row image at `commit`, folding its ancestry.  `None` means the row does
    /// not exist (or no image was recorded).
    pub fn row_at(&self, commit: CommitId, table: u32, key: i64) -> Option<RowImage> {
        let mut row = None;
        for id in self.history_since(None, commit) {
            let Some(entry) = self.commits.get(&id) else {
                continue;
            };
            for change in &entry.changes {
                if change.table == table && change.key == key {
                    row = if change.op == ChangeOp::Delete {
                        None
                    } else {
                        change.after.clone()
                    };
                }
            }
            for conflict in &entry.conflicts {
                if conflict.table == table && conflict.key == key {
                    row = conflict.ours.clone();
                }
            }
        }
        row
    }

    /// Merge `other` into the branch, rejecting row-level conflicts.
    pub fn merge_write_checked(
        &mut self,
        txn: &WriteTxn,
        other: CommitId,
        message: impl Into<String>,
    ) -> Result<CommitId, TxnError> {
        self.merge_write_checked_with(txn, other, message, &AcceptAll)
    }

    /// Same as [`Self::merge_write_checked`], but runs `check` on the merged
    /// change set before the merge commit is written.
    ///
    /// A three-way merge only sees row-level changes.  Tables can depend on each
    /// other (foreign keys, an entity whose existence depends on a value another
    /// side changed), so an engine that keeps a materialized view should reject
    /// merges that break such invariants here: returning an error aborts the
    /// merge and no commit is created.
    pub fn merge_write_checked_with(
        &mut self,
        txn: &WriteTxn,
        other: CommitId,
        message: impl Into<String>,
        check: &dyn MergeCheck,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .branches
            .get(&txn.branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(txn.branch.clone()))?;
        if head != txn.expected_head {
            return Err(TxnError::NonFastForward {
                expected: txn.expected_head,
                actual: head,
            });
        }
        let merged = self.merge_changes(head, other);
        if !merged.conflicts.is_empty() {
            return Err(TxnError::Conflicts(merged.conflicts));
        }
        if !merged.catalog_conflicts.is_empty() {
            return Err(TxnError::CatalogConflicts(merged.catalog_conflicts));
        }
        check.check(self, &merged.changes)?;
        let ddl = self.merged_ddl(head, other)?;
        let commit = self.new_commit_full(
            vec![head, other],
            &txn.branch,
            &message.into(),
            merged.changes,
            Vec::new(),
            Vec::new(),
            merged.catalog,
            Vec::new(),
            Vec::new(),
            0,
        )?;
        if let Some(entry) = self.commits.get_mut(&commit) {
            entry.ddl = ddl;
        }
        Ok(commit)
    }

    /// Merge `other` into the branch, **recording** conflicts instead of
    /// aborting.  Conflicting keys keep the target branch's row; the merge
    /// commit lists them and [`Self::conflicts`] exposes them until a
    /// resolution commit lands.
    pub fn merge_write_recorded(
        &mut self,
        txn: &WriteTxn,
        other: CommitId,
        message: impl Into<String>,
    ) -> Result<MergeOutcome, TxnError> {
        self.merge_write_recorded_with(txn, other, message, &AcceptAll)
    }

    /// Recorded merge with a pre-commit invariant check.
    pub fn merge_write_recorded_with(
        &mut self,
        txn: &WriteTxn,
        other: CommitId,
        message: impl Into<String>,
        check: &dyn MergeCheck,
    ) -> Result<MergeOutcome, TxnError> {
        self.merge_commit_with(txn, other, message, check, false)
    }

    /// Merge consulting the per-table policy: conflicts on `Abort` tables fail
    /// the whole merge, conflicts on `Record` tables are written to the merge
    /// commit for `RESOLVE`, and `LastWriterWins` tables take the newer side
    /// without recording a conflict.
    pub fn merge_write_policy(
        &mut self,
        txn: &WriteTxn,
        other: CommitId,
        message: impl Into<String>,
    ) -> Result<MergeOutcome, TxnError> {
        self.merge_write_policy_with(txn, other, message, &AcceptAll)
    }

    pub fn merge_write_policy_with(
        &mut self,
        txn: &WriteTxn,
        other: CommitId,
        message: impl Into<String>,
        check: &dyn MergeCheck,
    ) -> Result<MergeOutcome, TxnError> {
        self.merge_commit_with(txn, other, message, check, true)
    }

    fn merge_commit_with(
        &mut self,
        txn: &WriteTxn,
        other: CommitId,
        message: impl Into<String>,
        check: &dyn MergeCheck,
        enforce_policy: bool,
    ) -> Result<MergeOutcome, TxnError> {
        let head = self
            .branches
            .get(&txn.branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(txn.branch.clone()))?;
        if head != txn.expected_head {
            return Err(TxnError::NonFastForward {
                expected: txn.expected_head,
                actual: head,
            });
        }
        let merged = self.merge_changes(head, other);
        let (changes, conflicts) = if enforce_policy {
            self.apply_merge_policies(&txn.branch, merged.changes, merged.conflicts, head, other)?
        } else {
            (merged.changes, merged.conflicts)
        };
        let (catalog, catalog_conflicts) = if enforce_policy {
            self.apply_catalog_policies(
                &txn.branch,
                merged.catalog,
                merged.catalog_conflicts,
                head,
                other,
            )?
        } else {
            (merged.catalog, merged.catalog_conflicts)
        };
        check.check(self, &changes)?;
        let ddl = self.merged_ddl(head, other)?;
        let commit = self.new_commit_full(
            vec![head, other],
            &txn.branch,
            &message.into(),
            changes.clone(),
            conflicts.clone(),
            Vec::new(),
            catalog,
            catalog_conflicts.clone(),
            Vec::new(),
            0,
        )?;
        if let Some(entry) = self.commits.get_mut(&commit) {
            entry.ddl = ddl;
        }
        Ok(MergeOutcome {
            commit,
            changes,
            conflicts,
            catalog_conflicts,
        })
    }

    /// Apply per-table policies to row conflicts: `Abort` fails the merge,
    /// `LastWriterWins` turns the conflict into the newer side's change, and
    /// `Record` keeps it for `RESOLVE`.
    fn apply_merge_policies(
        &self,
        branch: &str,
        changes: Vec<Change>,
        conflicts: Vec<MergeConflict>,
        ours: CommitId,
        theirs: CommitId,
    ) -> Result<(Vec<Change>, Vec<MergeConflict>), TxnError> {
        if conflicts
            .iter()
            .any(|conflict| self.merge_policy(branch, conflict.table) == MergePolicy::Abort)
        {
            return Err(TxnError::Conflicts(conflicts));
        }
        let mut changes = changes;
        let mut kept = Vec::new();
        for conflict in conflicts {
            match self.merge_policy(branch, conflict.table) {
                MergePolicy::LastWriterWins => {
                    let ours_wins = self.ours_wins(&conflict, ours, theirs);
                    changes.push(winner_change(&conflict, ours_wins));
                }
                _ => kept.push(conflict),
            }
        }
        Ok((changes, kept))
    }

    /// `LAST_WRITER_WINS`: compare the commits that produced each side's change
    /// (by `at_ms`, then commit id), not the branch tips.
    fn ours_wins(&self, conflict: &MergeConflict, ours: CommitId, theirs: CommitId) -> bool {
        let key = |commit: Option<CommitId>| {
            commit.map_or((0, 0), |id| {
                (self.commits.get(&id).map_or(0, |entry| entry.at_ms), id.0)
            })
        };
        let ours_key = key(self.last_change_commit(ours, conflict.table, conflict.key));
        let theirs_key = key(self.last_change_commit(theirs, conflict.table, conflict.key));
        ours_key >= theirs_key
    }

    fn last_change_commit(
        &self,
        tip: CommitId,
        table: u32,
        key: i64,
    ) -> Option<CommitId> {
        let mut found = None;
        for id in self.history_since(None, tip) {
            for change in self.changes_of(id) {
                if change.table == table && change.key == key {
                    found = Some(id);
                }
            }
        }
        found
    }

    /// Apply per-table policies to catalog conflicts, mirroring row conflicts:
    /// `Abort` fails the merge, `LastWriterWins` takes the newer policy change,
    /// `Record` keeps the conflict for `RESOLVE CATALOG`.
    fn apply_catalog_policies(
        &self,
        branch: &str,
        changes: Vec<CatalogChange>,
        conflicts: Vec<CatalogConflict>,
        ours: CommitId,
        theirs: CommitId,
    ) -> Result<(Vec<CatalogChange>, Vec<CatalogConflict>), TxnError> {
        // Catalog conflicts are arbitrated by their own policy: the table's
        // policy is the value being merged, so it cannot decide the merge.
        let policy = self.catalog_conflict_policy(branch);
        if !conflicts.is_empty() && policy == MergePolicy::Abort {
            return Err(TxnError::CatalogConflicts(conflicts));
        }
        let mut changes = changes;
        let mut kept = Vec::new();
        for conflict in conflicts {
            match policy {
                MergePolicy::LastWriterWins => {
                    let ours_wins = self.catalog_ours_wins(&conflict, ours, theirs);
                    let policy = if ours_wins { conflict.ours } else { conflict.theirs };
                    match (conflict.table, policy) {
                        (Some(table), Some(policy)) => {
                            changes.push(CatalogChange::SetMergePolicy { table, policy });
                        }
                        (Some(table), None) => {
                            changes.push(CatalogChange::ClearMergePolicy { table });
                        }
                        (None, Some(policy)) => {
                            changes.push(CatalogChange::SetCatalogConflictPolicy { policy });
                        }
                        (None, None) => changes.push(CatalogChange::ClearCatalogConflictPolicy),
                    }
                }
                _ => kept.push(conflict),
            }
        }
        Ok((changes, kept))
    }

    fn catalog_ours_wins(
        &self,
        conflict: &CatalogConflict,
        ours: CommitId,
        theirs: CommitId,
    ) -> bool {
        let key = |commit: Option<CommitId>| {
            commit.map_or((0, 0), |id| {
                (self.commits.get(&id).map_or(0, |entry| entry.at_ms), id.0)
            })
        };
        let ours_key = key(self.last_catalog_change_commit(ours, conflict.table));
        let theirs_key = key(self.last_catalog_change_commit(theirs, conflict.table));
        ours_key >= theirs_key
    }

    fn last_catalog_change_commit(
        &self,
        tip: CommitId,
        table: Option<u32>,
    ) -> Option<CommitId> {
        let mut found = None;
        for id in self.history_since(None, tip) {
            let Some(entry) = self.commits.get(&id) else {
                continue;
            };
            let touched = entry.catalog.iter().any(|change| match (change, table) {
                (CatalogChange::SetMergePolicy { table: t, .. }, Some(table)) => *t == table,
                (CatalogChange::SetCatalogConflictPolicy { .. }, None) => true,
                _ => false,
            });
            if touched {
                found = Some(id);
            }
        }
        found
    }

    /// Recorded catalog conflicts on a branch, cleared by `RESOLVE CATALOG`.
    pub fn catalog_conflicts(&self, branch: &str) -> Vec<CatalogConflict> {
        let Some(head) = self.head(branch) else {
            return Vec::new();
        };
        let mut active: BTreeMap<Option<u32>, CatalogConflict> = BTreeMap::new();
        for id in self.first_parent_history(head) {
            let Some(entry) = self.commits.get(&id) else {
                continue;
            };
            for conflict in &entry.catalog_conflicts {
                active.insert(conflict.table, *conflict);
            }
            for resolution in &entry.catalog_resolutions {
                active.remove(&resolution.table);
            }
        }
        active.into_values().collect()
    }

    /// Resolve one catalog conflict.
    pub fn commit_catalog_resolution(
        &mut self,
        txn: &WriteTxn,
        table: Option<u32>,
        action: CatalogResolutionAction,
        message: impl Into<String>,
    ) -> Result<CommitId, TxnError> {
        self.commit_catalog_resolutions(txn, vec![(table, action)], message)
    }

    /// Resolve several catalog conflicts in one commit (batch `RESOLVE CATALOG`).
    pub fn commit_catalog_resolutions(
        &mut self,
        txn: &WriteTxn,
        resolutions: Vec<(Option<u32>, CatalogResolutionAction)>,
        message: impl Into<String>,
    ) -> Result<CommitId, TxnError> {
        self.commit_resolutions(txn, Vec::new(), resolutions, message)
    }

    /// Position of `commit` on the branch's first-parent chain, if present.
    pub fn first_parent_position(&self, branch: &str, commit: CommitId) -> Option<usize> {
        let head = self.head(branch)?;
        self.first_parent_history(head)
            .iter()
            .position(|entry| *entry == commit)
    }

    /// Catalog change log of a branch (first-parent chain, oldest first).
    pub fn catalog_history(&self, branch: &str) -> Vec<CatalogHistoryEntry> {
        let Some(head) = self.head(branch) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for id in self.first_parent_history(head) {
            let Some(entry) = self.commits.get(&id) else {
                continue;
            };
            for change in &entry.catalog {
                let (table, policy) = match change {
                    CatalogChange::SetMergePolicy { table, policy } => (Some(*table), Some(*policy)),
                    CatalogChange::ClearMergePolicy { table } => (Some(*table), None),
                    CatalogChange::SetCatalogConflictPolicy { policy } => (None, Some(*policy)),
                    CatalogChange::ClearCatalogConflictPolicy => (None, None),
                };
                out.push(CatalogHistoryEntry {
                    commit: id,
                    table,
                    policy,
                    at_ms: entry.at_ms,
                });
            }
        }
        out
    }

    /// Resolve one conflict: record the resolution and, when `change` is given,
    /// apply it in the same commit.
    pub fn commit_resolution(
        &mut self,
        txn: &WriteTxn,
        table: u32,
        key: i64,
        change: Option<Change>,
        message: impl Into<String>,
    ) -> Result<CommitId, TxnError> {
        self.commit_resolutions(txn, vec![(table, key, change)], Vec::new(), message)
    }

    /// Resolve row and catalog conflicts in one commit.
    pub fn commit_resolutions(
        &mut self,
        txn: &WriteTxn,
        rows: Vec<(u32, i64, Option<Change>)>,
        catalog_resolutions: Vec<(Option<u32>, CatalogResolutionAction)>,
        message: impl Into<String>,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .branches
            .get(&txn.branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(txn.branch.clone()))?;
        if head != txn.expected_head {
            return Err(TxnError::NonFastForward {
                expected: txn.expected_head,
                actual: head,
            });
        }
        let mut changes = Vec::new();
        let mut resolutions = Vec::new();
        for (table, key, change) in rows {
            if let Some(change) = change {
                changes.push(change);
            }
            resolutions.push(Resolution { table, key });
        }
        let mut catalog = Vec::new();
        let mut catalog_resolutions_out = Vec::new();
        for (table, action) in catalog_resolutions {
            match (table, action) {
                (Some(table), CatalogResolutionAction::Set(policy)) => {
                    catalog.push(CatalogChange::SetMergePolicy { table, policy });
                }
                (Some(table), CatalogResolutionAction::Clear) => {
                    catalog.push(CatalogChange::ClearMergePolicy { table });
                }
                (None, CatalogResolutionAction::Set(policy)) => {
                    catalog.push(CatalogChange::SetCatalogConflictPolicy { policy });
                }
                (None, CatalogResolutionAction::Clear) => {
                    catalog.push(CatalogChange::ClearCatalogConflictPolicy);
                }
                (_, CatalogResolutionAction::Keep) => {}
            }
            catalog_resolutions_out.push(CatalogResolution { table });
        }
        self.new_commit_full(
            vec![head],
            &txn.branch,
            &message.into(),
            changes,
            Vec::new(),
            resolutions,
            catalog,
            Vec::new(),
            catalog_resolutions_out,
            0,
        )
    }

    /// Active conflicts on a branch: conflicts introduced by merge commits on
    /// its first-parent chain that no later commit resolved.
    pub fn conflicts(&self, branch: &str) -> Vec<MergeConflict> {
        let Some(head) = self.branches.get(branch).copied() else {
            return Vec::new();
        };
        let mut active: BTreeMap<(u32, i64), MergeConflict> = BTreeMap::new();
        for id in self.first_parent_history(head) {
            let Some(commit) = self.commits.get(&id) else {
                continue;
            };
            for conflict in &commit.conflicts {
                active.insert((conflict.table, conflict.key), conflict.clone());
            }
            for resolution in &commit.resolutions {
                active.remove(&(resolution.table, resolution.key));
            }
        }
        active.into_values().collect()
    }

    /// True when `ancestor` is reachable from `descendant` through parents.
    pub fn is_ancestor(&self, ancestor: CommitId, descendant: CommitId) -> bool {
        if ancestor == descendant {
            return true;
        }
        let mut stack = vec![descendant];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(current) = stack.pop() {
            if !seen.insert(current) {
                continue;
            }
            let Some(commit) = self.commits.get(&current) else {
                continue;
            };
            for parent in &commit.parents {
                if *parent == ancestor {
                    return true;
                }
                stack.push(*parent);
            }
        }
        false
    }

    /// Best common ancestor, preferring the most recent (shortest distance).
    pub fn merge_base(&self, left: CommitId, right: CommitId) -> Option<CommitId> {
        let left_ancestors = self.ancestors(left);
        let mut best: Option<(usize, CommitId)> = None;
        for ancestor in self.ancestors(right) {
            if left_ancestors.contains(&ancestor) {
                let distance = self.distance(ancestor, left).unwrap_or(usize::MAX);
                if best.is_none_or(|(current, _)| distance < current) {
                    best = Some((distance, ancestor));
                }
            }
        }
        best.map(|(_, id)| id)
    }

    fn ancestors(&self, start: CommitId) -> std::collections::BTreeSet<CommitId> {
        let mut out = std::collections::BTreeSet::new();
        let mut stack = vec![start];
        while let Some(current) = stack.pop() {
            if !out.insert(current) {
                continue;
            }
            if let Some(commit) = self.commits.get(&current) {
                stack.extend(commit.parents.iter().copied());
            }
        }
        out
    }

    fn distance(&self, ancestor: CommitId, descendant: CommitId) -> Option<usize> {
        if ancestor == descendant {
            return Some(0);
        }
        let mut frontier = vec![(descendant, 0usize)];
        let mut seen = std::collections::BTreeSet::new();
        while let Some((current, depth)) = frontier.pop() {
            if !seen.insert(current) {
                continue;
            }
            if let Some(commit) = self.commits.get(&current) {
                for parent in &commit.parents {
                    if *parent == ancestor {
                        return Some(depth + 1);
                    }
                    frontier.push((*parent, depth + 1));
                }
            }
        }
        None
    }

    pub fn begin_read(&self, branch: &str) -> Result<ReadTxn, TxnError> {
        let snapshot = self
            .branches
            .get(branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        Ok(ReadTxn {
            branch: branch.to_string(),
            snapshot,
            isolation: Isolation::Snapshot,
        })
    }

    pub fn begin_write(&self, branch: &str) -> Result<WriteTxn, TxnError> {
        let head = self
            .branches
            .get(branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        Ok(WriteTxn {
            branch: branch.to_string(),
            base: head,
            expected_head: head,
            isolation: Isolation::Snapshot,
        })
    }

    /// Commit a write transaction.  Rejects when the branch moved since begin,
    /// which is the optimistic conflict check: no locks were taken.
    pub fn commit_write(&mut self, txn: &WriteTxn, message: impl Into<String>) -> Result<CommitId, TxnError> {
        let head = self
            .branches
            .get(&txn.branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(txn.branch.clone()))?;
        if head != txn.expected_head {
            return Err(TxnError::NonFastForward {
                expected: txn.expected_head,
                actual: head,
            });
        }
        self.new_commit(vec![txn.base], &txn.branch, &message.into())
    }

    /// Resolve a conflict by writing a merge commit with both parents.
    pub fn merge_write(
        &mut self,
        txn: &WriteTxn,
        other: CommitId,
        message: impl Into<String>,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .branches
            .get(&txn.branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(txn.branch.clone()))?;
        // Unchecked resolution keeps ours for conflicting entries, but records
        // them so they remain visible to SHOW/RESOLVE.
        let merged = self.merge_changes(head, other);
        let commit = self.new_commit_full(
            vec![head, other],
            &txn.branch,
            &message.into(),
            Vec::new(),
            merged.conflicts.clone(),
            Vec::new(),
            merged.catalog,
            merged.catalog_conflicts.clone(),
            Vec::new(),
            0,
        )?;
        let ddl = self.merged_ddl(head, other).unwrap_or_default();
        if let Some(entry) = self.commits.get_mut(&commit) {
            entry.ddl = ddl;
        }
        Ok(commit)
    }

    /// Commit on a branch with an explicit timestamp (used by `CHECKPOINT AT`
    /// and by `AS OF <timestamp>` tests).  Same fast-forward check as
    /// [`Self::commit_on`].
    pub fn commit_on_at(
        &mut self,
        branch: &str,
        parents: Vec<CommitId>,
        message: impl Into<String>,
        at_ms: u64,
    ) -> Result<CommitId, TxnError> {
        let head = self
            .branches
            .get(branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        if !parents.contains(&head) {
            return Err(TxnError::NonFastForward {
                expected: head,
                actual: parents.first().copied().unwrap_or(head),
            });
        }
        let message = message.into();
        self.new_commit_at(parents, branch, &message, Vec::new(), at_ms)
    }

    /// Drop a branch reference.  `main` is protected, like in git.
    pub fn drop_branch(&mut self, name: &str) -> Result<(), TxnError> {
        if name == "main" {
            return Err(TxnError::ProtectedBranch(name.to_string()));
        }
        match self.branches.remove(name) {
            Some(_) => Ok(()),
            None => Err(TxnError::UnknownBranch(name.to_string())),
        }
    }

    /// Move a branch forward to `target` without creating a commit (fast
    /// forward).  Every commit reachable from `target` must extend the current
    /// head.
    pub fn fast_forward(&mut self, branch: &str, target: CommitId) -> Result<(), TxnError> {
        let head = self
            .branches
            .get(branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        if !self.commits.contains_key(&target) {
            return Err(TxnError::UnknownCommit(target));
        }
        if !self.is_ancestor(head, target) {
            return Err(TxnError::NonFastForward {
                expected: head,
                actual: target,
            });
        }
        self.branches.insert(branch.to_string(), target);
        Ok(())
    }

    /// Resolve an `AS OF` literal to a commit:
    ///
    /// - a 16-digit hex commit id names that commit exactly;
    /// - otherwise an epoch-millisecond or ISO-8601 UTC timestamp selects the
    ///   newest first-parent commit at or before it (`Ok(None)` when the
    ///   timestamp predates the branch root).
    ///
    /// Commits written without a timestamp are not addressable by time and are
    /// skipped by the history walk.
    pub fn resolve_as_of(
        &self,
        branch: &str,
        raw: &str,
    ) -> Result<Option<CommitId>, TxnError> {
        let literal = raw.trim().trim_matches(|c| c == '\'' || c == '"');
        // A 16-digit hex id is only taken as a commit when it exists; otherwise
        // it may be an all-digit epoch timestamp, so fall through to the time
        // walk (a typo then surfaces as `BadAsOf`).
        if let Some(id) = CommitId::from_hex(literal) {
            if self.commits.contains_key(&id) {
                return Ok(Some(id));
            }
        }
        let target =
            parse_as_of_ms(literal).map_err(|_| TxnError::BadAsOf(literal.to_string()))?;
        let mut current = self
            .branches
            .get(branch)
            .copied()
            .ok_or_else(|| TxnError::UnknownBranch(branch.to_string()))?;
        loop {
            let commit = self
                .commits
                .get(&current)
                .ok_or(TxnError::UnknownCommit(current))?;
            if commit.at_ms != 0 && commit.at_ms <= target {
                return Ok(Some(current));
            }
            match commit.parents.first() {
                Some(parent) => current = *parent,
                None => return Ok(None),
            }
        }
    }
}

impl CommitId {
    /// 16-digit lowercase hex, the external form used by `SHOW BRANCHES`.
    pub fn to_hex(self) -> String {
        format!("{:016x}", self.0)
    }

    /// Parse a 16-digit hex commit id (optionally `0x`-prefixed).
    pub fn from_hex(text: &str) -> Option<Self> {
        let text = text.strip_prefix("0x").unwrap_or(text);
        if text.len() != 16 || !text.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u64::from_str_radix(text, 16).ok().map(CommitId)
    }
}

/// `AS OF` timestamp: epoch milliseconds (all digits) or
/// `YYYY-MM-DD[ T]HH:MM[:SS[.mmm]]Z?`, interpreted as UTC.
fn parse_as_of_ms(raw: &str) -> Result<u64, ()> {
    let text = raw.trim();
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_digit()) {
        return text.parse::<u64>().map_err(|_| ());
    }
    let text = text.strip_suffix('Z').unwrap_or(text);
    let text = text.strip_suffix("+00:00").unwrap_or(text);
    let (date, time) = match text.split_once(['T', ' ']) {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    let mut parts = date.split('-');
    let (year, month, day) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(y), Some(m), Some(d), None) => (y, m, d),
        _ => return Err(()),
    };
    let year = year.parse::<i64>().map_err(|_| ())?;
    let month = month.parse::<u32>().map_err(|_| ())?;
    let day = day.parse::<u32>().map_err(|_| ())?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(());
    }
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut millis = 0i64;
    if let Some(time) = time {
        let (clock, fraction) = match time.split_once('.') {
            Some((clock, fraction)) => (clock, Some(fraction)),
            None => (time, None),
        };
        let fields: Vec<&str> = clock.split(':').collect();
        if fields.is_empty() || fields.len() > 3 {
            return Err(());
        }
        let parse = |value: &str| value.parse::<i64>().map_err(|_| ());
        hour = parse(fields[0])?;
        if let Some(value) = fields.get(1) {
            minute = parse(value)?;
        }
        if let Some(value) = fields.get(2) {
            second = parse(value)?;
        }
        if let Some(fraction) = fraction {
            if fraction.is_empty() || !fraction.chars().all(|c| c.is_ascii_digit()) {
                return Err(());
            }
            let head: String = fraction.chars().take(3).collect();
            millis = head.parse::<i64>().map_err(|_| ())? * 10i64.pow(3 - head.len() as u32);
        }
        if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..61).contains(&second) {
            return Err(());
        }
    }
    // Civil date to Unix days (Howard Hinnant, proleptic Gregorian).
    let yy = if month <= 2 { year - 1 } else { year };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let ms = ((days * 86_400 + hour * 3600 + minute * 60 + second) * 1_000) + millis;
    u64::try_from(ms).map_err(|_| ())
}
