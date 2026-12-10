//! Binary-driven closed-loop test (3.3): drives the compiled
//! `sandbox-example` CLI through separate OS processes with a temp
//! `--state-dir`, so persistence across processes and zero-trusted
//! re-admission on every startup are exercised for real.
//!
//! Steps: run (base) → submit + activate working overlay → run shows
//! new behavior → submit rejected overlay (non-zero, reason printed,
//! stack unchanged) → ambient-authority and failed-load attempts
//! (both fail at `activate` with `LoadFailed`, stack unchanged) →
//! tampered persisted overlay rejected loudly on next startup →
//! restore → drop → base behavior returns.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

struct Outcome {
    success: bool,
    stdout: String,
    stderr: String,
}

impl Outcome {
    fn combined(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }
}

/// Unique temp directory under the OS temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("clay-sandbox-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(state: &Path, args: &[&str]) -> Outcome {
    let output = Command::new(env!("CARGO_BIN_EXE_sandbox-example"))
        .arg("--state-dir")
        .arg(state)
        .args(args)
        .output()
        .unwrap();
    Outcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn stack(state: &Path) -> String {
    let out = run_cli(state, &["stack"]);
    assert!(out.success, "stack failed: {}", out.combined());
    out.stdout
}

fn run_echo(state: &Path) -> Value {
    let out = run_cli(state, &["run", "echo hi"]);
    assert!(out.success, "run failed: {}", out.combined());
    serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|error| panic!("run output is not JSON ({error}): {}", out.stdout))
}

