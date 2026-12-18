//! Keeps the split Allium specs honest: every file must parse with no errors or
//! warnings and produce no analyse findings.
//!
//! Skipped when the `allium` CLI is not installed, mirroring the bcanalyzer test.

use std::process::Command;

const SPECS: [&str; 10] = [
    "spec/logical.allium",
    "spec/execution.allium",
    "spec/wire.allium",
    "spec/sql-frontend.allium",
    "spec/e2e-restore.allium",
    "spec/metadata.allium",
    "spec/observability.allium",
    "spec/semantic.allium",
    "spec/api-projection.allium",
    "spec/query-governance.allium",
];

fn allium(command: &str, spec: &str) -> Option<String> {
    let output = Command::new("allium").args([command, spec]).output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[test]
fn specs_check_clean() {
    for spec in SPECS {
        let Some(text) = allium("check", spec) else {
            eprintln!("skipping: allium not found");
            return;
        };
        assert!(
            !text.contains("\"severity\": \"error\""),
            "{spec}: allium reported errors: {text}"
        );
        assert!(
            !text.contains("\"severity\": \"warning\""),
            "{spec}: allium reported warnings: {text}"
        );
    }
}

#[test]
fn specs_have_no_analyse_findings() {
    for spec in SPECS {
        let Some(text) = allium("analyse", spec) else {
            eprintln!("skipping: allium not found");
            return;
        };
        assert!(
            text.contains("\"findings\": []"),
            "{spec}: allium analyse findings: {text}"
        );
    }
}
