//! JSON Schema compilation and validation for admission (2.1) and for
//! `Runtime::invoke` input/output checks (I3).
//!
//! Only internal references are allowed: any `$ref`/`$dynamicRef` whose
//! value does not start with `#` is rejected before the schema is handed
//! to the validator, so nothing is ever fetched. The `jsonschema`
//! dependency is also built with `default-features = false`, which
//! forbids its `resolve-http`/`resolve-file` retrievers entirely (I1).

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::ids::ModuleId;
use crate::manifest::ModuleStack;

/// A compiled JSON Schema validator.
pub(crate) type CompiledSchema = jsonschema::Validator;

/// Find the first external reference (`$ref`/`$dynamicRef` not starting
/// with `#`) anywhere in a schema document.
fn find_external_ref(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (key, member) in map {
                if key == "$ref" || key == "$dynamicRef" {
                    if let Some(reference) = member.as_str() {
                        if !reference.starts_with('#') {
                            return Some(reference.to_string());
                        }
                    }
                }
            }
            map.values().find_map(find_external_ref)
        }
        Value::Array(items) => items.iter().find_map(find_external_ref),
        _ => None,
    }
}

/// Reject external references, then compile `schema`.
///
/// `what` names the schema in error messages (e.g. `"overlay
/// output_schema"`). A schema must be a well-formed JSON Schema (a
/// boolean or an object document); anything else is an
/// [`Error::Schema`]. JSON `null` is clay's unset-schema default
/// (see `OverlayManifestBuilder`) and means "any value": it is
/// normalized to the permissive boolean `true` schema, the only
/// permissive document the validator accepts.
pub(crate) fn compile_schema(schema: &Value, what: &str) -> Result<CompiledSchema> {
    let permissive = Value::Bool(true);
    let schema = if schema.is_null() {
        &permissive
    } else {
        schema
    };
    if let Some(reference) = find_external_ref(schema) {
        return Err(Error::Schema(format!(
            "{what} uses external reference '{reference}': only internal '#'-references \
             are allowed and nothing is fetched"
        )));
    }
    jsonschema::validator_for(schema)
        .map_err(|error| Error::Schema(format!("{what} is not a well-formed JSON Schema: {error}")))
}

/// Validate `value` against a compiled schema. `what` names the value
/// in error messages (e.g. `"output for slot 'main'"`).
pub(crate) fn validate_value(validator: &CompiledSchema, value: &Value, what: &str) -> Result<()> {
    validator
        .validate(value)
        .map_err(|error| Error::Schema(format!("{what} does not match its schema: {error}")))
}

struct SlotPair {
    input: CompiledSchema,
    output: CompiledSchema,
}

/// Compiled input/output validators for every slot in one composed
/// stack (base slots plus overlay-declared sub-slots, A3).
///
/// Built once per stack via [`SlotSchemaSet::for_stack`]: a malformed
/// schema or an external `$ref` fails construction with
/// [`Error::Schema`] and nothing is fetched. `Runtime::invoke` and
/// isolate backends implementing `clay:slot/<id>` cross-slot calls
/// validate through this one type, so a declared sub-slot is checked
/// exactly like a base slot. Validators are shared behind `Arc`, so
/// cloning the set (e.g. pinning it with a generation) is cheap.
#[derive(Clone, Default)]
pub struct SlotSchemaSet {
    slots: BTreeMap<ModuleId, Arc<SlotPair>>,
}

impl SlotSchemaSet {
    /// Compile the input/output schema of every slot in `stack`.
    pub fn for_stack(stack: &ModuleStack) -> Result<Self> {
        let mut slots = BTreeMap::new();
        for info in stack.slot_infos().values() {
            slots.insert(
                info.id.clone(),
                Arc::new(SlotPair {
                    input: compile_schema(
                        &info.input_schema,
                        &format!("input_schema of slot '{}'", info.id),
                    )?,
                    output: compile_schema(
                        &info.output_schema,
                        &format!("output_schema of slot '{}'", info.id),
                    )?,
                }),
            );
        }
        Ok(Self { slots })
    }

    pub fn has_slot(&self, slot: &ModuleId) -> bool {
        self.slots.contains_key(slot)
    }

    pub fn slot_ids(&self) -> Vec<ModuleId> {
        self.slots.keys().cloned().collect()
    }

    /// Validate `value` against `slot`'s input schema. An unknown slot
    /// is [`Error::ModuleNotFound`]; a wrong-shaped value is
    /// [`Error::Schema`] naming `"input for slot '<slot>'"`.
    pub fn validate_input(&self, slot: &ModuleId, value: &Value) -> Result<()> {
        let pair = self
            .slots
            .get(slot)
            .ok_or_else(|| Error::ModuleNotFound(slot.clone()))?;
        validate_value(&pair.input, value, &format!("input for slot '{slot}'"))
    }

    /// Validate `value` against `slot`'s output schema. An unknown
    /// slot is [`Error::ModuleNotFound`]; a wrong-shaped value is
    /// [`Error::Schema`] naming `"output for slot '<slot>'"`.
    pub fn validate_output(&self, slot: &ModuleId, value: &Value) -> Result<()> {
        let pair = self
            .slots
            .get(slot)
            .ok_or_else(|| Error::ModuleNotFound(slot.clone()))?;
        validate_value(&pair.output, value, &format!("output for slot '{slot}'"))
    }
}
