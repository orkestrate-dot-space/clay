//! Portable host contracts and read-only preflight for an ordered Plugin stack.
//! Neither snapshot contains executable modules. Admission remains authoritative.
use crate::{
    schema::compile_schema, Base, CapabilityGrant, EffectName, EffectSpec, EffectTable, Error,
    ModuleId, Overlay, Result, Version,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractSnapshot {
    pub format: u32,
    pub product: String,
    pub version: Version,
    pub slots: BTreeMap<ModuleId, SlotContract>,
    pub effects: BTreeMap<EffectName, EffectSpec>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotContract {
    pub contract_version: Option<Version>,
    pub input_schema: Value,
    pub output_schema: Value,
    pub grants: Vec<CapabilityGrant>,
    pub budget_ceiling: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Compatible,
    Review,
    Blocked,
}

#[derive(Debug, Serialize)]
pub struct PluginReport {
    pub name: String,
    pub version: Version,
    pub package_digest: String,
    pub slot: ModuleId,
    pub status: Status,
    pub reasons: Vec<Value>,
}

impl PluginReport {
    fn flag(&mut self, status: Status, mut reason: Value) {
        self.status = self.status.max(status);
        reason["severity"] = json!(status);
        self.reasons.push(reason);
    }
}

#[derive(Debug, Serialize)]
pub struct CompatibilityReport {
    pub format: u32,
    pub mode: &'static str,
    pub product: String,
    pub from_version: Version,
    pub to_version: Version,
    pub status: Status,
    pub plugins: Vec<PluginReport>,
    pub changes: Vec<Value>,
}

// JSON Pointer paths. Preserve arrays as units because order can carry meaning.
fn diff(path: &str, old: &Value, new: &Value, changes: &mut Vec<Value>) {
    if old == new {
        return;
    }
    if let (Some(a), Some(b)) = (old.as_object(), new.as_object()) {
        for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
            let child = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
            match (a.get(key), b.get(key)) {
                (Some(x), Some(y)) => diff(&child, x, y, changes),
                (Some(x), None) => changes.push(json!({"op":"remove","path":child,"before":x})),
                (None, Some(y)) => changes.push(json!({"op":"add","path":child,"after":y})),
                _ => unreachable!(),
            }
        }
    } else {
        changes.push(json!({"op":"replace","path":path,"before":old,"after":new}));
    }
}

impl ContractSnapshot {
    pub fn from_base(base: &Base, effects: &EffectTable) -> Result<Self> {
        let missing = || Error::Schema("contract export requires a named, versioned base".into());
        Ok(Self {
            format: 1,
            product: base.name().ok_or_else(missing)?.into(),
            version: base.version().ok_or_else(missing)?.clone(),
            slots: base
                .slots()
                .iter()
                .map(|(id, s)| {
                    (
                        id.clone(),
                        SlotContract {
                            contract_version: s.contract_version.clone(),
                            input_schema: s.input_schema.clone(),
                            output_schema: s.output_schema.clone(),
                            grants: s.grants.clone(),
                            budget_ceiling: s.budget_ceiling,
                        },
                    )
                })
                .collect(),
            effects: effects
                .specs()
                .into_iter()
                .map(|e| (e.name.clone(), e))
                .collect(),
        })
    }

    fn validate(&self) -> Result<()> {
        if self.format != 1 || self.product.trim().is_empty() {
            return Err(Error::Schema(
                "expected contract format 1 and product".into(),
            ));
        }
        for (id, e) in &self.effects {
            if *id != e.name {
                return Err(Error::Schema(format!("effect key mismatch: {id}")));
            }
            compile_schema(&e.input_schema, &format!("{id} effect input"))?;
            compile_schema(&e.output_schema, &format!("{id} effect output"))?;
        }
        for (id, s) in &self.slots {
            compile_schema(&s.input_schema, &format!("{id} slot input"))?;
            compile_schema(&s.output_schema, &format!("{id} slot output"))?;
            for grant in &s.grants {
                if !self.effects.contains_key(&grant.effect) {
                    return Err(Error::UnknownEffect(grant.effect.clone()));
                }
            }
        }
        Ok(())
    }

    /// Compare a known stack in activation order. Status summarizes Plugin impact.
    pub fn compare(&self, target: &Self, stack: &[Overlay]) -> Result<CompatibilityReport> {
        use Status::*;
        self.validate()?;
        target.validate()?;
        if self.product != target.product {
            return Err(Error::Schema(format!(
                "expected product {}, got {}",
                self.product, target.product
            )));
        }
        let mut changes = vec![];
        diff("", &json!(self), &json!(target), &mut changes);
        let mut slots = target.slots.clone();
        let mut impact = BTreeMap::new();
        let mut plugins = vec![];
        for plugin in stack {
            let m = &plugin.manifest;
            m.validate()?;
            let id = m.target().slot().clone();
            let mut row = PluginReport {
                name: m.name.to_string(),
                version: m.version.clone(),
                package_digest: plugin.package_digest(),
                slot: id.clone(),
                status: Compatible,
                reasons: vec![],
            };
            let mut dependencies = BTreeSet::from([id.clone()]);
            if let Some(req) = &m.compatibility {
                if req.product != target.product {
                    row.flag(Blocked,json!({"code":"product_mismatch","expected":req.product,"actual":target.product}));
                }
                if !req.slots.contains_key(&id) {
                    row.flag(Blocked, json!({"code":"missing_requirement","slot":id}));
                }
                for (dep, range) in &req.slots {
                    dependencies.insert(dep.clone());
                    let actual = slots.get(dep).and_then(|s| s.contract_version.as_ref());
                    if !actual.is_some_and(|v| range.matches(v.as_semver())) {
                        row.flag(Blocked,json!({"code":"contract_mismatch","slot":dep,"expected":range,"actual":actual}));
                    }
                    if dep != &id
                        && self.slots.get(dep).is_some_and(|s| {
                            slots.get(dep).is_some_and(|t| {
                                s.input_schema != t.input_schema
                                    || s.output_schema != t.output_schema
                            })
                        })
                    {
                        row.flag(
                            Review,
                            json!({"code":"dependency_schema_changed","slot":dep}),
                        );
                    }
                }
            } else {
                row.flag(Review, json!({"code":"unversioned_plugin"}));
            }
            if let Some(s) = slots.get(&id) {
                if m.input_schema != s.input_schema {
                    row.flag(Blocked, json!({"code":"input_schema_mismatch","slot":id}));
                }
                if m.output_schema != s.output_schema {
                    row.flag(Blocked, json!({"code":"output_schema_mismatch","slot":id}));
                }
                if m.budget.is_some_and(|b| b > s.budget_ceiling) {
                    row.flag(Blocked,json!({"code":"budget_exceeded","requested":m.budget,"ceiling":s.budget_ceiling}));
                }
                for grant in &m.required_capabilities {
                    if !s.grants.contains(grant) {
                        row.flag(Blocked, json!({"code":"grant_missing","grant":grant}));
                    } else if self.effects.get(&grant.effect) != target.effects.get(&grant.effect) {
                        row.flag(
                            Review,
                            json!({"code":"effect_changed","effect":grant.effect}),
                        );
                    }
                }
                if let Some(old) = self.slots.get(&id) {
                    if m.budget.is_none() && old.budget_ceiling != s.budget_ceiling {
                        row.flag(Review,json!({"code":"inherited_budget_changed","before":old.budget_ceiling,"after":s.budget_ceiling}));
                    }
                    for grant in &s.grants {
                        if !old.grants.contains(grant) {
                            row.flag(Review, json!({"code":"grant_added","grant":grant}));
                        }
                    }
                }
            } else {
                row.flag(Blocked, json!({"code":"missing_slot","slot":id}));
            }
            let mut declared = vec![];
            for d in &m.declares_slots {
                if slots.contains_key(&d.id) {
                    row.flag(Blocked, json!({"code":"slot_collision","slot":d.id}));
                    continue;
                }
                let grants = d.grants.grants().to_vec();
                if let Some(parent) = &d.parent_slot {
                    dependencies.insert(parent.clone());
                    if !slots.get(parent).is_some_and(|p| {
                        d.budget <= p.budget_ceiling && grants.iter().all(|g| p.grants.contains(g))
                    }) {
                        row.flag(
                            Blocked,
                            json!({"code":"invalid_parent","slot":d.id,"parent":parent}),
                        );
                    }
                }
                slots.insert(
                    d.id.clone(),
                    SlotContract {
                        contract_version: d.contract_version.clone(),
                        input_schema: d.input_schema.clone(),
                        output_schema: d.output_schema.clone(),
                        grants,
                        budget_ceiling: d.budget,
                    },
                );
                declared.push(d.id.clone());
            }
            for dep in dependencies {
                if let Some(&(status, ref name)) = impact.get(&dep) {
                    row.flag(
                        status,
                        json!({"code":"upstream_plugin","slot":dep,"plugin":name}),
                    );
                }
            }
            if row.status != Compatible {
                for slot in declared.into_iter().chain([id]) {
                    impact.insert(slot, (row.status, row.name.clone()));
                }
            }
            plugins.push(row);
        }
        Ok(CompatibilityReport {
            format: 1,
            mode: "static",
            product: self.product.clone(),
            from_version: self.version.clone(),
            to_version: target.version.clone(),
            status: plugins.iter().map(|r| r.status).max().unwrap_or_default(),
            plugins,
            changes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escapes_paths_and_distinguishes_null_from_absence() {
        let mut out = vec![];
        diff(
            "",
            &json!({"a/~":null,"b":[1]}),
            &json!({"b":[],"c":null}),
            &mut out,
        );
        assert_eq!(
            json!(out),
            json!([
                {"op":"remove","path":"/a~1~0","before":null},
                {"op":"replace","path":"/b","before":[1],"after":[]},
                {"op":"add","path":"/c","after":null}
            ])
        );
    }
}
