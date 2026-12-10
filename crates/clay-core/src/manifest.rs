//! Modules, the immutable [`Base`], overlay manifests, and pure
//! [`compose`] (invariants I4, I6).
//!
//! v0.0.1 implements `replaces` only: an overlay whose manifest uses
//! `extends` is rejected by [`compose`] with
//! [`Error::ExtendsUnsupported`].

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::capability::CapabilityGrant;
use crate::error::{Error, Result};
use crate::ids::{BaseDigest, ModuleId, OverlayName, Version};

/// Source language of a module. v0.0.1 isolate code is ordinary ES2020
/// JavaScript (I6 staging note in PLAN.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Js,
}

/// One module of source code, identified within a stack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Module {
    pub id: ModuleId,
    pub language: Language,
    pub source: String,
}

impl Module {
    /// A JavaScript module.
    pub fn js(id: ModuleId, source: impl Into<String>) -> Self {
        Self {
            id,
            language: Language::Js,
            source: source.into(),
        }
    }

    pub fn with_language(mut self, language: Language) -> Self {
        self.language = language;
        self
    }
}

/// One replaceable slot of the base: the module it provides plus the
/// schemas, grants, and budget ceiling an overlay targeting it must obey.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub id: ModuleId,
    pub module: Module,
    pub input_schema: Value,
    pub output_schema: Value,
    pub grants: Vec<CapabilityGrant>,
    pub budget_ceiling: usize,
}

impl Slot {
    pub fn new(
        id: ModuleId,
        module: Module,
        input_schema: Value,
        output_schema: Value,
        grants: Vec<CapabilityGrant>,
        budget_ceiling: usize,
    ) -> Result<Self> {
        if module.id != id {
            return Err(Error::InvalidManifest(format!(
                "slot '{id}' module id '{}' does not match the slot id",
                module.id
            )));
        }
        Ok(Self {
            id,
            module,
            input_schema,
            output_schema,
            grants,
            budget_ceiling,
        })
    }
}

/// The immutable base every overlay composes on top of (I4).
///
/// The digest is computed once, at construction, from the canonical
/// (sorted) slot definitions; nothing mutates a `Base` afterwards.
#[derive(Clone, Debug, PartialEq)]
pub struct Base {
    slots: BTreeMap<ModuleId, Slot>,
    digest: BaseDigest,
}

impl Base {
    pub fn new(slots: Vec<Slot>) -> Result<Self> {
        let mut map: BTreeMap<ModuleId, Slot> = BTreeMap::new();
        for slot in slots {
            if slot.module.id != slot.id {
                return Err(Error::InvalidManifest(format!(
                    "slot '{}' module id '{}' does not match the slot id",
                    slot.id, slot.module.id
                )));
            }
            if map.contains_key(&slot.id) {
                return Err(Error::DuplicateSlot(slot.id.clone()));
            }
            map.insert(slot.id.clone(), slot);
        }
        let digest = BaseDigest::from_sha256(&digest_slots(&map));
        Ok(Self { slots: map, digest })
    }

    pub fn empty() -> Self {
        Self {
            slots: BTreeMap::new(),
            digest: BaseDigest::from_sha256(&digest_slots(&BTreeMap::new())),
        }
    }

    pub fn slot(&self, id: &ModuleId) -> Option<&Slot> {
        self.slots.get(id)
    }

    pub fn slots(&self) -> &BTreeMap<ModuleId, Slot> {
        &self.slots
    }

    /// SHA-256 digest of this base's content.
    pub fn digest(&self) -> &BaseDigest {
        &self.digest
    }
}

fn digest_slots(slots: &BTreeMap<ModuleId, Slot>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for slot in slots.values() {
        hasher.update(slot.id.as_str().as_bytes());
        hasher.update([0u8]);
        let bytes = serde_json::to_vec(slot).expect("slot serializes to JSON");
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().into()
}

/// Declared intent of an overlay: `replaces` **or** `extends` exactly one
/// slot. Deserialization and [`OverlayManifest::validate`] both enforce
/// this; [`compose`] then rejects `extends` in v0.0.1.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OverlayManifest {
    pub name: OverlayName,
    pub version: Version,
    pub replaces: Option<ModuleId>,
    pub extends: Option<ModuleId>,
    pub required_capabilities: Vec<CapabilityGrant>,
    pub input_schema: Value,
    pub output_schema: Value,
    /// Requested per-invocation effect-call budget for the replaced
    /// slot. `None` requests the slot's budget ceiling. Admission
    /// rejects a request above the ceiling (2.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    /// Module ids of declared tests shipped in this overlay's modules.
    /// The admission pipeline invokes each test module (with `null`
    /// input) in a throwaway generation; a test that throws or returns
    /// `false` rejects the overlay. An empty list passes the test check.
    pub tests: Vec<String>,
}

