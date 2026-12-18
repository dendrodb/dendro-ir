//! Keeps AEF Allium specs aligned with AEF Rust types.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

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

#[test]
fn aef_spec_types_have_rust_counterparts() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut sources = String::new();
    rust_sources(&root.join("src"), &mut sources);
    let types = rust_types(&sources);
    for spec in [
        "spec/semantic.allium",
        "spec/api-projection.allium",
        "spec/query-governance.allium",
        "spec/aef-context.allium",
    ] {
        let text = fs::read_to_string(root.join(spec)).expect("read spec");
        for name in spec_types(&text) {
            if name == "Contract" || name == "RewriteContextContract" {
                continue;
            }
            assert!(
                types.contains(&name),
                "{spec}: {name} has no Rust type with the same name"
            );
        }
    }
}
