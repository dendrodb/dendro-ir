//! H48: real raft 0.7 single-node lifecycle.

use dendro_ir::raft07::{Config, RawNode};

#[test]
fn a_single_node_campaigns_proposes_and_applies() {
    let mut node = RawNode::new(Config::new(1));
    assert!(!node.is_leader());
    assert!(node.propose(b"x").is_err());

    node.campaign();
    assert!(node.is_leader());
    assert_eq!(node.term(), 1);
    let index = node.propose(b"x").expect("propose");
    assert_eq!(index, 2, "leader campaign appends an empty entry first");

    let applied = node.apply_committed();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].data, b"x".to_vec());
    assert_eq!(node.committed_index(), 2);
    assert!(node.apply_committed().is_empty());
}

#[test]
fn proposals_get_monotonic_indexes() {
    let mut node = RawNode::new(Config::new(1));
    node.campaign();
    assert_eq!(node.propose(b"a").expect("a"), 2);
    node.apply_committed();
    assert_eq!(node.propose(b"b").expect("b"), 3);
}