fn shipped(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// Manifest for an ad-hoc overlay replacing the `policy` slot.
/// Schemas mirror `base.rs` (policy input / exec-result output);
/// targeting `policy` (not the already-replaced `format`) lets the
/// ambient/faulty attempts compose alongside the active overlay and
/// fail at load, not at composition.
fn policy_manifest(name: &str) -> Value {
    json!({
        "name": name,
        "version": "0.1.0",
        "replaces": "policy",
        "required_capabilities": [],
        "input_schema": {
            "type": "object",
            "properties": {
                "cmd": {"type": "string"},
                "args": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["cmd"],
            "additionalProperties": false
        },
        "output_schema": {
            "type": "object",
            "properties": {
                "stdout": {"type": "string"},
                "stderr": {"type": "string"},
                "exit_code": {"type": "integer"},
                "success": {"type": "boolean"}
            },
            "required": ["stdout", "stderr", "exit_code", "success"],
            "additionalProperties": false
        },
        "tests": []
    })
}

fn write_overlay(dir: &Path, manifest: &Value, module_file: &str, js: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_string_pretty(manifest).unwrap(),
    )
    .unwrap();
    fs::write(dir.join(module_file), js).unwrap();
}

#[test]
fn closed_loop_submit_activate_run_drop() {
    let scratch = TempDir::new("closed-loop");
    let state = scratch.path().join("state");
    let adhoc = scratch.path().join("adhoc");

    // 1. Base runtime: `run "echo hi"` through policy + format.
    let base_out = run_echo(&state);
    assert_eq!(base_out["stdout"], json!("hi\n"), "base: {base_out}");
    assert_eq!(base_out["ok"], json!(true));
    assert_eq!(base_out["exit_code"], json!(0));
    assert!(
        base_out["summary"].as_str().unwrap().starts_with("exit=0"),
        "base format summary: {base_out}"
    );
    assert_eq!(stack(&state).trim(), "(base only)");

    // 1b. The exec handler allowlist refuses non-allowlisted commands.
    let refused = run_cli(&state, &["run", "rm -rf /"]);
    assert!(
        !refused.success,
        "disallowed command ran: {}",
        refused.combined()
    );
    assert!(
        refused.combined().contains("allowlist"),
        "refusal reason: {}",
        refused.combined()
    );

    // 2. Submit + activate the working overlay; the new behavior must
    //    persist into later, separate CLI processes.
    let working = shipped("overlays/format/compact-json");
    let submitted = run_cli(&state, &["submit", working.to_str().unwrap()]);
    assert!(submitted.success, "submit failed: {}", submitted.combined());
    assert!(
        submitted.stdout.contains("admitted"),
        "submit output: {}",
        submitted.stdout
    );

    let activated = run_cli(&state, &["activate", "format/compact-json"]);
    assert!(
        activated.success,
        "activate failed: {}",
        activated.combined()
    );

    assert!(
        stack(&state)
            .trim()
            .lines()
            .any(|l| l == "format/compact-json"),
        "stack after activate: {}",
        stack(&state)
    );
    let compact_out = run_echo(&state);
    assert_eq!(compact_out["stdout"], json!("hi"), "compact: {compact_out}");
    assert_eq!(
        compact_out["summary"],
        json!("ok:hi"),
        "compact: {compact_out}"
    );

    // 3. Rejected overlay: ungranted `exec` on `format` fails submit
    //    with the capability check named; stack unchanged.
    let before = stack(&state);
    let rejected = shipped("overlays/format/rejected-exec");
    let rejected_out = run_cli(&state, &["submit", rejected.to_str().unwrap()]);
    assert!(!rejected_out.success, "rejected overlay was admitted");
    let combined = rejected_out.combined();
    assert!(combined.contains("capability"), "reason: {combined}");
    assert!(
        combined.contains("requires effect 'exec'") && combined.contains("not granted"),
        "reason: {combined}"
    );
    assert_eq!(stack(&state), before, "stack changed after rejection");

    // 4. Ambient-authority attempt: importing "fs" has no declared
    //    tests, so submit admits it but activation must fail at load
    //    (LoadFailed); stack unchanged. Targets `policy` so it
    //    composes alongside the active `format` overlay.
    let ambient_manifest = policy_manifest("policy/ambient-test");
    let ambient_dir = adhoc.join("ambient");
    write_overlay(
        &ambient_dir,
        &ambient_manifest,
        "policy.js",
        "import \"fs\";\nexport default function main(input, effects) { return input; }\n",
    );
    let ambient_submit = run_cli(&state, &["submit", ambient_dir.to_str().unwrap()]);
    assert!(
        ambient_submit.success,
        "ambient submit: {}",
        ambient_submit.combined()
    );
    let ambient_activate = run_cli(&state, &["activate", "policy/ambient-test"]);
    assert!(
        !ambient_activate.success,
        "ambient overlay activated: {}",
        ambient_activate.combined()
    );
    assert!(
        ambient_activate.combined().contains("load failed"),
        "ambient activate: {}",
        ambient_activate.combined()
    );
    assert_eq!(stack(&state), before, "stack changed after ambient attempt");

    // 5. Failed-load attempt: syntax error with no declared tests
    //    fails at activate with LoadFailed; stack unchanged.
    let broken_manifest = policy_manifest("policy/broken-test");
    let broken_dir = adhoc.join("broken");
    write_overlay(
        &broken_dir,
        &broken_manifest,
        "policy.js",
        "export default function main(input, effects) { return \"x\";\n",
    );
    let broken_submit = run_cli(&state, &["submit", broken_dir.to_str().unwrap()]);
    assert!(
        broken_submit.success,
        "broken submit: {}",
        broken_submit.combined()
    );
    let broken_activate = run_cli(&state, &["activate", "policy/broken-test"]);
    assert!(
        !broken_activate.success,
        "broken overlay activated: {}",
        broken_activate.combined()
    );
    assert!(
        broken_activate.combined().contains("load failed"),
        "broken activate: {}",
        broken_activate.combined()
    );
    assert_eq!(stack(&state), before, "stack changed after broken attempt");

    // 6. Tampered persisted overlay: grant the active `format`
    //    overlay an `exec` capability on disk. The next startup must
    //    refuse to run — re-admission fails loudly.
    let persisted = state.join("overlays/format/compact-json.json");
    let original = fs::read_to_string(&persisted).unwrap();
    let mut tampered: Value = serde_json::from_str(&original).unwrap();
    tampered["manifest"]["required_capabilities"] = json!([
        {"effect": "exec", "constraint": {"allowlist": ["echo", "ls", "printf", "true", "false"]}}
    ]);
    fs::write(&persisted, serde_json::to_string_pretty(&tampered).unwrap()).unwrap();

    let tampered_run = run_cli(&state, &["run", "echo hi"]);
    assert!(
        !tampered_run.success,
        "tampered overlay ran: {}",
        tampered_run.combined()
    );
    assert!(
        tampered_run.combined().contains("re-admission"),
        "tamper refusal: {}",
        tampered_run.combined()
    );

    // Restore the persisted overlay; startup succeeds again.
    fs::write(&persisted, &original).unwrap();
    assert_eq!(stack(&state), before, "stack changed after restore");

    // 7. Drop the overlay: base behavior returns.
    let dropped = run_cli(&state, &["drop", "format/compact-json"]);
    assert!(dropped.success, "drop failed: {}", dropped.combined());
    assert_eq!(stack(&state).trim(), "(base only)");

    let restored = run_echo(&state);
    assert_eq!(restored["stdout"], json!("hi\n"), "base again: {restored}");
    assert!(
        restored["summary"].as_str().unwrap().starts_with("exit=0"),
        "base again: {restored}"
    );
}
