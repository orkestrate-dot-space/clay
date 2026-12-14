//! Modules, the immutable [`Base`], overlay manifests, and pure
//! [`compose`] (invariants I4, I6).
//!
//! Composition (A2) builds an explicit per-slot layer chain:
//! base → optional `replaces` → zero or more `extends` in activation
//! order. An `extends` layer's slot module may `import prev from
//! "clay:prev"` to call the previous layer; base and replaces modules
//! (and any helper module) importing `clay:prev` are rejected at
//! compose time with [`Error::InvalidPrevImport`].

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::capability::{CapabilityGrant, CapabilitySet};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_version: Option<Version>,
    pub module: Module,
    pub input_schema: Value,
    pub output_schema: Value,
    pub grants: Vec<CapabilityGrant>,
    pub budget_ceiling: usize,
}

impl Slot {
    pub fn with_contract_version(mut self, version: Version) -> Self {
        self.contract_version = Some(version);
        self
    }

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
            contract_version: None,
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
/// An optional identity (`name` / `version`, set via
/// [`Base::new_named`]) is carried for inspection
/// (`Runtime::inspect`); it is metadata only and is **not** part of
/// the digest, so an unnamed base built with [`Base::new`] keeps the
/// digest it had before identity existed.
#[derive(Clone, Debug, PartialEq)]
pub struct Base {
    name: Option<String>,
    version: Option<Version>,
    slots: BTreeMap<ModuleId, Slot>,
    digest: BaseDigest,
}

impl Base {
    pub fn new(slots: Vec<Slot>) -> Result<Self> {
        Self::from_parts(None, None, slots)
    }

    /// Build a base with an inspection identity. `name` must be
    /// non-empty; it is not validated as an identifier (a base name
    /// is a component label, not a guest-visible id) and does not
    /// affect the digest.
    pub fn new_named(name: impl Into<String>, version: Version, slots: Vec<Slot>) -> Result<Self> {
        let name = name.into();
        if name.is_empty() {
            return Err(Error::InvalidManifest(
                "base name must not be empty".to_string(),
            ));
        }
        Self::from_parts(Some(name), Some(version), slots)
    }

    fn from_parts(
        name: Option<String>,
        version: Option<Version>,
        slots: Vec<Slot>,
    ) -> Result<Self> {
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
        Ok(Self {
            name,
            version,
            slots: map,
            digest,
        })
    }

    pub fn empty() -> Self {
        Self {
            name: None,
            version: None,
            slots: BTreeMap::new(),
            digest: BaseDigest::from_sha256(&digest_slots(&BTreeMap::new())),
        }
    }

    /// Inspection identity of this base, if built with
    /// [`Base::new_named`]. `None` for [`Base::new`] / [`Base::empty`].
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Inspection version of this base, if built with
    /// [`Base::new_named`].
    pub fn version(&self) -> Option<&Version> {
        self.version.as_ref()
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

/// Which slot an overlay targets, and how: replacing its module, or
/// extending the current head of its chain via `clay:prev`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayTarget {
    Replaces(ModuleId),
    Extends(ModuleId),
}

impl OverlayTarget {
    pub fn slot(&self) -> &ModuleId {
        match self {
            OverlayTarget::Replaces(slot) | OverlayTarget::Extends(slot) => slot,
        }
    }

    pub fn is_replaces(&self) -> bool {
        matches!(self, OverlayTarget::Replaces(_))
    }

    pub fn is_extends(&self) -> bool {
        matches!(self, OverlayTarget::Extends(_))
    }
}

/// A new slot declared by an overlay (A3 attenuated sub-slots).
///
/// The declaring overlay must also ship an initial module for `id`;
/// [`compose`] registers that module as the bottom (`Declared`) layer
/// of a new slot chain, so later overlays can `replaces` or `extends`
/// the sub-slot just like a base slot.
///
/// Attenuation (I2): when `grants` is non-empty, `parent_slot` must name
/// an existing base slot or an already-declared slot, every grant must
/// exactly match a grant of that parent, and `budget` must not exceed
/// the parent's budget ceiling. With `parent_slot: None`, `grants` must
/// be empty. Admission enforces this at the capability/budget checks;
/// [`compose`] re-enforces it structurally.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeclaredSlot {
    pub id: ModuleId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_version: Option<Version>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_slot: Option<ModuleId>,
    pub input_schema: Value,
    pub output_schema: Value,
    #[serde(default)]
    pub grants: CapabilitySet,
    #[serde(default)]
    pub budget: usize,
}

impl DeclaredSlot {
    pub fn with_contract_version(mut self, version: Version) -> Self {
        self.contract_version = Some(version);
        self
    }

    pub fn new(
        id: ModuleId,
        parent_slot: Option<ModuleId>,
        input_schema: Value,
        output_schema: Value,
        grants: CapabilitySet,
        budget: usize,
    ) -> Self {
        Self {
            contract_version: None,
            id,
            parent_slot,
            input_schema,
            output_schema,
            grants,
            budget,
        }
    }