impl OverlayManifest {
    pub fn builder(name: OverlayName, version: Version) -> OverlayManifestBuilder {
        OverlayManifestBuilder {
            name,
            version,
            replaces: None,
            extends: None,
            required_capabilities: Vec::new(),
            input_schema: None,
            output_schema: None,
            budget: None,
            tests: Vec::new(),
        }
    }

    /// Exactly one of `replaces` / `extends` must be set.
    pub fn validate(&self) -> Result<()> {
        match (&self.replaces, &self.extends) {
            (Some(_), None) | (None, Some(_)) => Ok(()),
            (Some(_), Some(_)) => Err(Error::InvalidManifest(
                "exactly one of 'replaces' or 'extends' must be set, got both".to_string(),
            )),
            (None, None) => Err(Error::InvalidManifest(
                "exactly one of 'replaces' or 'extends' must be set, got neither".to_string(),
            )),
        }
    }
}

/// Builder for [`OverlayManifest`]; unset schemas default to JSON `null`.
#[derive(Clone, Debug)]
pub struct OverlayManifestBuilder {
    name: OverlayName,
    version: Version,
    replaces: Option<ModuleId>,
    extends: Option<ModuleId>,
    required_capabilities: Vec<CapabilityGrant>,
    input_schema: Option<Value>,
    output_schema: Option<Value>,
    budget: Option<usize>,
    tests: Vec<String>,
}

impl OverlayManifestBuilder {
    pub fn replaces(mut self, slot: ModuleId) -> Self {
        self.replaces = Some(slot);
        self
    }

    pub fn extends(mut self, slot: ModuleId) -> Self {
        self.extends = Some(slot);
        self
    }

    pub fn required_capabilities(mut self, capabilities: Vec<CapabilityGrant>) -> Self {
        self.required_capabilities = capabilities;
        self
    }

    pub fn capability(mut self, grant: CapabilityGrant) -> Self {
        self.required_capabilities.push(grant);
        self
    }

    pub fn input_schema(mut self, schema: Value) -> Self {
        self.input_schema = Some(schema);
        self
    }

    pub fn output_schema(mut self, schema: Value) -> Self {
        self.output_schema = Some(schema);
        self
    }

    /// Request an effect-call budget for the replaced slot (at most the
    /// slot's budget ceiling; enforced at admission). Unset requests the
    /// ceiling itself.
    pub fn budget(mut self, budget: usize) -> Self {
        self.budget = Some(budget);
        self
    }

    pub fn test(mut self, test: impl Into<String>) -> Self {
        self.tests.push(test.into());
        self
    }

