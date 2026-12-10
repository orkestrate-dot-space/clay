//! `sandbox-example`: the file-backed Clay sandbox CLI.
//!
//! Commands: `run`, `submit <dir>`, `activate <name>`, `drop <name>`,
//! `stack`, with `--state-dir <path>` (default `./.clay-sandbox`).
//!
//! State model (no trusted restore, I3): the state dir persists
//! submitted overlays (`overlays/<name>.json`, mirroring the overlay
//! name path), the active stack (`stack.json`, in activation order),
//! an admission/event history (`history.jsonl`), and the KV store
//! (`kv.json`). On **every** startup the CLI rebuilds the `Runtime`
//! from the fixed base and re-admits every persisted active overlay
//! through `submit()` + `activate()`; if re-admission fails (e.g. a
//! tampered persisted overlay) the command refuses to run and exits
//! non-zero before doing anything else. `activate` likewise
//! re-admits the persisted overlay in the current process — there
//! is no path from disk to running code that skips admission.

mod base;
mod effects;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clay_core::{
    AdmissionReport, CheckKind, Isolate, Module, ModuleId, Overlay, OverlayManifest, OverlayName,
    ResourceLimits, Runtime,
};
use clay_isolate_quickjs::QuickJsIsolate;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const DEFAULT_STATE_DIR: &str = "./.clay-sandbox";

const USAGE: &str = "\
sandbox-example — Clay sandbox component (examples/sandbox)

Usage: sandbox-example [--state-dir <path>] <command> [args]

Commands:
  run <cmd...>       Run a command through the policy+format slots, e.g. run \"echo hi\"
  submit <dir>       Admit an overlay directory (manifest.json + .js modules)
  activate <name>    Activate a previously submitted overlay
  drop <name>        Drop an active overlay
  stack              List active overlays, one per line

Options:
  --state-dir <path> State directory (default ./.clay-sandbox). Holds the
                     persisted overlay stack; every startup re-admits the
                     active overlays from disk (see README.md).";

/// On-disk active stack: overlay names in activation order.
#[derive(Serialize, Deserialize)]
struct StackFile {
    active: Vec<String>,
}

fn main() {
    // The Runtime/isolate APIs are async (executor-agnostic in
    // clay-core); this CLI drives them on a minimal current-thread
    // tokio runtime — commands are sequential, so no worker pool is
    // needed.
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: failed to start async runtime: {error}");
            std::process::exit(1);
        }
    };
    let code = match runtime.block_on(dispatch()) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("error: {message}");
            1
        }
    };
    std::process::exit(code);
}

async fn dispatch() -> Result<(), String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (state_dir, rest) = extract_state_dir(&argv)?;
    if rest.is_empty() {
        return Err(format!("missing command\n{USAGE}"));
    }
    match rest[0].as_str() {
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        "run" => cmd_run(&state_dir, &rest[1..]).await,
        "submit" => cmd_submit(&state_dir, &rest[1..]).await,
        "activate" => cmd_activate(&state_dir, &rest[1..]).await,
        "drop" => cmd_drop(&state_dir, &rest[1..]).await,
        "stack" => cmd_stack(&state_dir).await,
        other => Err(format!("unknown command '{other}'\n{USAGE}")),
    }
}

/// Pull every `--state-dir <path>` / `--state-dir=<path>` out of the
/// argument list (before or after the subcommand); the first
/// remaining token is the command.
fn extract_state_dir(argv: &[String]) -> Result<(PathBuf, Vec<String>), String> {
    let mut state_dir = PathBuf::from(DEFAULT_STATE_DIR);
    let mut rest = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        let arg = &argv[index];
        if arg == "--state-dir" {
            let value = argv
                .get(index + 1)
                .ok_or_else(|| "--state-dir requires a path".to_string())?;
            state_dir = PathBuf::from(value);
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--state-dir=") {
            if value.is_empty() {
                return Err("--state-dir requires a non-empty path".to_string());
            }
            state_dir = PathBuf::from(value);
            index += 1;
        } else {
            rest.push(arg.clone());
            index += 1;
        }
    }
    Ok((state_dir, rest))
}