    /// The ceiling grants of this sub-slot (the `grants` of its
    /// capability set; capability ids are re-derived from registered
    /// effects at load, as for base slots).
    pub fn grant_list(&self) -> &[CapabilityGrant] {
        self.grants.grants()
    }
}

/// Resolved description of one slot in a composed stack: a base slot,
/// or an overlay-declared sub-slot (`declared_by` set, `parent_slot`
/// as declared). `grants` is the slot's ceiling grant list and
/// `budget_ceiling` its budget ceiling — an overlay targeting the slot
/// must stay within both, exactly as for base slots.
#[derive(Clone, Debug, PartialEq)]
pub struct SlotInfo {
    pub id: ModuleId,
    pub contract_version: Option<Version>,
    pub input_schema: Value,
    pub output_schema: Value,
    pub grants: Vec<CapabilityGrant>,
    pub budget_ceiling: usize,
    pub parent_slot: Option<ModuleId>,
    pub declared_by: Option<OverlayName>,
}

impl SlotInfo {
    pub fn is_declared(&self) -> bool {
        self.declared_by.is_some()
    }
}

/// Explicit product and Slot requirements, independent of package version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    pub product: String,
    pub slots: BTreeMap<ModuleId, semver::VersionReq>,
}

/// Declared intent of an overlay: `replaces` **or** `extends` exactly one
/// slot. Deserialization and [`OverlayManifest::validate`] both enforce
/// this; [`compose`] then builds the per-slot chain.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OverlayManifest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<Compatibility>,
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
    /// New sub-slots this overlay declares (A3). The overlay must ship
    /// an initial module for each declared `id`. Defaults to empty, so
    /// manifests written before A3 deserialize unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declares_slots: Vec<DeclaredSlot>,
}

impl OverlayManifest {
    pub fn builder(name: OverlayName, version: Version) -> OverlayManifestBuilder {
        OverlayManifestBuilder {
            compatibility: None,
            name,
            version,
            replaces: None,
            extends: None,
            required_capabilities: Vec::new(),
            input_schema: None,
            output_schema: None,
            budget: None,
            tests: Vec::new(),
            declares_slots: Vec::new(),
        }
    }

    /// Exactly one of `replaces` / `extends` must be set, and declared
    /// sub-slot ids must not repeat within this manifest.
    pub fn validate(&self) -> Result<()> {
        match (&self.replaces, &self.extends) {
            (Some(_), None) | (None, Some(_)) => {}
            (Some(_), Some(_)) => {
                return Err(Error::InvalidManifest(
                    "exactly one of 'replaces' or 'extends' must be set, got both".to_string(),
                ))
            }
            (None, None) => {
                return Err(Error::InvalidManifest(
                    "exactly one of 'replaces' or 'extends' must be set, got neither".to_string(),
                ))
            }
        }
        let mut seen: HashSet<&ModuleId> = HashSet::new();
        for slot in &self.declares_slots {
            if !seen.insert(&slot.id) {
                return Err(Error::InvalidManifest(format!(
                    "declared slot '{}' is declared more than once in one manifest",
                    slot.id
                )));
            }
        }
        Ok(())
    }

    // Called by both admission and composition. A previously admitted
    // Plugin may see a different set of declared Slots at activation.
    pub(crate) fn check_contracts<'a>(
        &self,
        base: &Base,
        lookup: impl Fn(&ModuleId) -> Option<&'a Version>,
    ) -> Result<()> {
        let Some(req) = &self.compatibility else {
            return Ok(());
        };
        let invalid =
            |why: String| Error::InvalidManifest(format!("Plugin '{}': {why}", self.name));
        if base.name() != Some(req.product.as_str()) {
            return Err(invalid(format!(
                "requires product '{}', found '{}'",
                req.product,
                base.name().unwrap_or("(unnamed)")
            )));
        }
        if !req.slots.contains_key(self.target().slot()) {
            return Err(invalid(format!(
                "missing contract requirement for target '{}'",
                self.target().slot()
            )));
        }
        for (id, range) in &req.slots {
            let version = lookup(id).ok_or_else(|| {
                invalid(format!(
                    "slot '{id}' has no available contract version (requires {range})"
                ))
            })?;
            if !range.matches(version.as_semver()) {
                return Err(invalid(format!(
                    "slot '{id}' requires contract {range}, found {version}"
                )));
            }
        }
        Ok(())
    }

    /// The overlay's single target, as an [`OverlayTarget`].
    pub fn target(&self) -> OverlayTarget {
        match (&self.replaces, &self.extends) {
            (Some(slot), None) => OverlayTarget::Replaces(slot.clone()),
            (None, Some(slot)) => OverlayTarget::Extends(slot.clone()),
            _ => unreachable!("validate() guarantees exactly one target"),
        }
    }
}

/// Builder for [`OverlayManifest`]; unset schemas default to JSON `null`.
#[derive(Clone, Debug)]
pub struct OverlayManifestBuilder {
    compatibility: Option<Compatibility>,
    name: OverlayName,
    version: Version,
    replaces: Option<ModuleId>,
    extends: Option<ModuleId>,
    required_capabilities: Vec<CapabilityGrant>,
    input_schema: Option<Value>,
    output_schema: Option<Value>,
    budget: Option<usize>,
    tests: Vec<String>,
    declares_slots: Vec<DeclaredSlot>,
}

impl OverlayManifestBuilder {
    pub fn compatibility(mut self, requires: Compatibility) -> Self {
        self.compatibility = Some(requires);
        self
    }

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

