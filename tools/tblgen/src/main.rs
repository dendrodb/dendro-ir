use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const DEFAULT_TD: &str = "ops.example.td";
const DEFAULT_OUT: &str = "out/ops.example.gen.rs";

fn main() {
    if let Err(error) = run() {
        eprintln!("dendro-tblgen: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut td = manifest.join(DEFAULT_TD);
    let mut include = None;
    let mut out = manifest.join(DEFAULT_OUT);
    let mut out_set = false;
    let mut target = "standalone".to_string();
    let mut tblgen = env::var("LLVM_TBLGEN").unwrap_or_else(|_| "llvm-tblgen".to_string());
    let mut check = false;
    let mut stdout = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--td" => td = PathBuf::from(next_arg(&mut args, "--td")?),
            "--include" => include = Some(PathBuf::from(next_arg(&mut args, "--include")?)),
            "--out" => {
                out = PathBuf::from(next_arg(&mut args, "--out")?);
                out_set = true;
            }
            "--target" => target = next_arg(&mut args, "--target")?,
            "--tblgen" => tblgen = next_arg(&mut args, "--tblgen")?,
            "--check" => check = true,
            "--stdout" => stdout = true,
            "--help" | "-h" => {
                print_usage();
                return Ok(());
            }
            other => return Err(format!("unknown argument '{other}' (try --help)")),
        }
    }

    if target == "dendro-ir" && !out_set {
        return Err("--target dendro-ir requires an explicit --out path".to_string());
    }

    let include =
        include.unwrap_or_else(|| td.parent().unwrap_or_else(|| Path::new(".")).to_path_buf());
    let json = run_tblgen(&tblgen, &include, &td)?;
    let schema = dendro_tblgen::parse_schema(&json)?;
    let label = td
        .strip_prefix(&manifest)
        .unwrap_or(&td)
        .display()
        .to_string();
    let rendered = match target.as_str() {
        "standalone" => dendro_tblgen::render(&schema, &label),
        "dendro-ir" => dendro_tblgen::render_dendro_ir(&schema, &label)?,
        other => return Err(format!("unknown target '{other}' (standalone|dendro-ir)")),
    };

    if stdout {
        print!("{rendered}");
        return Ok(());
    }

    if check {
        let current = fs::read_to_string(&out)
            .map_err(|error| format!("cannot read {}: {error}", out.display()))?;
        if current != rendered {
            return Err(format!(
                "{} is stale; run: cargo run -p dendro-tblgen -- --td {} --out {}",
                out.display(),
                td.display(),
                out.display()
            ));
        }
        println!(
            "dendro-tblgen: {} is up to date ({} ops)",
            out.display(),
            schema.ops.len()
        );
        return Ok(());
    }

    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    fs::write(&out, rendered)
        .map_err(|error| format!("cannot write {}: {error}", out.display()))?;
    println!(
        "dendro-tblgen: wrote {} ({} ops, source_hash 0x{:016x})",
        out.display(),
        schema.ops.len(),
        schema.source_hash
    );
    Ok(())
}

fn next_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn run_tblgen(tblgen: &str, include: &Path, td: &Path) -> Result<String, String> {
    let output = Command::new(tblgen)
        .arg("-I")
        .arg(include)
        .arg("-dump-json")
        .arg(td)
        .output()
        .map_err(|error| format!("failed to run {tblgen}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{tblgen} failed for {}:\n{}",
            td.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|error| format!("{tblgen} emitted non-UTF-8 JSON: {error}"))
}

fn print_usage() {
    println!(
        "dendro-tblgen: generate Rust op schema from a TableGen file\n\
         \n\
         Usage: dendro-tblgen [--td FILE] [--include DIR] [--out FILE] [--tblgen BIN]\n\
         \n\
         --td       TableGen entry file (default: ops.example.td)\n\
         --include  include directory (default: parent of --td)\n\
         --out      generated Rust file (default: out/ops.example.gen.rs)\n\
         --tblgen   llvm-tblgen binary (default: LLVM_TBLGEN or llvm-tblgen)\n\
         --check    fail if --out is stale\n\
         --stdout   print generated Rust instead of writing"
    );
}
