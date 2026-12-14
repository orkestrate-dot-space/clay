//! Product-owned behavior checks. They never receive the live EffectTable.
use crate::{
    sync_effect_handler, EffectName, EffectTable, Error, Generation, ModuleId, Result,
    SlotSchemaSet,
};
use serde_json::Value;

/// Expected behavior for a single probe. A refusal must be an invocation
/// error, never an invalid result schema or a failed load.
pub enum Expected {
    Output(fn(&Value) -> bool),
    Refusal,
}

pub struct ContractTest {
    pub name: &'static str,
    pub slot: ModuleId,
    pub input: Value,
    pub expected: Expected,
}

/// A host supplies deterministic fixture replies and assertions in trusted Rust.
/// No Plugin can opt out or supply its own handlers for these tests.
#[derive(Default)]
pub struct ContractSuite {
    tests: Vec<ContractTest>,
    fixture: Option<fn(&EffectName, Value) -> Result<Value>>,
}

impl ContractSuite {
    pub fn new(tests: Vec<ContractTest>, fixture: fn(&EffectName, Value) -> Result<Value>) -> Self {
        Self {
            tests,
            fixture: Some(fixture),
        }
    }

    pub(crate) fn fixture_table(&self, live: &EffectTable) -> Result<Option<EffectTable>> {
        let Some(fixture) = self.fixture else {
            return Ok(None);
        };
        let table = EffectTable::new(live.budget());
        for spec in live.specs() {
            let name = spec.name.clone();
            table.register(
                spec,
                sync_effect_handler(move |input| fixture(&name, input)),
            )?;
        }
        Ok(Some(table))
    }

    pub(crate) async fn run(
        &self,
        candidate: &dyn Generation,
        schemas: &SlotSchemaSet,
    ) -> Result<()> {
        for test in &self.tests {
            let failed = |reason: &str| {
                Error::AdmissionRejected(format!(
                    "host contract '{}' on slot '{}': {reason}",
                    test.name, test.slot
                ))
            };
            schemas
                .validate_input(&test.slot, &test.input)
                .map_err(|e| failed(&e.to_string()))?;
            let result = candidate.invoke(&test.slot, test.input.clone()).await;
            match (&test.expected, result) {
                (Expected::Refusal, Err(Error::InvokeFailed(_))) => (),
                (_, Err(error)) => return Err(failed(&error.to_string())),
                (Expected::Refusal, Ok(_)) => return Err(failed("expected a refusal")),
                (Expected::Output(accepts), Ok(value)) => {
                    schemas
                        .validate_output(&test.slot, &value)
                        .map_err(|e| failed(&e.to_string()))?;
                    if !accepts(&value) {
                        return Err(failed("unexpected result"));
                    }
                }
            }
        }
        Ok(())
    }
}