    /// Declare one new sub-slot (A3). The overlay must ship an initial
    /// module for `slot.id`.
    pub fn declares_slot(mut self, slot: DeclaredSlot) -> Self {
        self.declares_slots.push(slot);
        self
    }

    /// Declare several new sub-slots (A3); appended in order, so a
    /// later entry may name an earlier one as its `parent_slot`.
    pub fn declared_slots(mut self, slots: Vec<DeclaredSlot>) -> Self {
        self.declares_slots.extend(slots);
        self
    }

    pub fn build(self) -> Result<OverlayManifest> {
        let manifest = OverlayManifest {
            compatibility: self.compatibility,
            name: self.name,
            version: self.version,
            replaces: self.replaces,
            extends: self.extends,
            required_capabilities: self.required_capabilities,
            input_schema: self.input_schema.unwrap_or(Value::Null),
            output_schema: self.output_schema.unwrap_or(Value::Null),
            budget: self.budget,
            tests: self.tests,
            declares_slots: self.declares_slots,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

#[derive(Deserialize)]
struct OverlayManifestRaw {
    #[serde(default)]
    compatibility: Option<Compatibility>,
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
    #[serde(default)]
    declares_slots: Vec<DeclaredSlot>,
}

impl TryFrom<OverlayManifestRaw> for OverlayManifest {
    type Error = Error;

    fn try_from(raw: OverlayManifestRaw) -> Result<Self> {
        let manifest = Self {
            compatibility: raw.compatibility,
            name: raw.name,
            version: raw.version,
            replaces: raw.replaces,
            extends: raw.extends,
            required_capabilities: raw.required_capabilities,
            input_schema: raw.input_schema,
            output_schema: raw.output_schema,
            budget: raw.budget,
            tests: raw.tests,
            declares_slots: raw.declares_slots,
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

    /// Identity of the parsed, runnable package. Key and file enumeration
    /// order are irrelevant. Array order in the manifest and source bytes matter.
    pub fn package_digest(&self) -> String {
        let mut modules: Vec<_> = self.modules.iter().collect();
        modules.sort_by(|a, b| a.id.cmp(&b.id));
        let mut data = serde_json::json!({"manifest": self.manifest, "modules": modules});
        data.sort_all_objects();
        let mut hash = Sha256::new();
        hash.update(b"clay-package-v1\0");
        hash.update(serde_json::to_vec(&data).expect("package is JSON"));
        format!("sha256:{:x}", hash.finalize())
    }

    pub fn name(&self) -> &OverlayName {
        &self.manifest.name
    }
}

/// Provenance of one applied overlay layer in a [`ModuleStack`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackLayer {
    pub overlay: OverlayName,
    pub target: OverlayTarget,
}

impl StackLayer {
    /// The slot this layer targets.
    pub fn slot(&self) -> &ModuleId {
        self.target.slot()
    }

    /// `Some(slot)` when this layer replaces its slot.
    pub fn replaces(&self) -> Option<&ModuleId> {
        match &self.target {
            OverlayTarget::Replaces(slot) => Some(slot),
            OverlayTarget::Extends(_) => None,
        }
    }

    /// `Some(slot)` when this layer extends its slot.
    pub fn extends(&self) -> Option<&ModuleId> {
        match &self.target {
            OverlayTarget::Extends(slot) => Some(slot),
            OverlayTarget::Replaces(_) => None,
        }
    }
}

/// How one layer sits in its slot's chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayerKind {
    Base,
    /// Initial layer of an overlay-declared sub-slot (A3): the bottom
    /// of that slot's chain, shipped by the declaring overlay. Like
    /// `Base` it has no previous layer, so `clay:prev` is invalid in it.
    Declared,
    Replaces,
    Extends,
}

/// One layer of a slot's chain: the module serving the slot at that
/// point in the chain, with its own effective grants and budget.
///
/// `grants` is the slot ∩ overlay-declared intersection for this layer
/// (the base layer carries the full slot grants); filtering to
/// *registered* effects happens when an isolate loads the stack. Every
/// layer keeps its own grants, so a layer calling `clay:prev` runs the
/// previous layer under the previous layer's grants — never the
/// extender's, and the extender never inherits the previous layer's.
#[derive(Clone, Debug, PartialEq)]
pub struct SlotLayer {
    pub slot: ModuleId,
    pub kind: LayerKind,
    /// `None` for the base layer.
    pub overlay: Option<OverlayName>,
    /// `None` for the base layer.
    pub version: Option<Version>,
    /// The slot module (`module.id == slot`) at this layer.
    pub module: Module,
    pub grants: Vec<CapabilityGrant>,
    pub budget: usize,
}

impl SlotLayer {
    /// Unique internal name for this layer, e.g.
    /// `clay:layer/<overlay>@<version>/<slot>` for overlay layers and
    /// `clay:base/<slot>` for the base. It contains characters guest
    /// module ids cannot (`:`, `@`), so guest code can never import a
    /// raw layer by this name; isolate backends use it as the layer's
    /// module name and as the key for per-layer capability sets.
    pub fn vm_name(&self) -> String {
        match self.kind {
            LayerKind::Base => format!("clay:base/{}", self.slot),
            LayerKind::Declared | LayerKind::Replaces | LayerKind::Extends => format!(
                "clay:layer/{}@{}/{}",
                self.overlay
                    .as_ref()
                    .expect("overlay layers carry an overlay name"),
                self.version
                    .as_ref()
                    .expect("overlay layers carry a version"),
                self.slot
            ),
        }
    }

    pub fn is_extends(&self) -> bool {
        self.kind == LayerKind::Extends
    }

    /// This layer's effective grants (slot ∩ declared; registered
    /// filtering happens at load). Same as the `grants` field.
    pub fn effective_grants(&self) -> &[CapabilityGrant] {
        &self.grants
    }
}

/// A non-slot module shipped by an overlay, attached to that overlay's
/// layer. Helpers carry their overlay's effective grants for the
/// targeted slot, as in v0.0.1.
#[derive(Clone, Debug, PartialEq)]
pub struct HelperLayer {
    pub overlay: OverlayName,
    pub version: Version,
    /// The slot the shipping overlay targets.
    pub target_slot: ModuleId,
    pub module: Module,
    pub grants: Vec<CapabilityGrant>,
    pub budget: usize,
}

impl HelperLayer {
    /// This helper's effective grants. Same as the `grants` field.
    pub fn effective_grants(&self) -> &[CapabilityGrant] {
        &self.grants
    }

    /// Unique internal name, `clay:helper/<overlay>@<version>/<id>`.
    pub fn vm_name(&self) -> String {
        format!(
            "clay:helper/{}@{}/{}",
            self.overlay, self.version, self.module.id
        )
    }
}

/// The resolved module set produced by [`compose`]: per-slot layer
/// chains (base → optional replaces → extends…) with overlay helpers,
/// in explicit activation order.
///
/// Beside the chains, the stack carries a flat guest-id view
/// (`modules`, `layer_grants`, `layer_budgets`) for compatibility: for
/// a slot it holds the *head* (topmost) layer's module/grants/budget,
/// and for helper ids the last-shipped helper's. The authoritative
/// per-layer data is [`ModuleStack::slot_chains`] /
/// [`ModuleStack::helpers`]: every layer carries its own effective
/// grants (slot grants ∩ its overlay's declared grants; base carries
/// the slot grants) and budget, computed by `compose` (2.2). Filtering
/// those grants to *registered* effects happens when an isolate loads
/// the stack (the registered set lives on the `EffectTable`).
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleStack {
    modules: BTreeMap<ModuleId, Module>,
    layers: Vec<StackLayer>,
    layer_grants: BTreeMap<ModuleId, Vec<CapabilityGrant>>,
    layer_budgets: BTreeMap<ModuleId, usize>,
    slot_chains: BTreeMap<ModuleId, Vec<SlotLayer>>,
    slot_infos: BTreeMap<ModuleId, SlotInfo>,
    helpers: Vec<HelperLayer>,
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

    /// Effective grants for one module in the flat guest-id view: the
    /// head layer's grants (slot grants intersected with the head
    /// overlay's declared grants, exact `(effect, constraint)`
    /// matches), or the last-shipped helper's grants. For per-layer
    /// grants use [`ModuleStack::slot_chains`].
    pub fn layer_grants(&self, module: &ModuleId) -> Option<&[CapabilityGrant]> {
        self.layer_grants.get(module).map(Vec::as_slice)
    }

    /// Effective grants for every module in the flat guest-id view.
    pub fn layer_grants_map(&self) -> &BTreeMap<ModuleId, Vec<CapabilityGrant>> {
        &self.layer_grants
    }

    /// Effective effect-call budget for one module in the flat
    /// guest-id view: the head layer's budget (slot ceiling lowered
    /// by a declared overlay budget).
    pub fn effective_budget(&self, module: &ModuleId) -> Option<usize> {
        self.layer_budgets.get(module).copied()
    }

    /// Effective budgets for every module in the flat guest-id view.
    pub fn layer_budgets(&self) -> &BTreeMap<ModuleId, usize> {
        &self.layer_budgets
    }

    /// The layer chain for one slot, bottom (base) to head (topmost
    /// extends, or replaces/base when nothing extends it).
    pub fn slot_chain(&self, slot: &ModuleId) -> Option<&[SlotLayer]> {
        self.slot_chains.get(slot).map(Vec::as_slice)
    }

    /// Every slot's layer chain, keyed by slot id.
    pub fn slot_chains(&self) -> &BTreeMap<ModuleId, Vec<SlotLayer>> {
        &self.slot_chains
    }

    /// The head (topmost) layer of a slot's chain.
    pub fn head_layer(&self, slot: &ModuleId) -> Option<&SlotLayer> {
        self.slot_chains.get(slot).and_then(|chain| chain.last())
    }

    /// Resolved info for one slot (base slot or overlay-declared
    /// sub-slot) in this stack.
    pub fn slot_info(&self, slot: &ModuleId) -> Option<&SlotInfo> {
        self.slot_infos.get(slot)
    }

    /// Every slot in this stack (base slots plus declared sub-slots),
    /// keyed by slot id.
    pub fn slot_infos(&self) -> &BTreeMap<ModuleId, SlotInfo> {
        &self.slot_infos
    }

    /// Whether `slot` is a slot (base or declared) in this stack.
    /// Helper module ids are not slots.
    pub fn is_slot(&self, slot: &ModuleId) -> bool {
        self.slot_infos.contains_key(slot)
    }

    /// All overlay helper layers in activation order.
    pub fn helpers(&self) -> &[HelperLayer] {
        &self.helpers
    }

    /// Internal VM name serving a guest entry id: the head slot
    /// layer's VM name for slot ids, else the last-shipped helper's.
    pub fn vm_name_for_entry(&self, entry: &ModuleId) -> Option<String> {
        if let Some(head) = self.head_layer(entry) {
            return Some(head.vm_name());
        }
        self.helpers
            .iter()
            .rev()
            .find(|helper| &helper.module.id == entry)
            .map(|helper| helper.vm_name())
    }

    pub fn base_digest(&self) -> &BaseDigest {
        &self.base_digest
    }
}

/// Whether `source` statically references the `clay:prev` specifier
/// (a quoted `"clay:prev"` / `'clay:prev'`). Conservative: any quoted
/// occurrence counts, in an import or a dynamic `import()`.
pub(crate) fn imports_clay_prev(source: &str) -> bool {
    source.contains("\"clay:prev\"") || source.contains("'clay:prev'")
}

/// The module id of the first module in `overlay` that illegally
/// imports `clay:prev`: every module of a `replaces` overlay, and
/// every non-slot (helper) module of an `extends` overlay. An extends
/// layer's slot module is the only module allowed to import it; in
/// particular the initial module of a declared sub-slot (the bottom
/// `Declared` layer, which has no previous layer) may never import it.
pub(crate) fn invalid_prev_import(overlay: &Overlay) -> Option<ModuleId> {
    let target = overlay.manifest.target();
    for module in &overlay.modules {
        let allowed = target.is_extends() && module.id == *target.slot();
        if !allowed && imports_clay_prev(&module.source) {
            return Some(module.id.clone());
        }
    }
    None
}

/// Purely compose `base` with `overlays` in explicit activation order.
///
/// The resulting stack records each layer's effective grants (slot
/// grants ∩ overlay-declared grants, by exact equality) and effective
/// budget (slot ceiling lowered by a declared overlay budget).
///
/// Never mutates the base or the overlays (I4). Each slot's chain is
/// base → optional `replaces` → zero or more `extends` in activation
/// order; every layer records its own effective grants and budget.
/// Also rejects structurally invalid manifests, duplicate overlay
/// names, missing target slots, a second `replaces` on one slot
/// ([`Error::ReplaceCollision`]), a `replaces` after any `extends` on
/// the same slot ([`Error::ReplaceAfterExtends`]), duplicate module
/// ids within one overlay, an overlay that ships no module for its
/// targeted slot, and invalid `clay:prev` imports
/// ([`Error::InvalidPrevImport`]: in any base module, any module of a
/// `replaces` overlay, or any helper module).
///
/// Declared sub-slots (A3) register in activation order: an overlay's
/// `declares_slots` become new slot chains (initial `Declared` layer
/// from the shipped module) that *later* overlays may target. A
/// declared id colliding with a base slot or an earlier declared slot
/// is [`Error::DuplicateSlot`]; a non-empty-grants declaration with no
/// (or a missing) parent, a grant the parent does not hold, or a
/// budget above the parent ceiling is rejected here as
/// [`Error::InvalidManifest`] / [`Error::MissingTarget`] (admission
/// reports the same violations earlier, at its capability/budget
/// checks). Dropping the declaring overlay therefore fails to compose
/// if a still-active overlay targets (or parents from) its sub-slot.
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

    // Base modules may never import `clay:prev` (there is no previous
    // layer below the base).
    for slot in base.slots().values() {
        if imports_clay_prev(&slot.module.source) {
            return Err(Error::InvalidPrevImport {
                module: slot.module.id.clone(),
            });
        }
    }

    // Per-slot chains start at the base layer (full slot grants).
    let mut slot_chains: BTreeMap<ModuleId, Vec<SlotLayer>> = base
        .slots()
        .values()
        .map(|slot| {
            (
                slot.id.clone(),
                vec![SlotLayer {
                    slot: slot.id.clone(),
                    kind: LayerKind::Base,
                    overlay: None,
                    version: None,
                    module: slot.module.clone(),
                    grants: slot.grants.clone(),
                    budget: slot.budget_ceiling,
                }],
            )
        })
        .collect();
    let mut slot_infos: BTreeMap<ModuleId, SlotInfo> = base
        .slots()
        .values()
        .map(|slot| {
            (
                slot.id.clone(),
                SlotInfo {
                    contract_version: slot.contract_version.clone(),
                    id: slot.id.clone(),
                    input_schema: slot.input_schema.clone(),
                    output_schema: slot.output_schema.clone(),
                    grants: slot.grants.clone(),
                    budget_ceiling: slot.budget_ceiling,
                    parent_slot: None,
                    declared_by: None,
                },
            )
        })
        .collect();
    let mut helpers: Vec<HelperLayer> = Vec::new();
    let mut layers: Vec<StackLayer> = Vec::with_capacity(overlays.len());
    // Per-slot chain state, in activation order. Sequential: a target
    // or parent may name a base slot or a sub-slot declared by an
    // *earlier* overlay (or earlier in this overlay's declares_slots).
    let mut replaced_slots: HashSet<ModuleId> = HashSet::new();
    let mut extended_slots: HashSet<ModuleId> = HashSet::new();
    for overlay in overlays {
        let target = overlay.manifest.target();
        let slot_id = target.slot().clone();
        let Some(target_info) = slot_infos.get(&slot_id).cloned() else {
            return Err(Error::MissingTarget(slot_id.clone()));
        };
        overlay
            .manifest
            .check_contracts(base, |id| slot_infos.get(id)?.contract_version.as_ref())?;
        match &target {
            OverlayTarget::Replaces(_) => {
                if extended_slots.contains(&slot_id) {
                    return Err(Error::ReplaceAfterExtends(slot_id.clone()));
                }
                if !replaced_slots.insert(slot_id.clone()) {
                    return Err(Error::ReplaceCollision(slot_id.clone()));
                }
            }
            OverlayTarget::Extends(_) => {
                extended_slots.insert(slot_id.clone());
            }
        }
        let mut module_ids: HashSet<&ModuleId> = HashSet::new();
        for module in &overlay.modules {
            if !module_ids.insert(&module.id) {
                return Err(Error::DuplicateModuleId(module.id.clone()));
            }
        }
        if !overlay.modules.iter().any(|m| m.id == slot_id) {
            return Err(Error::MissingReplacementModule {
                overlay: overlay.manifest.name.clone(),
                slot: slot_id.clone(),
            });
        }
        if let Some(module) = invalid_prev_import(overlay) {
            return Err(Error::InvalidPrevImport { module });
        }

        // Register this overlay's declared sub-slots (A3): each ships
        // its initial module, which becomes the bottom `Declared`
        // layer of a new chain other overlays may later target.
        let mut declared_ids_this: HashSet<ModuleId> = HashSet::new();
        for declared in &overlay.manifest.declares_slots {
            if slot_infos.contains_key(&declared.id)
                || !declared_ids_this.insert(declared.id.clone())
            {
                return Err(Error::DuplicateSlot(declared.id.clone()));
            }
            let parent_budget = match &declared.parent_slot {
                Some(parent_id) => {
                    if parent_id == &declared.id {
                        return Err(Error::InvalidManifest(format!(
                            "declared slot '{}' cannot be its own parent slot",
                            declared.id
                        )));
                    }
                    let Some(parent) = slot_infos.get(parent_id) else {
                        return Err(Error::MissingTarget(parent_id.clone()));
                    };
                    for grant in declared.grants.grants() {
                        if !parent.grants.contains(grant) {
                            return Err(Error::InvalidManifest(format!(
                                "declared slot '{}' requests effect '{}' with constraint {} \
                                 which is not granted to parent slot '{}' \
                                 (capability escalation, exact-match required)",
                                declared.id,
                                grant.effect,
                                serde_json::to_string(&grant.constraint).unwrap_or_default(),
                                parent_id
                            )));
                        }
                    }
                    parent.budget_ceiling
                }
                None => {
                    if !declared.grants.is_empty() {
                        return Err(Error::InvalidManifest(format!(
                            "declared slot '{}' declares grants but parent_slot is None: \
                             a sub-slot with grants must attenuate from a parent slot",
                            declared.id
                        )));
                    }
                    declared.budget
                }
            };
            if let Some(parent_id) = &declared.parent_slot {
                if declared.budget > parent_budget {
                    return Err(Error::InvalidManifest(format!(
                        "declared slot '{}' budget {} exceeds parent slot '{}' budget ceiling {}",
                        declared.id, declared.budget, parent_id, parent_budget
                    )));
                }
            }
            let Some(module) = overlay.modules.iter().find(|m| m.id == declared.id) else {
                return Err(Error::MissingReplacementModule {
                    overlay: overlay.manifest.name.clone(),
                    slot: declared.id.clone(),
                });
            };
            let grants: Vec<CapabilityGrant> = declared.grants.grants().to_vec();
            slot_infos.insert(
                declared.id.clone(),
                SlotInfo {
                    contract_version: declared.contract_version.clone(),
                    id: declared.id.clone(),
                    input_schema: declared.input_schema.clone(),
                    output_schema: declared.output_schema.clone(),
                    grants: grants.clone(),
                    budget_ceiling: declared.budget,
                    parent_slot: declared.parent_slot.clone(),
                    declared_by: Some(overlay.manifest.name.clone()),
                },
            );
            slot_chains.insert(
                declared.id.clone(),
                vec![SlotLayer {
                    slot: declared.id.clone(),
                    kind: LayerKind::Declared,
                    overlay: Some(overlay.manifest.name.clone()),
                    version: Some(overlay.manifest.version.clone()),
                    module: module.clone(),
                    grants,
                    budget: declared.budget,
                }],
            );
        }

        // Effective grants for this layer: slot grants the overlay also
        // declared, by exact (effect, constraint) equality (2.2). Every
        // layer records its own — an extends layer never inherits the
        // previous layer's grants, nor vice versa.
        let effective_grants: Vec<CapabilityGrant> = target_info
            .grants
            .iter()
            .filter(|grant| overlay.manifest.required_capabilities.contains(grant))
            .cloned()
            .collect();
        let effective_budget = target_info.budget_ceiling.min(
            overlay
                .manifest
                .budget
                .unwrap_or(target_info.budget_ceiling),
        );
        let kind = match &target {
            OverlayTarget::Replaces(_) => LayerKind::Replaces,
            OverlayTarget::Extends(_) => LayerKind::Extends,
        };
        for module in &overlay.modules {
            if module.id == slot_id {
                slot_chains
                    .get_mut(&slot_id)
                    .expect("chain exists for every slot")
                    .push(SlotLayer {
                        slot: slot_id.clone(),
                        kind,
                        overlay: Some(overlay.manifest.name.clone()),
                        version: Some(overlay.manifest.version.clone()),
                        module: module.clone(),
                        grants: effective_grants.clone(),
                        budget: effective_budget,
                    });
            } else if declared_ids_this.contains(&module.id) {
                // Initial module of a sub-slot declared by this same
                // overlay: already registered as its `Declared` layer
                // above, not a helper of the targeted slot.
                continue;
            } else {
                helpers.push(HelperLayer {
                    overlay: overlay.manifest.name.clone(),
                    version: overlay.manifest.version.clone(),
                    target_slot: slot_id.clone(),
                    module: module.clone(),
                    grants: effective_grants.clone(),
                    budget: effective_budget,
                });
            }
        }
        layers.push(StackLayer {
            overlay: overlay.manifest.name.clone(),
            target,
        });
    }

    // Flat guest-id view (compatibility): head layer per slot, then
    // helpers in activation order (last-shipped wins), mirroring the
    // v0.0.1 insertion order.
    let mut modules: BTreeMap<ModuleId, Module> = BTreeMap::new();
    let mut layer_grants: BTreeMap<ModuleId, Vec<CapabilityGrant>> = BTreeMap::new();
    let mut layer_budgets: BTreeMap<ModuleId, usize> = BTreeMap::new();
    for (slot_id, chain) in &slot_chains {
        let head = chain.last().expect("every chain has a base layer");
        modules.insert(slot_id.clone(), head.module.clone());
        layer_grants.insert(slot_id.clone(), head.grants.clone());
        layer_budgets.insert(slot_id.clone(), head.budget);
    }
    for helper in &helpers {
        modules.insert(helper.module.id.clone(), helper.module.clone());
        layer_grants.insert(helper.module.id.clone(), helper.grants.clone());
        layer_budgets.insert(helper.module.id.clone(), helper.budget);
    }

    Ok(ModuleStack {
        modules,
        layers,
        layer_grants,
        layer_budgets,
        slot_chains,
        slot_infos,
        helpers,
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

    fn extending_overlay(name: &str, target: &str, source: &str) -> Overlay {
        let manifest =
            OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
                .extends(ModuleId::new(target).unwrap())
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
        assert_eq!(
            stack.layers()[0].target,
            OverlayTarget::Replaces(format.clone())
        );
        assert_eq!(stack.layers()[0].replaces(), Some(&format));
        let chain = stack.slot_chain(&format).unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].kind, LayerKind::Base);
        assert_eq!(chain[1].kind, LayerKind::Replaces);
        assert_eq!(chain[1].module.source, "overlay:format");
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
    fn compose_extends_builds_per_slot_chain() {
        let base = base();
        let a = extending_overlay("format/a", "format", "a:format");
        let b = extending_overlay("format/b", "format", "b:format");
        let stack = compose(&base, &[a, b]).unwrap();
        let format = ModuleId::new("format").unwrap();
        // Flat view serves the head layer.
        assert_eq!(stack.module(&format).unwrap().source, "b:format");
        assert_eq!(stack.layers().len(), 2);
        assert_eq!(
            stack.layers()[0].target,
            OverlayTarget::Extends(format.clone())
        );
        assert_eq!(stack.layers()[0].extends(), Some(&format));
        // Chain is base → A → B in activation order, each layer unique.
        let chain = stack.slot_chain(&format).unwrap();
        let kinds: Vec<LayerKind> = chain.iter().map(|layer| layer.kind).collect();
        assert_eq!(
            kinds,
            vec![LayerKind::Base, LayerKind::Extends, LayerKind::Extends]
        );
        let sources: Vec<&str> = chain
            .iter()
            .map(|layer| layer.module.source.as_str())
            .collect();
        assert_eq!(sources, vec!["base:format", "a:format", "b:format"]);
        let vm_names: Vec<String> = chain.iter().map(SlotLayer::vm_name).collect();
        assert_eq!(vm_names[0], "clay:base/format");
        assert_eq!(vm_names[1], "clay:layer/format/a@0.1.0/format");
        assert_eq!(vm_names[2], "clay:layer/format/b@0.1.0/format");
        assert_eq!(
            stack.vm_name_for_entry(&format).unwrap(),
            "clay:layer/format/b@0.1.0/format"
        );
    }

    #[test]
    fn compose_replaces_then_extends_chain() {
        let base = base();
        let r = replacing_overlay("format/r", "format", "r:format");
        let a = extending_overlay("format/a", "format", "a:format");
        let stack = compose(&base, &[r, a]).unwrap();
        let format = ModuleId::new("format").unwrap();
        let chain = stack.slot_chain(&format).unwrap();
        let kinds: Vec<LayerKind> = chain.iter().map(|layer| layer.kind).collect();
        assert_eq!(
            kinds,
            vec![LayerKind::Base, LayerKind::Replaces, LayerKind::Extends]
        );
    }

    #[test]
    fn compose_rejects_replace_after_extends() {
        let base = base();
        let a = extending_overlay("format/a", "format", "a:format");
        let r = replacing_overlay("format/r", "format", "r:format");
        assert!(matches!(
            compose(&base, &[a, r]),
            Err(Error::ReplaceAfterExtends(_))
        ));
    }

    #[test]
    fn compose_rejects_clay_prev_in_base_and_replaces() {
        // Base module importing clay:prev.
        let bad_base = Base::new(vec![slot(
            "format",
            "import prev from \"clay:prev\"; export default prev;",
        )])
        .unwrap();
        assert!(matches!(
            compose(&bad_base, &[]),
            Err(Error::InvalidPrevImport { .. })
        ));

        // Replaces overlay importing clay:prev.
        let base = base();
        let r = replacing_overlay(
            "format/r",
            "format",
            "import prev from \"clay:prev\"; export default prev;",
        );
        assert!(matches!(
            compose(&base, &[r]),
            Err(Error::InvalidPrevImport { .. })
        ));

        // Extends slot module importing clay:prev is the legal shape.
        let a = extending_overlay(
            "format/a",
            "format",
            "import prev from \"clay:prev\"; export default async function main(i, e) { return prev(i); }",
        );
        assert!(compose(&base, &[a]).is_ok());

        // Extends helper importing clay:prev is rejected.
        let manifest = OverlayManifest::builder(
            OverlayName::new("format/bad-helper").unwrap(),
            Version::new(0, 1, 0),
        )
        .extends(ModuleId::new("format").unwrap())
        .build()
        .unwrap();
        let overlay = Overlay::new(
            manifest,
            vec![
                Module::js(ModuleId::new("format").unwrap(), "a:format"),
                Module::js(
                    ModuleId::new("helper").unwrap(),
                    "import prev from 'clay:prev'; export const x = prev;",
                ),
            ],
        );
        assert!(matches!(
            compose(&base, &[overlay]),
            Err(Error::InvalidPrevImport { .. })
        ));
    }

    #[test]
    fn compose_records_per_layer_grants_for_extends_chain() {
        // Slot grants a + b; A declares b only, B declares nothing.
        let format = ModuleId::new("format").unwrap();
        let grant_a = CapabilityGrant::new(EffectName::new("a").unwrap(), json!(null));
        let grant_b = CapabilityGrant::new(EffectName::new("b").unwrap(), json!(null));
        let base_slot = Slot::new(
            format.clone(),
            Module::js(format.clone(), "base:format"),
            json!({"type": "object"}),
            json!({"type": "object"}),
            vec![grant_a.clone(), grant_b.clone()],
            10,
        )
        .unwrap();
        let base = Base::new(vec![base_slot]).unwrap();

        let layer_grants = |overlay: Overlay| -> Vec<Vec<CapabilityGrant>> {
            let stack = compose(&base, &[overlay]).unwrap();
            stack
                .slot_chain(&format)
                .unwrap()
                .iter()
                .map(|layer| layer.grants.clone())
                .collect()
        };
        let manifest_a =
            OverlayManifest::builder(OverlayName::new("format/a").unwrap(), Version::new(0, 1, 0))
                .extends(format.clone())
                .capability(grant_b.clone())
                .build()
                .unwrap();
        let a = Overlay::new(manifest_a, vec![Module::js(format.clone(), "a:format")]);
        // Base keeps both grants; A keeps only b (never inherits a later).
        assert_eq!(
            layer_grants(a),
            vec![
                vec![grant_a.clone(), grant_b.clone()],
                vec![grant_b.clone()]
            ]
        );

        let manifest_b =
            OverlayManifest::builder(OverlayName::new("format/b").unwrap(), Version::new(0, 1, 0))
                .extends(format.clone())
                .build()
                .unwrap();
        let b = Overlay::new(manifest_b, vec![Module::js(format.clone(), "b:format")]);
        let stack = compose(&base, &[b]).unwrap();
        let chain = stack.slot_chain(&format).unwrap();
        // B (head) declares nothing; base below it keeps its grants.
        assert!(chain[1].grants.is_empty());
        assert_eq!(chain[0].grants, vec![grant_a, grant_b]);
        assert!(stack.layer_grants(&format).unwrap().is_empty());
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
    fn named_base_carries_identity_without_changing_digest() {
        let unnamed = base();
        assert_eq!(unnamed.name(), None);
        assert_eq!(unnamed.version(), None);

        let named = Base::new_named(
            "test/base",
            Version::new(1, 2, 3),
            unnamed.slots().values().cloned().collect(),
        )
        .unwrap();
        assert_eq!(named.name(), Some("test/base"));
        assert_eq!(named.version(), Some(&Version::new(1, 2, 3)));
        // Identity is inspection metadata only: same slots, same digest.
        assert_eq!(named.digest(), unnamed.digest());

        assert!(matches!(
            Base::new_named("", Version::new(0, 1, 0), vec![]),
            Err(Error::InvalidManifest(_))
        ));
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