// -- State-dir layout ---------------------------------------------------

fn stack_path(state: &Path) -> PathBuf {
    state.join("stack.json")
}

fn overlays_dir(state: &Path) -> PathBuf {
    state.join("overlays")
}

fn history_path(state: &Path) -> PathBuf {
    state.join("history.jsonl")
}

fn kv_path(state: &Path) -> PathBuf {
    state.join("kv.json")
}

/// Persisted overlay file: the validated overlay name mirrored as a
/// path under `overlays/` (`format/compact-json` →
/// `overlays/format/compact-json.json`). Names cannot contain `..`
/// segments (validated by `OverlayName`), so this cannot escape.
fn overlay_path(state: &Path, name: &OverlayName) -> PathBuf {
    let mut path = overlays_dir(state);
    for segment in name.as_str().split('/') {
        path.push(segment);
    }
    path.with_extension("json")
}

fn ensure_layout(state: &Path) -> Result<(), String> {
    fs::create_dir_all(state)
        .map_err(|error| format!("cannot create state dir {}: {error}", state.display()))?;
    fs::create_dir_all(overlays_dir(state)).map_err(|error| {
        format!(
            "cannot create overlays dir {}: {error}",
            overlays_dir(state).display()
        )
    })?;
    Ok(())
}

fn read_stack(state: &Path) -> Result<Vec<OverlayName>, String> {
    let path = stack_path(state);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read stack file {}: {error}", path.display()))?;
    let file: StackFile = serde_json::from_str(&text)
        .map_err(|error| format!("stack file {} is corrupt: {error}", path.display()))?;
    let mut names = Vec::with_capacity(file.active.len());
    for raw in file.active {
        let name = OverlayName::new(&raw).map_err(|error| {
            format!(
                "stack file {} holds an invalid overlay name '{raw}': {error}",
                path.display()
            )
        })?;
        names.push(name);
    }
    Ok(names)
}

fn write_stack(state: &Path, names: &[OverlayName]) -> Result<(), String> {
    let file = StackFile {
        active: names.iter().map(|name| name.as_str().to_string()).collect(),
    };
    let text = serde_json::to_string_pretty(&file)
        .map_err(|error| format!("failed to serialize stack: {error}"))?;
    fs::write(stack_path(state), format!("{text}\n"))
        .map_err(|error| format!("cannot write stack file: {error}"))
}

fn load_persisted_overlay(state: &Path, name: &OverlayName) -> Result<Overlay, String> {
    let path = overlay_path(state, name);
    let text = fs::read_to_string(&path).map_err(|_| {
        format!(
            "unknown overlay '{name}': no persisted submission at {} (run submit first)",
            path.display()
        )
    })?;
    let overlay: Overlay = serde_json::from_str(&text).map_err(|error| {
        format!(
            "persisted overlay '{name}' at {} is corrupt: {error}",
            path.display()
        )
    })?;
    if overlay.name() != name {
        return Err(format!(
            "persisted overlay at {} declares name '{}' but was filed under '{name}'",
            path.display(),
            overlay.name()
        ));
    }
    Ok(overlay)
}

fn persist_overlay(state: &Path, overlay: &Overlay) -> Result<(), String> {
    let path = overlay_path(state, overlay.name());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create overlay dir {}: {error}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(overlay)
        .map_err(|error| format!("failed to serialize overlay: {error}"))?;
    fs::write(&path, format!("{text}\n"))
        .map_err(|error| format!("cannot write persisted overlay {}: {error}", path.display()))
}

/// Best-effort append to `history.jsonl` (event log of submit /
/// activate / drop outcomes and failed re-admissions). Auxiliary:
/// a failed append never changes a command outcome.
fn append_history(state: &Path, record: Value) {
    let Ok(mut line) = serde_json::to_string(&record) else {
        return;
    };
    line.push('\n');
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(history_path(state))
    {
        let _ = file.write_all(line.as_bytes());
    }
}

