//! Keeps AEF Allium specs honest: every file parses with zero errors/warnings
//! and zero analyse findings (skipped if `allium` is absent).

use std::path::PathBuf;
use std::process::Command;

const SPECS: [&str; 4] = [
    "spec/semantic.allium",
    "spec/api-projection.allium",
    "spec/query-governance.allium",
    "spec/aef-context.allium",
];

fn spec_path(spec: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(spec)
        .to_string_lossy()
        .into_owned()
}

fn allium(command: &str, spec: &str) -> Option<String> {
    let output = Command::new("allium")
        .args([command, &spec_path(spec)])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[test]
fn aef_specs_check_clean() {
    for spec in SPECS {
        let Some(text) = allium("check", spec) else {
            eprintln!("skipping: allium not found");
            return;
        };
        assert!(!text.contains("\"severity\": \"error\""), "{spec}: {text}");
        assert!(!text.contains("\"severity\": \"warning\""), "{spec}: {text}");
    }
}

#[test]
fn aef_specs_have_no_analyse_findings() {
    for spec in SPECS {
        let Some(text) = allium("analyse", spec) else {
            eprintln!("skipping: allium not found");
            return;
        };
        assert!(text.contains("\"findings\": []"), "{spec}: {text}");
    }
}
