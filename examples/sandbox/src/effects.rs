//! Sandbox effects: `exec`, `get`, `put` — the only code in this
//! component with real authority (I1). Every call still passes the
//! Clay capability/constraint/budget checks in `EffectTable::call`
//! before a handler here runs (I2); the handlers add domain policy
//! on top (the `exec` allowlist). Domain logic lives in this
//! example, never in `clay-core`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use clay_core::{CapabilityId, EffectName, EffectSpec, EffectTable, Error, RollbackClass};
use serde_json::{json, Value};

/// Fixed command allowlist enforced inside the `exec` handler. A
/// command is run only if its bare name is listed here, and it is
/// executed directly (structured argv, no shell), so metacharacters
/// in arguments are inert data.
pub const EXEC_ALLOWLIST: &[&str] = &["echo", "ls", "printf", "true", "false"];

/// The exact-match constraint granted for `exec`: the `policy` slot
/// may call `exec` only under this allowlist value. The handler
/// re-checks the same list, so the constraint and the handler agree.
pub fn exec_constraint() -> Value {
    json!({"allowlist": EXEC_ALLOWLIST})
}

fn effect_name(name: &str) -> Result<EffectName, String> {
    EffectName::new(name).map_err(|error| error.to_string())
}

fn capability_id(name: &str) -> Result<CapabilityId, String> {
    CapabilityId::new(name).map_err(|error| error.to_string())
}

/// State-directory-backed key-value store behind `get`/`put`. The
/// map is loaded from `kv.json` at startup and written through on
/// every `put` (temp file + rename), so stored values survive CLI
/// processes. This is an example store, not a database: a single
/// CLI process at a time is assumed (no inter-process locking).
pub struct KvStore {
    map: Mutex<HashMap<String, Value>>,
    path: PathBuf,
}

impl KvStore {
    pub fn load(path: PathBuf) -> Result<Self, String> {
        let mut entries = HashMap::new();
        if path.exists() {
            let text = std::fs::read_to_string(&path)
                .map_err(|error| format!("failed to read KV store {}: {error}", path.display()))?;
            if !text.trim().is_empty() {
                let value: Value = serde_json::from_str(&text)
                    .map_err(|error| format!("KV store {} is corrupt: {error}", path.display()))?;
                match value {
                    Value::Object(object) => {
                        entries.extend(object);
                    }
                    _ => {
                        return Err(format!(
                            "KV store {} is corrupt: expected a JSON object",
                            path.display()
                        ));
                    }
                }
            }
        }
        Ok(Self {
            map: Mutex::new(entries),
            path,
        })
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Value>> {
        self.map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn get(&self, key: &str) -> Value {
        self.lock().get(key).cloned().unwrap_or(Value::Null)
    }

    fn put(&self, key: String, value: Value) -> Result<(), String> {
        let snapshot = {
            let mut map = self.lock();
            map.insert(key, value);
            Value::Object(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        };
        let text = serde_json::to_string_pretty(&snapshot)
            .map_err(|error| format!("failed to serialize KV store: {error}"))?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|error| {
            format!("failed to write KV store {}: {error}", self.path.display())
        })?;
        std::fs::rename(&tmp, &self.path).map_err(|error| {
            format!(
                "failed to persist KV store {}: {error}",
                self.path.display()
            )
        })?;
        Ok(())
    }
}

fn required_key(input: &Value, effect: &str) -> clay_core::Result<String> {
    input
        .get("key")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Error::InvokeFailed(format!("{effect}: input.key must be a string")))
}

/// The `exec` handler: structured `{cmd, args}` only, no shell,
/// environment cleared (minimal safe `PATH` kept so allowlisted
/// binaries resolve), stdin closed. Anything outside
/// [`EXEC_ALLOWLIST`] is refused before a process is spawned.
fn exec_handler(input: Value) -> clay_core::Result<Value> {
    let cmd = input
        .get("cmd")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::InvokeFailed("exec: input.cmd must be a string".to_string()))?;
    let mut args: Vec<String> = Vec::new();
    if let Some(raw_args) = input.get("args") {
        let list = raw_args.as_array().ok_or_else(|| {
            Error::InvokeFailed("exec: input.args must be an array of strings".to_string())
        })?;
        for arg in list {
            let arg = arg.as_str().ok_or_else(|| {
                Error::InvokeFailed("exec: input.args must be an array of strings".to_string())
            })?;
            args.push(arg.to_string());
        }
    }
    if !EXEC_ALLOWLIST.contains(&cmd) {
        return Err(Error::InvokeFailed(format!(
            "exec: command '{cmd}' is not in the sandbox allowlist {EXEC_ALLOWLIST:?} \
             (no shell; structured argv only)"
        )));
    }
    let output = Command::new(cmd)
        .args(&args)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| Error::InvokeFailed(format!("exec: failed to run '{cmd}': {error}")))?;
    Ok(json!({
        "stdout": String::from_utf8_lossy(&output.stdout).into_owned(),
        "stderr": String::from_utf8_lossy(&output.stderr).into_owned(),
        "exit_code": output.status.code().unwrap_or(-1),
        "success": output.status.success(),
    }))
}