// -- Runtime rebuild with zero-trusted re-admission ---------------------

fn format_checks(report: &AdmissionReport) -> String {
    let mut out = String::new();
    for check in &report.checks {
        let kind = match check.kind {
            CheckKind::Schema => "schema",
            CheckKind::Capability => "capability",
            CheckKind::Budget => "budget",
            CheckKind::Tests => "tests",
        };
        match &check.reason {
            Some(reason) => out.push_str(&format!("  {kind}: FAIL ({reason})\n")),
            None => out.push_str(&format!("  {kind}: pass\n")),
        }
    }
    out
}

/// Rebuild the runtime for this process: fixed base, registered
/// effects, then re-admit + activate every persisted active overlay
/// through the normal `submit`/`activate` path. Any failure (missing
/// or corrupt persisted overlay, admission rejection, load failure)
/// is fatal for this invocation — nothing runs on a trusted stack
/// restored from disk.
async fn build_runtime(state: &Path) -> Result<Runtime, String> {
    ensure_layout(state)?;
    let active_names = read_stack(state)?;
    let table = effects::build_effect_table(&kv_path(state))?;
    let base = base::build_base()?;
    let isolate: Arc<dyn Isolate> = Arc::new(QuickJsIsolate::new());
    let runtime = Runtime::new(base, isolate, table, ResourceLimits::default())
        .await
        .map_err(|error| format!("failed to build runtime: {error}"))?;

    for name in &active_names {
        let overlay = load_persisted_overlay(state, name)
            .map_err(|error| format!("startup re-admission failed: {error}"))?;
        let report = runtime.submit(overlay).await;
        if !report.is_admitted() {
            let detail = format_checks(&report);
            append_history(
                state,
                json!({
                    "event": "startup_re_admission_failed",
                    "overlay": name.as_str(),
                    "outcome": "rejected",
                    "checks": serde_json::to_value(&report.checks).unwrap_or(Value::Null),
                }),
            );
            return Err(format!(
                "startup re-admission of active overlay '{name}' failed; \
                 refusing to run on a tampered or stale persisted stack:\n{detail}"
            ));
        }
        let admitted = report
            .into_admitted()
            .ok_or_else(|| format!("startup re-admission of '{name}' produced no token"))?;
        runtime.activate(admitted).await.map_err(|error| {
            format!("startup re-admission of active overlay '{name}' failed to activate: {error}")
        })?;
    }
    Ok(runtime)
}

// -- Overlay directories --------------------------------------------------

/// Load an overlay directory: `manifest.json` at the root plus one
/// JS module per `*.js` file found recursively, where the module id
/// is the path relative to the directory without the `.js` suffix
/// (`format.js` → `format`, `test/check.js` → `test/check`).
fn load_overlay_dir(dir: &Path) -> Result<Overlay, String> {
    let manifest_path = dir.join("manifest.json");
    let text = fs::read_to_string(&manifest_path).map_err(|error| {
        format!(
            "cannot read overlay manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let manifest: OverlayManifest = serde_json::from_str(&text).map_err(|error| {
        format!(
            "overlay manifest {} is invalid: {error}",
            manifest_path.display()
        )
    })?;

    let mut files = Vec::new();
    collect_js_files(dir, &mut files)?;
    files.sort();
    let mut modules = Vec::with_capacity(files.len());
    for path in files {
        let relative = path.strip_prefix(dir).map_err(|error| {
            format!(
                "overlay module {} escapes its directory: {error}",
                path.display()
            )
        })?;
        let relative = relative.to_string_lossy().replace('\\', "/");
        let id_text = relative
            .strip_suffix(".js")
            .ok_or_else(|| format!("overlay module {} is not a .js file", path.display()))?;
        let id = ModuleId::new(id_text).map_err(|error| {
            format!(
                "overlay module file {} gives invalid module id '{id_text}': {error}",
                path.display()
            )
        })?;
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("cannot read overlay module {}: {error}", path.display()))?;
        modules.push(Module::js(id, source));
    }
    if modules.is_empty() {
        return Err(format!(
            "overlay directory {} contains no .js modules",
            dir.display()
        ));
    }
    Ok(Overlay::new(manifest, modules))
}

