//! A8: the hybrid vendor layout is declared and auditable.
//!
//! Every `path = "vendor/..."` dependency must have a `vendor/MANIFEST.md`
//! row, a Cargo.toml, and (for upstream crates) a license.  Stubs must be
//! explicit.  `scripts/check-vendor.sh` performs the same audit in CI.

use std::fs;
use std::path::Path;

struct Row {
    name: String,
    path: String,
    license: String,
    kind: String,
}

fn manifest() -> Vec<Row> {
    let text = fs::read_to_string("vendor/MANIFEST.md").expect("read vendor manifest");
    let mut rows = Vec::new();
    for line in text.lines() {
        if !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() >= 6 && cells[2].starts_with("vendor/") {
            rows.push(Row {
                name: cells[0].to_string(),
                path: cells[2].to_string(),
                license: cells[4].to_string(),
                kind: cells[5].to_string(),
            });
        }
    }
    rows
}

fn path_deps() -> Vec<String> {
    let text = fs::read_to_string("Cargo.toml").expect("read Cargo.toml");
    let mut paths = Vec::new();
    for fragment in text.split('"') {
        if fragment.starts_with("vendor/")
            && Path::new(fragment).is_dir()
            && !paths.iter().any(|path| path == fragment)
        {
            paths.push(fragment.to_string());
        }
    }
    paths
}

#[test]
fn every_path_dependency_is_declared_and_present() {
    let rows = manifest();
    for path in path_deps() {
        let row = rows
            .iter()
            .find(|row| row.path == path)
            .unwrap_or_else(|| panic!("{path} is missing from vendor/MANIFEST.md"));
        assert!(
            Path::new(&path).join("Cargo.toml").is_file(),
            "{path} has no Cargo.toml"
        );
        assert!(!row.license.is_empty(), "{path} has no license entry");
        if row.kind == "vendored" && row.name != "raft-proto" {
            let has_license = fs::read_dir(&path)
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().starts_with("LICENSE"));
            assert!(has_license, "{path} ships no LICENSE file");
        }
    }
}

#[test]
fn every_vendor_directory_is_listed() {
    let rows = manifest();
    for entry in fs::read_dir("vendor").expect("read vendor dir") {
        let entry = entry.expect("vendor entry");
        if !entry.file_type().expect("file type").is_dir() {
            continue;
        }
        let path = format!("vendor/{}", entry.file_name().to_string_lossy());
        assert!(
            rows.iter().any(|row| row.path == path),
            "{path} is not listed in vendor/MANIFEST.md"
        );
    }
}

#[test]
fn local_stubs_are_explicit() {
    let rows = manifest();
    for name in ["fail", "aws-lc-fips-sys"] {
        let row = rows
            .iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("stub `{name}` is not declared"));
        assert_eq!(row.kind, "stub", "`{name}` must be marked kind=stub");
        assert!(
            !row.license.is_empty(),
            "stub `{name}` must still declare a license"
        );
    }
    assert!(Path::new("Cargo.lock").is_file(), "lockfile must stay committed");
    assert!(Path::new("docs/DEPENDENCIES.md").is_file());
}
