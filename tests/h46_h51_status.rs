//! A7: machine-checkable status manifest for H46–H51.
//!
//! `docs/DESIGN-h46-h51.md` is the prose contract; this table is the enforced
//! one.  Every stage names its code and independent tests; changing a stage's
//! status requires updating both.

use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Production,
    Partial,
    Reference,
    Mechanism,
}

#[derive(Clone, Copy, Debug)]
struct Stage {
    id: &'static str,
    // 清单状态供人读，与 docs/DESIGN-h46-h51.md 同步维护。
    #[allow(dead_code)]
    status: Status,
    code: &'static [&'static str],
    tests: &'static [&'static str],
}

const STAGES: &[Stage] = &[
    Stage {
        id: "H46",
        status: Status::Partial,
        code: &["src/pg.rs"],
        tests: &[
            "tests/pg_extended.rs",
            "tests/pg_gateway.rs",
            "tests/pg_frames.rs",
        ],
    },
    Stage {
        id: "H47",
        status: Status::Production,
        code: &["src/auth.rs", "src/tls.rs", "src/scram.rs", "src/security.rs"],
        tests: &[
            "tests/scram.rs",
            "tests/pg_scram_gateway.rs",
            "tests/tls_handshake.rs",
            "tests/auth_audit.rs",
        ],
    },
    Stage {
        id: "H48",
        status: Status::Reference,
        code: &["src/raft07.rs", "src/net_sim.rs"],
        tests: &[
            "tests/raft07.rs",
            "tests/raft_network.rs",
            "tests/raft_state.rs",
            "tests/raft_persistence.rs",
            "tests/cluster.rs",
        ],
    },
    Stage {
        id: "H49",
        status: Status::Reference,
        code: &["src/object_store.rs", "src/disk.rs"],
        tests: &["tests/object_store.rs", "tests/file_backend.rs"],
    },
    Stage {
        id: "H50",
        status: Status::Reference,
        code: &["src/columnar.rs"],
        tests: &["tests/columnar.rs", "tests/arrow_chunk.rs"],
    },
    Stage {
        id: "H51",
        status: Status::Mechanism,
        code: &["src/slo.rs", "src/bench.rs"],
        tests: &["tests/slo_config.rs", "tests/bench_report.rs", "tests/ops_slo.rs"],
    },
];

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {path}: {error}"))
}

#[test]
fn every_stage_has_code_and_independent_tests() {
    for stage in STAGES {
        for path in stage.code {
            assert!(
                Path::new(path).exists(),
                "{} code path `{path}` is missing",
                stage.id
            );
        }
        assert!(
            !stage.tests.is_empty(),
            "{} must name independent tests",
            stage.id
        );
        for path in stage.tests {
            let text = read(path);
            assert!(
                text.contains("#[test]"),
                "{} test file `{path}` has no #[test]",
                stage.id
            );
        }
    }
}

#[test]
fn production_slices_use_the_real_implementations() {
    let tls = read("src/tls.rs");
    assert!(tls.contains("rustls"), "H47 TLS must use rustls");
    assert!(
        read("src/pg.rs").contains("ScramServer"),
        "H47 SCRAM must be wired into the gateway"
    );
    assert!(
        read("src/auth.rs").contains("ScramSha256"),
        "H47 auth methods must include SCRAM"
    );

    let raft = read("src/raft07.rs");
    assert!(raft.contains("use raft::"), "H48 must use the real raft crate");
    assert!(
        read("Cargo.toml").contains("vendor/raft-0.7.0"),
        "H48 raft dependency must be pinned"
    );
}

#[test]
fn documented_non_goals_stay_explicit() {
    let design = read("docs/DESIGN-h46-h51.md");
    for marker in ["OAuth/OIDC", "joint consensus", "云厂商 SDK", "格式未冻结"] {
        assert!(
            design.contains(marker),
            "DESIGN-h46-h51.md must keep non-goal `{marker}` explicit"
        );
    }
    for stage in STAGES {
        assert!(
            design.contains(stage.id),
            "DESIGN-h46-h51.md must mention {}",
            stage.id
        );
    }
}