fn collect_js_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|error| format!("cannot read overlay directory {}: {error}", dir.display()))?;
    for entry in entries {
        let entry = entry
            .map_err(|error| format!("cannot read overlay directory {}: {error}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_js_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "js") {
            out.push(path);
        }
    }
    Ok(())
}

// -- Commands --------------------------------------------------------------

fn print_stack(runtime: &Runtime) {
    let stack = runtime.stack();
    if stack.is_empty() {
        println!("(base only)");
    } else {
        for name in stack {
            println!("{name}");
        }
    }
}

/// `run` arguments: either one quoted string (`run "echo hi"`,
/// split on whitespace) or separate tokens (`run echo hi`, first
/// token is the command, the rest are verbatim arguments).
fn parse_run_args(args: &[String]) -> Result<(String, Vec<String>), String> {
    if args.is_empty() {
        return Err(format!("run requires a command\n{USAGE}"));
    }
    if args.len() == 1 {
        let parts: Vec<String> = args[0].split_whitespace().map(str::to_string).collect();
        match parts.split_first() {
            Some((cmd, rest)) => Ok((cmd.clone(), rest.to_vec())),
            None => Err(format!("run requires a non-empty command\n{USAGE}")),
        }
    } else {
        Ok((args[0].clone(), args[1..].to_vec()))
    }
}

async fn cmd_run(state: &Path, args: &[String]) -> Result<(), String> {
    let (cmd, cmd_args) = parse_run_args(args)?;
    let runtime = build_runtime(state).await?;
    let exec_result = runtime
        .invoke(&base::policy_id(), json!({"cmd": cmd, "args": cmd_args}))
        .await
        .map_err(|error| format!("run failed in policy slot: {error}"))?;
    let formatted = runtime
        .invoke(&base::format_id(), exec_result)
        .await
        .map_err(|error| format!("run failed in format slot: {error}"))?;
    let text = serde_json::to_string(&formatted)
        .map_err(|error| format!("failed to render result: {error}"))?;
    println!("{text}");
    Ok(())
}

async fn cmd_submit(state: &Path, args: &[String]) -> Result<(), String> {
    if args.len() != 1 {
        return Err(format!(
            "submit requires exactly one overlay directory\n{USAGE}"
        ));
    }
    let runtime = build_runtime(state).await?;
    let overlay = load_overlay_dir(Path::new(&args[0]))?;
    let name = overlay.name().clone();
    if runtime.stack().contains(&name) {
        return Err(format!(
            "overlay '{name}' is already active; drop it before re-submitting"
        ));
    }
    let report = runtime.submit(overlay.clone()).await;
    let checks = serde_json::to_value(&report.checks).unwrap_or(Value::Null);
    if report.is_admitted() {
        persist_overlay(state, &overlay)?;
        append_history(
            state,
            json!({"event": "submit", "overlay": name.as_str(), "outcome": "admitted", "checks": checks}),
        );
        println!("overlay '{name}' admitted");
        print!("{}", format_checks(&report));
        Ok(())
    } else {
        append_history(
            state,
            json!({"event": "submit", "overlay": name.as_str(), "outcome": "rejected", "checks": checks}),
        );
        Err(format!(
            "overlay '{name}' rejected:\n{}",
            format_checks(&report)
        ))
    }
}

