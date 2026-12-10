//! The immutable sandbox base: two slots, `policy` and `format`
//! (I4 — overlays replace slot modules; nothing mutates the base).
//!
//! - `policy` is granted `exec` under the allowlist constraint plus
//!   `get`/`put`. It validates the command input and calls
//!   `effects.exec(...)`.
//! - `format` is granted **nothing** (empty capability set). It
//!   formats the raw execution result into the closed output schema
//!   the CLI prints. This is the slot the shipped overlays replace,
//!   and the reason a `format` overlay demanding `exec` is rejected
//!   at admission (I2): cross-slot isolation (1.2/2.2).
//!
//! Slot schemas here are authoritative: an overlay manifest must
//! declare schemas exactly equal to its target slot's (2.1), so the
//! JSON under `overlays/` mirrors the values below.

use clay_core::{Base, CapabilityGrant, EffectName, Module, ModuleId, Slot};
use serde_json::{json, Value};

/// `policy` slot source: validate, record, execute.
pub const POLICY_JS: &str = r##"
export default async function main(input, effects) {
  if (!input || typeof input.cmd !== "string" || input.cmd.length === 0) {
    throw new Error("policy: input.cmd must be a non-empty string");
  }
  const args = input.args === undefined ? [] : input.args;
  if (!Array.isArray(args) || !args.every((a) => typeof a === "string")) {
    throw new Error("policy: input.args must be an array of strings");
  }
  await effects.put({ key: "last_cmd", value: input.cmd });
  const result = await effects.exec({ cmd: input.cmd, args: args });
  await effects.put({ key: "last_exit_code", value: result.exit_code });
  return result;
}
"##;

/// `format` slot source (base): verbatim passthrough plus a
/// diagnostic summary. Receives an empty frozen `effects` object.
pub const FORMAT_JS: &str = r##"
export default function main(input, effects) {
  return {
    exit_code: input.exit_code,
    ok: input.success,
    stdout: input.stdout,
    stderr: input.stderr,
    summary: "exit=" + input.exit_code + " stdout=" + JSON.stringify(input.stdout) + (input.stderr ? " stderr=" + JSON.stringify(input.stderr) : "")
  };
}
"##;

pub fn policy_id() -> ModuleId {
    ModuleId::new("policy").expect("static module id is valid")
}

pub fn format_id() -> ModuleId {
    ModuleId::new("format").expect("static module id is valid")
}

/// Input of the `policy` slot: `{cmd, args?}`.
pub fn policy_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "cmd": {"type": "string"},
            "args": {"type": "array", "items": {"type": "string"}}
        },
        "required": ["cmd"],
        "additionalProperties": false
    })
}

/// Raw `exec` result: `policy` output and `format` input.
pub fn exec_result_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "stdout": {"type": "string"},
            "stderr": {"type": "string"},
            "exit_code": {"type": "integer"},
            "success": {"type": "boolean"}
        },
        "required": ["stdout", "stderr", "exit_code", "success"],
        "additionalProperties": false
    })
}

/// Closed output schema of the `format` slot (what `run` prints).
pub fn format_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "exit_code": {"type": "integer"},
            "ok": {"type": "boolean"},
            "stdout": {"type": "string"},
            "stderr": {"type": "string"},
            "summary": {"type": "string"}
        },
        "required": ["exit_code", "ok", "stdout", "stderr", "summary"],
        "additionalProperties": false
    })
}

fn grant(effect: &str, constraint: Value) -> Result<CapabilityGrant, String> {
    let name = EffectName::new(effect).map_err(|error| error.to_string())?;
    Ok(CapabilityGrant::new(name, constraint))
}

/// Build the fixed two-slot base. The `format` slot deliberately
/// grants no effects and the same budget ceiling as `policy`
/// (ceilings bound generation-wide calls; grants bound authority).
pub fn build_base() -> Result<Base, String> {
    let policy = policy_id();
    let policy_slot = Slot::new(
        policy.clone(),
        Module::js(policy.clone(), POLICY_JS),
        policy_input_schema(),
        exec_result_schema(),
        vec![
            grant("exec", crate::effects::exec_constraint())?,
            grant("get", json!(null))?,
            grant("put", json!(null))?,
        ],
        10,
    )
    .map_err(|error| error.to_string())?;

    let format = format_id();
    let format_slot = Slot::new(
        format.clone(),
        Module::js(format.clone(), FORMAT_JS),
        exec_result_schema(),
        format_output_schema(),
        vec![],
        10,
    )
    .map_err(|error| error.to_string())?;

    Base::new(vec![policy_slot, format_slot]).map_err(|error| error.to_string())
}