/// Build the effect table for one CLI process: `exec`
/// (NonRollbackable — a spawned process cannot be un-run, I5),
/// `get` (Idempotent reads) and `put` (Compensating — the handler
/// owns undoing/overwriting its own writes).
pub fn build_effect_table(kv_path: &Path) -> Result<EffectTable, String> {
    let table = EffectTable::new(100);
    let store = Arc::new(KvStore::load(kv_path.to_path_buf())?);

    table
        .register(
            EffectSpec::new(
                effect_name("exec")?,
                capability_id("exec-run")?,
                json!({
                    "type": "object",
                    "properties": {
                        "cmd": {"type": "string"},
                        "args": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": ["cmd", "args"],
                    "additionalProperties": false
                }),
                crate::base::exec_result_schema(),
                RollbackClass::NonRollbackable,
            ),
            Arc::new(exec_handler),
        )
        .map_err(|error| error.to_string())?;

    let get_store = Arc::clone(&store);
    table
        .register(
            EffectSpec::new(
                effect_name("get")?,
                capability_id("kv-read")?,
                json!({
                    "type": "object",
                    "properties": {"key": {"type": "string"}},
                    "required": ["key"],
                    "additionalProperties": false
                }),
                json!({
                    "type": "object",
                    "properties": {"key": {"type": "string"}},
                    "required": ["key", "value"]
                }),
                RollbackClass::Idempotent,
            ),
            Arc::new(move |input: Value| -> clay_core::Result<Value> {
                let key = required_key(&input, "get")?;
                Ok(json!({"key": key, "value": get_store.get(&key)}))
            }),
        )
        .map_err(|error| error.to_string())?;

    let put_store = Arc::clone(&store);
    table
        .register(
            EffectSpec::new(
                effect_name("put")?,
                capability_id("kv-write")?,
                json!({
                    "type": "object",
                    "properties": {"key": {"type": "string"}, "value": {}},
                    "required": ["key", "value"],
                    "additionalProperties": false
                }),
                json!({
                    "type": "object",
                    "properties": {
                        "key": {"type": "string"},
                        "stored": {"type": "boolean"}
                    },
                    "required": ["key", "stored"],
                    "additionalProperties": false
                }),
                RollbackClass::Compensating,
            ),
            Arc::new(move |input: Value| -> clay_core::Result<Value> {
                let key = required_key(&input, "put")?;
                let value = input.get("value").cloned().unwrap_or(Value::Null);
                put_store
                    .put(key.clone(), value)
                    .map_err(Error::InvokeFailed)?;
                Ok(json!({"key": key, "stored": true}))
            }),
        )
        .map_err(|error| error.to_string())?;

    Ok(table)
}
