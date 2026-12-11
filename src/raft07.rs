//! Real `raft 0.7` integration (H48).
//!
//! Vendored `raft`/`raft-proto` are used for the state machine; this wrapper
//! drives RawNode through campaign/propose/ready/advance for a single node.

use raft::eraftpb::ConfState;
use raft::prelude::Entry as RaftEntry;
use raft::storage::MemStorage;
use raft::{Config as RaftConfig, RawNode as RaftNode, StateRole};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub id: u32,
    pub election_tick: u64,
    pub heartbeat_tick: u64,
}

impl Config {
    pub fn new(id: u32) -> Self {
        Self {
            id,
            election_tick: 10,
            heartbeat_tick: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub index: u64,
    pub term: u64,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ready {
    pub entries: Vec<Entry>,
    pub committed_index: u64,
    pub is_leader: bool,
}

pub struct RawNode {
    inner: RaftNode<MemStorage>,
    applied: Vec<Entry>,
    last_ready: Ready,
}

impl RawNode {
    pub fn new(config: Config) -> Self {
        let raft_config = RaftConfig {
            id: config.id as u64,
            election_tick: config.election_tick as usize,
            heartbeat_tick: config.heartbeat_tick as usize,
            ..Default::default()
        };
        let storage = MemStorage::new_with_conf_state(ConfState::from((
            vec![config.id as u64],
            vec![],
        )));
        let inner = RaftNode::new(&raft_config, storage, &raft::default_logger())
            .expect("raft raw node");
        Self {
            inner,
            applied: Vec::new(),
            last_ready: Ready::default(),
        }
    }

    pub fn campaign(&mut self) {
        let _ = self.inner.campaign();
        self.drive();
    }

    pub fn is_leader(&self) -> bool {
        self.inner.raft.state == StateRole::Leader
    }

    pub fn term(&self) -> u64 {
        self.inner.raft.term
    }

    pub fn propose(&mut self, data: impl Into<Vec<u8>>) -> Result<u64, String> {
        self.inner
            .propose(vec![], data.into())
            .map_err(|error| error.to_string())?;
        self.drive();
        Ok(self.inner.raft.raft_log.last_index())
    }

    pub fn committed_index(&self) -> u64 {
        self.inner.raft.raft_log.committed
    }

    pub fn applied(&self) -> u64 {
        self.inner.raft.raft_log.applied
    }

    pub fn last_ready(&self) -> &Ready {
        &self.last_ready
    }

    /// Drain committed entries accumulated while driving RawNode.
    pub fn apply_committed(&mut self) -> Vec<Entry> {
        std::mem::take(&mut self.applied)
    }

    fn store(&self) -> MemStorage {
        self.inner.raft.raft_log.store.clone()
    }

    fn record(&mut self, entries: Vec<RaftEntry>) {
        for entry in entries {
            if entry.data.is_empty() {
                continue;
            }
            self.applied.push(Entry {
                index: entry.index,
                term: entry.term,
                data: entry.data.to_vec(),
            });
        }
    }

    fn drive(&mut self) {
        let mut committed = Vec::new();
        while self.inner.has_ready() {
            let store = self.store();
            let mut ready = self.inner.ready();
            if !ready.snapshot().is_empty() {
                let _ = store.wl().apply_snapshot(ready.snapshot().clone());
            }
            committed.extend(ready.take_committed_entries());
            if !ready.entries().is_empty() {
                let _ = store.wl().append(ready.entries());
            }
            if let Some(hard_state) = ready.hs() {
                store.wl().set_hardstate(hard_state.clone());
            }
            let mut light = self.inner.advance(ready);
            if let Some(commit) = light.commit_index() {
                store.wl().mut_hard_state().set_commit(commit);
            }
            committed.extend(light.take_committed_entries());
            self.inner.advance_apply();
        }
        self.record(committed);
        self.last_ready = Ready {
            entries: self.applied.clone(),
            committed_index: self.committed_index(),
            is_leader: self.is_leader(),
        };
    }
}
