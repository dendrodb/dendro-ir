//! Conformance checks between the Allium specs and the Rust implementation.
//!
//! These are name/coverage checks, not a proof: every entity/value declared in
//! a spec must have a Rust counterpart with the same name, and every `ExecOp`
//! variant must be represented in `spec/execution.allium`.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

fn spec_types(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let rest = trimmed
            .strip_prefix("entity ")
            .or_else(|| trimmed.strip_prefix("value "));
        let Some(rest) = rest else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() {
            out.push(name);
        }
    }
    out
}

fn rust_sources(dir: &Path, out: &mut String) {
    for entry in fs::read_dir(dir).expect("read src") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push_str(&fs::read_to_string(path).expect("read source"));
            out.push('\n');
        }
    }
}

fn rust_types(src: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for line in src.lines() {
        let text = line.trim_start();
        for prefix in [
            "pub struct ",
            "pub enum ",
            "pub type ",
            "struct ",
            "enum ",
            "type ",
        ] {
            if let Some(rest) = text.strip_prefix(prefix) {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    out.insert(name);
                }
                break;
            }
        }
    }
    out
}

fn exec_variants(src: &str) -> Vec<String> {
    let mut started = false;
    let mut out = Vec::new();
    for line in src.lines() {
        if !started {
            if line.trim() == "pub enum ExecOp {" {
                started = true;
            }
            continue;
        }
        if line == "}" {
            break;
        }
        let text = line.trim();
        let Some(first) = text.chars().next() else {
            continue;
        };
        if !first.is_ascii_uppercase() {
            continue;
        }
        let name: String = text
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() {
            out.push(name);
        }
    }
    out
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

#[test]
fn spec_types_have_rust_counterparts() {
    let mut sources = String::new();
    rust_sources(Path::new("src"), &mut sources);
    let types = rust_types(&sources);
    for spec in [
        "spec/logical.allium",
        "spec/execution.allium",
        "spec/semantic.allium",
        "spec/api-projection.allium",
        "spec/query-governance.allium",
    ] {
        let text = fs::read_to_string(spec).expect("read spec");
        for name in spec_types(&text) {
            if name == "Contract" {
                continue;
            }
            assert!(
                types.contains(&name),
                "{spec}: {name} has no Rust type with the same name"
            );
        }
    }
}

#[test]
fn exec_op_variants_are_in_the_execution_spec() {
    let source = fs::read_to_string("src/exec_plan.rs").expect("read exec_plan");
    let spec = fs::read_to_string("spec/execution.allium").expect("read execution spec");
    let spec = normalize(&spec);
    let variants = exec_variants(&source);
    assert!(
        variants.len() >= 16,
        "parsed only {} ExecOp variants",
        variants.len()
    );
    for variant in variants {
        assert!(
            spec.contains(&normalize(&variant)),
            "ExecOp::{variant} is missing from spec/execution.allium"
        );
    }
}