async fn cmd_activate(state: &Path, args: &[String]) -> Result<(), String> {
    if args.len() != 1 {
        return Err(format!(
            "activate requires exactly one overlay name\n{USAGE}"
        ));
    }
    let name = OverlayName::new(&args[0]).map_err(|error| error.to_string())?;
    let runtime = build_runtime(state).await?;
    if runtime.stack().contains(&name) {
        return Err(format!("overlay '{name}' is already active"));
    }
    let overlay = load_persisted_overlay(state, &name)?;
    let report = runtime.submit(overlay).await;
    if !report.is_admitted() {
        append_history(
            state,
            json!({
                "event": "activate",
                "overlay": name.as_str(),
                "outcome": "rejected",
                "checks": serde_json::to_value(&report.checks).unwrap_or(Value::Null),
            }),
        );
        return Err(format!(
            "overlay '{name}' was rejected on re-admission:\n{}",
            format_checks(&report)
        ));
    }
    let admitted = report
        .into_admitted()
        .ok_or_else(|| format!("re-admission of '{name}' produced no token"))?;
    if let Err(error) = runtime.activate(admitted).await {
        append_history(
            state,
            json!({"event": "activate", "overlay": name.as_str(), "outcome": "load_failed", "error": error.to_string()}),
        );
        return Err(format!("activating overlay '{name}' failed: {error}"));
    }
    write_stack(state, &runtime.stack())?;
    append_history(
        state,
        json!({"event": "activate", "overlay": name.as_str(), "outcome": "activated"}),
    );
    println!("activated '{name}'");
    Ok(())
}

async fn cmd_drop(state: &Path, args: &[String]) -> Result<(), String> {
    if args.len() != 1 {
        return Err(format!("drop requires exactly one overlay name\n{USAGE}"));
    }
    let name = OverlayName::new(&args[0]).map_err(|error| error.to_string())?;
    let runtime = build_runtime(state).await?;
    runtime
        .drop(&name)
        .await
        .map_err(|error| format!("dropping overlay '{name}' failed: {error}"))?;
    write_stack(state, &runtime.stack())?;
    append_history(
        state,
        json!({"event": "drop", "overlay": name.as_str(), "outcome": "dropped"}),
    );
    println!("dropped '{name}'");
    Ok(())
}

async fn cmd_stack(state: &Path) -> Result<(), String> {
    let runtime = build_runtime(state).await?;
    print_stack(&runtime);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn run_args_accept_quoted_and_split_forms() {
        assert_eq!(
            parse_run_args(&strings(&["echo hi"])).unwrap(),
            ("echo".to_string(), strings(&["hi"]))
        );
        assert_eq!(
            parse_run_args(&strings(&["echo", "hello world"])).unwrap(),
            ("echo".to_string(), strings(&["hello world"]))
        );
        assert_eq!(
            parse_run_args(&strings(&["true"])).unwrap(),
            ("true".to_string(), Vec::new())
        );
        assert!(parse_run_args(&[]).is_err());
        assert!(parse_run_args(&strings(&["  "])).is_err());
    }

    #[test]
    fn state_dir_flag_is_extracted_anywhere() {
        let (dir, rest) =
            extract_state_dir(&strings(&["--state-dir", "/tmp/s", "run", "echo hi"])).unwrap();
        assert_eq!(dir, PathBuf::from("/tmp/s"));
        assert_eq!(rest, strings(&["run", "echo hi"]));

        let (dir, rest) = extract_state_dir(&strings(&["stack", "--state-dir=/tmp/t"])).unwrap();
        assert_eq!(dir, PathBuf::from("/tmp/t"));
        assert_eq!(rest, strings(&["stack"]));

        let (dir, rest) = extract_state_dir(&strings(&["stack"])).unwrap();
        assert_eq!(dir, PathBuf::from(DEFAULT_STATE_DIR));
        assert_eq!(rest, strings(&["stack"]));

        assert!(extract_state_dir(&strings(&["--state-dir"])).is_err());
        assert!(extract_state_dir(&strings(&["--state-dir="])).is_err());
    }
}
