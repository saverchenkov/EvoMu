//! Integration wrapper running the `#1679` Python move-manifest and byte-identical gate tests.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    let canonical = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize workspace root");
    let raw = canonical.to_string_lossy();
    PathBuf::from(raw.trim_start_matches(r"\\?\"))
}

#[test]
fn move_manifest_and_byte_identical_script_unit_suites_pass() {
    let root = repo_root();
    let scripts_dir = root.join("crates/eve-testkit/scripts");
    assert!(
        scripts_dir.is_dir(),
        "missing scripts directory at {}",
        scripts_dir.display()
    );

    let output = ["python3", "python"]
        .into_iter()
        .find_map(|interp| {
            match Command::new(interp)
                .arg("-m")
                .arg("unittest")
                .arg("discover")
                .arg("-s")
                .arg(&scripts_dir)
                .arg("-p")
                .arg("test_*.py")
                .arg("-v")
                .output()
            {
                Ok(out) => Some(Ok(out)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => Some(Err(format!("failed to execute {interp}: {err}"))),
            }
        })
        .expect("neither python3 nor python interpreter found in PATH")
        .expect("run python unittest discovery for crates/eve-testkit/scripts");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "crates/eve-testkit/scripts Python unit tests failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        stderr,
    );
    assert!(
        stderr.contains("Ran ") && !stderr.contains("Ran 0 tests"),
        "expected non-zero Python unit tests discovered in crates/eve-testkit/scripts, got stderr:\n{stderr}",
    );
}