    pub fn build(self) -> Result<OverlayManifest> {
        let manifest = OverlayManifest {
            name: self.name,
            version: self.version,
            replaces: self.replaces,
            extends: self.extends,
            required_capabilities: self.required_capabilities,
            input_schema: self.input_schema.unwrap_or(Value::Null),
            output_schema: self.output_schema.unwrap_or(Value::Null),
            budget: self.budget,
            tests: self.tests,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

#[derive(Deserialize)]
struct OverlayManifestRaw {
    name: OverlayName,
    version: Version,
    #[serde(default)]
    replaces: Option<ModuleId>,
    #[serde(default)]
    extends: Option<ModuleId>,
    #[serde(default)]
    required_capabilities: Vec<CapabilityGrant>,
    input_schema: Value,
    output_schema: Value,
    #[serde(default)]
    budget: Option<usize>,
    #[serde(default)]
    tests: Vec<String>,
}

impl TryFrom<OverlayManifestRaw> for OverlayManifest {
    type Error = Error;

    fn try_from(raw: OverlayManifestRaw) -> Result<Self> {
        let manifest = Self {
            name: raw.name,
            version: raw.version,
            replaces: raw.replaces,
            extends: raw.extends,
            required_capabilities: raw.required_capabilities,
            input_schema: raw.input_schema,
            output_schema: raw.output_schema,
            budget: raw.budget,
            tests: raw.tests,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

impl<'de> Deserialize<'de> for OverlayManifest {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let raw = OverlayManifestRaw::deserialize(deserializer)?;
        Self::try_from(raw).map_err(serde::de::Error::custom)
    }
}

/// An agent-submitted named overlay: manifest plus modules. An `Overlay`
/// is inert data — it cannot run until admission mints an
/// [`crate::AdmittedOverlay`] from it (I3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Overlay {
    pub manifest: OverlayManifest,
    pub modules: Vec<Module>,
}

impl Overlay {
    pub fn new(manifest: OverlayManifest, modules: Vec<Module>) -> Self {
        Self { manifest, modules }
    }

    pub fn name(&self) -> &OverlayName {
        &self.manifest.name
    }
}

/// Provenance of one applied overlay layer in a [`ModuleStack`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackLayer {
    pub overlay: OverlayName,
    pub replaces: ModuleId,
}

/// The resolved module set produced by [`compose`]: base modules with
/// overlay replacements applied, in explicit activation order.
///
/// Beside the modules, the stack carries each layer's effective grants
/// and budget, computed by `compose` (2.2): for a replaced slot, the
/// slot's grants intersected with the overlay's declared grants; for a
/// base slot, the slot's grants. Filtering those grants to *registered*
/// effects happens when an isolate loads the stack (the registered set
/// lives on the `EffectTable`, not on the base).
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleStack {
    modules: BTreeMap<ModuleId, Module>,
    layers: Vec<StackLayer>,
    layer_grants: BTreeMap<ModuleId, Vec<CapabilityGrant>>,
    layer_budgets: BTreeMap<ModuleId, usize>,
    base_digest: BaseDigest,
}

impl ModuleStack {
    pub fn module(&self, id: &ModuleId) -> Option<&Module> {
        self.modules.get(id)
    }

    pub fn modules(&self) -> &BTreeMap<ModuleId, Module> {
        &self.modules
    }

    /// Overlay layers in activation order (base is implicit).
    pub fn layers(&self) -> &[StackLayer] {
        &self.layers
    }

    /// Effective grants for one module: the slot grants intersected with
    /// the replacing overlay's declared grants (exact `(effect,
    /// constraint)` matches), or the slot grants for a base module.
    /// Modules shipped by an overlay (helpers, declared tests) carry
    /// the grants of the slot that overlay replaces.
    pub fn layer_grants(&self, module: &ModuleId) -> Option<&[CapabilityGrant]> {
        self.layer_grants.get(module).map(Vec::as_slice)
    }

    /// Effective grants for every module in the stack.
    pub fn layer_grants_map(&self) -> &BTreeMap<ModuleId, Vec<CapabilityGrant>> {
        &self.layer_grants
    }

    /// Effective effect-call budget for one module: the slot ceiling,
    /// lowered to the replacing overlay's requested budget when one is
    /// declared.
    pub fn effective_budget(&self, module: &ModuleId) -> Option<usize> {
        self.layer_budgets.get(module).copied()
    }

    /// Effective budgets for every module in the stack.
    pub fn layer_budgets(&self) -> &BTreeMap<ModuleId, usize> {
        &self.layer_budgets
    }

    pub fn base_digest(&self) -> &BaseDigest {
        &self.base_digest
    }
}

/// Purely compose `base` with `overlays` in explicit activation order.
///
/// The resulting stack records each layer's effective grants (slot
/// grants ∩ overlay-declared grants, by exact equality) and effective
/// budget (slot ceiling lowered by a declared overlay budget).
///
/// Never mutates the base or the overlays (I4). Implements `replaces`
/// only: an `extends` overlay is rejected with
/// [`Error::ExtendsUnsupported`]. Also rejects structurally invalid
/// manifests, duplicate overlay names, missing target slots, two
/// overlays replacing the same slot ([`Error::ReplaceCollision`]),
/// duplicate module ids within one overlay, and a replacing overlay
/// that ships no module for the slot it replaces.
pub fn compose(base: &Base, overlays: &[Overlay]) -> Result<ModuleStack> {
    for overlay in overlays {
        overlay.manifest.validate()?;
    }

    let mut seen_names: HashSet<&OverlayName> = HashSet::new();
    for overlay in overlays {
        if !seen_names.insert(&overlay.manifest.name) {
            return Err(Error::DuplicateOverlayName(overlay.manifest.name.clone()));
        }
    }

    for overlay in overlays {
        if overlay.manifest.extends.is_some() {
            return Err(Error::ExtendsUnsupported);
        }
    }

    let mut replaced_slots: HashSet<&ModuleId> = HashSet::new();
    for overlay in overlays {
        let slot_id = overlay.manifest.replaces.as_ref().expect(
            "validate() guarantees exactly one of replaces/extends, and extends was rejected above",
        );
        if base.slot(slot_id).is_none() {
            return Err(Error::MissingTarget(slot_id.clone()));
        }
        if !replaced_slots.insert(slot_id) {
            return Err(Error::ReplaceCollision(slot_id.clone()));
        }
        let mut module_ids: HashSet<&ModuleId> = HashSet::new();
        for module in &overlay.modules {
            if !module_ids.insert(&module.id) {
                return Err(Error::DuplicateModuleId(module.id.clone()));
            }
        }
        if !overlay.modules.iter().any(|m| &m.id == slot_id) {
            return Err(Error::MissingReplacementModule {
                overlay: overlay.manifest.name.clone(),
                slot: slot_id.clone(),
            });
        }
    }

    let mut modules: BTreeMap<ModuleId, Module> = base
        .slots()
        .values()
        .map(|slot| (slot.id.clone(), slot.module.clone()))
        .collect();
    let mut layer_grants: BTreeMap<ModuleId, Vec<CapabilityGrant>> = base
        .slots()
        .values()
        .map(|slot| (slot.id.clone(), slot.grants.clone()))
        .collect();
    let mut layer_budgets: BTreeMap<ModuleId, usize> = base
        .slots()
        .values()
        .map(|slot| (slot.id.clone(), slot.budget_ceiling))
        .collect();
    let mut layers: Vec<StackLayer> = Vec::with_capacity(overlays.len());
    for overlay in overlays {
        let slot_id = overlay
            .manifest
            .replaces
            .clone()
            .expect("replaces is set after validation and extends rejection");
        let slot = base
            .slot(&slot_id)
            .expect("target slot existence checked above");
        // Effective grants for this layer: slot grants the overlay also
        // declared, by exact (effect, constraint) equality (2.2).
        let effective_grants: Vec<CapabilityGrant> = slot
            .grants
            .iter()
            .filter(|grant| overlay.manifest.required_capabilities.contains(grant))
            .cloned()
            .collect();
        let effective_budget = slot
            .budget_ceiling
            .min(overlay.manifest.budget.unwrap_or(slot.budget_ceiling));
        for module in &overlay.modules {
            modules.insert(module.id.clone(), module.clone());
            layer_grants.insert(module.id.clone(), effective_grants.clone());
            layer_budgets.insert(module.id.clone(), effective_budget);
        }
        layers.push(StackLayer {
            overlay: overlay.manifest.name.clone(),
            replaces: slot_id,
        });
    }

    Ok(ModuleStack {
        modules,
        layers,
        layer_grants,
        layer_budgets,
        base_digest: base.digest().clone(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::capability::CapabilityGrant;
    use crate::ids::{EffectName, ModuleId, OverlayName, Version};

    fn slot(id: &str, source: &str) -> Slot {
        let module_id = ModuleId::new(id).unwrap();
        Slot::new(
            module_id.clone(),
            Module::js(module_id, source),
            json!({"type": "object"}),
            json!({"type": "object"}),
            vec![CapabilityGrant::new(
                EffectName::new("exec").unwrap(),
                json!({"cmd": "echo"}),
            )],
            100,
        )
        .unwrap()
    }

    fn base() -> Base {
        Base::new(vec![
            slot("format", "base:format"),
            slot("policy", "base:policy"),
        ])
        .unwrap()
    }

    fn replacing_overlay(name: &str, target: &str, source: &str) -> Overlay {
        let manifest =
            OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
                .replaces(ModuleId::new(target).unwrap())
                .input_schema(json!({"type": "object"}))
                .output_schema(json!({"type": "object"}))
                .build()
                .unwrap();
        Overlay::new(
            manifest,
            vec![Module::js(ModuleId::new(target).unwrap(), source)],
        )
    }

    #[test]
    fn manifest_round_trips_through_serde() {
        let overlay = replacing_overlay("format/compact-json", "format", "overlay:format");
        let manifest = &overlay.manifest;
        let json = serde_json::to_string(manifest).unwrap();
        assert_eq!(
            serde_json::from_str::<OverlayManifest>(&json).unwrap(),
            *manifest
        );

        let overlay_json = serde_json::to_string(&overlay).unwrap();
        assert_eq!(
            serde_json::from_str::<Overlay>(&overlay_json).unwrap(),
            overlay
        );
    }

    #[test]
    fn invalid_manifests_are_rejected() {
        // Both replaces and extends (builder path).
        let both =
            OverlayManifest::builder(OverlayName::new("x/y").unwrap(), Version::new(0, 1, 0))
                .replaces(ModuleId::new("format").unwrap())
                .extends(ModuleId::new("format").unwrap())
                .build();
        assert!(matches!(both, Err(Error::InvalidManifest(_))));

        // Neither (builder path).
        let neither =
            OverlayManifest::builder(OverlayName::new("x/y").unwrap(), Version::new(0, 1, 0))
                .build();
        assert!(matches!(neither, Err(Error::InvalidManifest(_))));

        // Both via serde.
        let both_json = json!({
            "name": "x/y",
            "version": "0.1.0",
            "replaces": "format",
            "extends": "format",
            "input_schema": null,
            "output_schema": null
        })
        .to_string();
        assert!(serde_json::from_str::<OverlayManifest>(&both_json).is_err());

        // Missing name via serde.
        let nameless_json = json!({
            "version": "0.1.0",
            "replaces": "format",
            "input_schema": null,
            "output_schema": null
        })
        .to_string();
        assert!(serde_json::from_str::<OverlayManifest>(&nameless_json).is_err());
    }

    #[test]
    fn compose_replaces_slot_module() {
        let base = base();
        let overlay = replacing_overlay("format/compact-json", "format", "overlay:format");
        let stack = compose(&base, &[overlay]).unwrap();
        let format = ModuleId::new("format").unwrap();
        let policy = ModuleId::new("policy").unwrap();
        assert_eq!(stack.module(&format).unwrap().source, "overlay:format");
        assert_eq!(stack.module(&policy).unwrap().source, "base:policy");
        assert_eq!(stack.layers().len(), 1);
        assert_eq!(stack.layers()[0].replaces, format);
        assert_eq!(stack.base_digest(), base.digest());
    }

    #[test]
    fn compose_rejects_duplicate_overlay_name() {
        let base = base();
        let a = replacing_overlay("format/compact-json", "format", "a");
        let b = replacing_overlay("format/compact-json", "policy", "b");
        assert!(matches!(
            compose(&base, &[a, b]),
            Err(Error::DuplicateOverlayName(_))
        ));
    }

    #[test]
    fn compose_rejects_missing_target() {
        let base = base();
        let overlay = replacing_overlay("x/y", "ghost", "src");
        assert!(matches!(
            compose(&base, &[overlay]),
            Err(Error::MissingTarget(_))
        ));
    }

    #[test]
    fn compose_rejects_replace_collision() {
        let base = base();
        let a = replacing_overlay("format/one", "format", "a");
        let b = replacing_overlay("format/two", "format", "b");
        assert!(matches!(
            compose(&base, &[a, b]),
            Err(Error::ReplaceCollision(_))
        ));
    }

    #[test]
    fn compose_rejects_extends_in_v0_0_1() {
        let base = base();
        let manifest = OverlayManifest::builder(
            OverlayName::new("format/extends").unwrap(),
            Version::new(0, 1, 0),
        )
        .extends(ModuleId::new("format").unwrap())
        .build()
        .unwrap();
        let overlay = Overlay::new(
            manifest,
            vec![Module::js(ModuleId::new("format").unwrap(), "src")],
        );
        let err = compose(&base, &[overlay]).unwrap_err();
        assert!(matches!(err, Error::ExtendsUnsupported));
        assert_eq!(err.to_string(), "extends not supported in v0.0.1");
    }

    #[test]
    fn compose_does_not_mutate_base_or_overlays() {
        let base = base();
        let digest_before = base.digest().clone();
        let overlay = replacing_overlay("format/compact-json", "format", "overlay:format");
        let overlay_before = overlay.clone();

        let _stack = compose(&base, std::slice::from_ref(&overlay)).unwrap();

        assert_eq!(base.digest(), &digest_before);
        assert_eq!(overlay, overlay_before);
    }

    #[test]
    fn base_digest_is_stable_and_content_sensitive() {
        let a = base();
        let b = base();
        assert_eq!(a.digest(), b.digest());
        let changed = Base::new(vec![
            slot("format", "changed:format"),
            slot("policy", "base:policy"),
        ])
        .unwrap();
        assert_ne!(a.digest(), changed.digest());
        assert_eq!(b.digest().as_str().len(), 64);
    }

    #[test]
    fn base_rejects_duplicate_slots_and_mismatched_module() {
        let dup = Base::new(vec![slot("format", "a"), slot("format", "b")]);
        assert!(matches!(dup, Err(Error::DuplicateSlot(_))));

        let mut bad = slot("format", "a");
        bad.module.id = ModuleId::new("other").unwrap();
        assert!(matches!(
            Base::new(vec![bad]),
            Err(Error::InvalidManifest(_))
        ));
    }

    #[test]
    fn compose_rejects_overlay_without_replacement_module() {
        let base = base();
        let manifest = OverlayManifest::builder(
            OverlayName::new("format/helper-only").unwrap(),
            Version::new(0, 1, 0),
        )
        .replaces(ModuleId::new("format").unwrap())
        .build()
        .unwrap();
        let overlay = Overlay::new(
            manifest,
            vec![Module::js(ModuleId::new("helper").unwrap(), "src")],
        );
        assert!(matches!(
            compose(&base, &[overlay]),
            Err(Error::MissingReplacementModule { .. })
        ));
    }

    #[test]
    fn compose_records_effective_layer_grants_and_budgets() {
        // Slot grants exec + echo with ceiling 10; the overlay declares
        // echo only and requests budget 4.
        let format = ModuleId::new("format").unwrap();
        let base_slot = Slot::new(
            format.clone(),
            Module::js(format.clone(), "base:format"),
            json!({"type": "object"}),
            json!({"type": "object"}),
            vec![
                CapabilityGrant::new(EffectName::new("exec").unwrap(), json!({"cmd": "echo"})),
                CapabilityGrant::new(EffectName::new("echo").unwrap(), json!(null)),
            ],
            10,
        )
        .unwrap();
        let policy = slot("policy", "base:policy");
        let policy_grants = policy.grants.clone();
        let base = Base::new(vec![base_slot, policy]).unwrap();

        let manifest = OverlayManifest::builder(
            OverlayName::new("format/echo-only").unwrap(),
            Version::new(0, 1, 0),
        )
        .replaces(format.clone())
        .input_schema(json!({"type": "object"}))
        .output_schema(json!({"type": "object"}))
        .capability(CapabilityGrant::new(
            EffectName::new("echo").unwrap(),
            json!(null),
        ))
        .budget(4)
        .build()
        .unwrap();
        let overlay = Overlay::new(
            manifest,
            vec![
                Module::js(format.clone(), "overlay:format"),
                Module::js(ModuleId::new("helper").unwrap(), "overlay:helper"),
            ],
        );

        let stack = compose(&base, &[overlay]).unwrap();
        // Replaced slot and its shipped helper carry only the declared grant.
        let echo_only = [CapabilityGrant::new(
            EffectName::new("echo").unwrap(),
            json!(null),
        )];
        assert_eq!(stack.layer_grants(&format).unwrap(), echo_only.as_slice());
        assert_eq!(
            stack
                .layer_grants(&ModuleId::new("helper").unwrap())
                .unwrap(),
            echo_only.as_slice()
        );
        assert_eq!(stack.effective_budget(&format), Some(4));
        // Untouched base slot keeps its full grants and ceiling.
        let policy_id = ModuleId::new("policy").unwrap();
        assert_eq!(
            stack.layer_grants(&policy_id).unwrap(),
            policy_grants.as_slice()
        );
        assert_eq!(stack.effective_budget(&policy_id), Some(100));
        assert_eq!(stack.layer_budgets().len(), 3);

        // No declared budget: the ceiling stands.
        let no_budget = replacing_overlay("format/plain", "format", "overlay:format");
        let stack = compose(&base, &[no_budget]).unwrap();
        assert_eq!(stack.effective_budget(&format), Some(10));
        assert!(stack.layer_grants(&format).unwrap().is_empty());
    }

    #[test]
    fn compose_applies_overlays_in_activation_order() {
        let base = base();
        let a = replacing_overlay("format/one", "format", "a:format");
        let b = replacing_overlay("policy/two", "policy", "b:policy");
        let stack = compose(&base, &[a, b]).unwrap();
        assert_eq!(stack.layers().len(), 2);
        assert_eq!(
            stack.layers()[0].overlay,
            OverlayName::new("format/one").unwrap()
        );
        assert_eq!(
            stack.layers()[1].overlay,
            OverlayName::new("policy/two").unwrap()
        );
    }
}
