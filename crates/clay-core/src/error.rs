//! The single `clay_core::Error` type, grouped by area.

use crate::ids::{BaseDigest, CapabilityId, EffectName, ModuleId, OverlayName};

/// Convenience result type for clay-core.
pub type Result<T> = std::result::Result<T, Error>;

/// Every error returned by clay-core, grouped by area.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    // -- Admission ----------------------------------------------------------
    /// An overlay was rejected by the admission pipeline.
    #[error("admission rejected: {0}")]
    AdmissionRejected(String),

    // -- Capability ---------------------------------------------------------
    /// Caller does not hold the capability an effect requires, or holds
    /// no grant for the effect.
    #[error("capability denied: effect '{effect}' requires capability '{required}'")]
    CapabilityDenied {
        effect: EffectName,
        required: CapabilityId,
    },
    /// Presented constraint does not exactly match the caller's grant.
    #[error("constraint mismatch for effect '{effect}'")]
    ConstraintMismatch { effect: EffectName },
    /// Effect was never registered with the table.
    #[error("unknown effect '{0}'")]
    UnknownEffect(EffectName),
    /// Effect registered twice.
    #[error("duplicate effect registration '{0}'")]
    DuplicateEffect(EffectName),

    // -- Budget -------------------------------------------------------------
    /// Per-run effect-call budget exhausted.
    #[error("effect call budget exhausted (limit {limit})")]
    BudgetExhausted { limit: usize },

    // -- Schema -------------------------------------------------------------
    /// A schema is malformed or does not match where an exact match is required.
    #[error("schema error: {0}")]
    Schema(String),

    // -- Isolate ------------------------------------------------------------
    /// Loading a generation failed; no handle was produced.
    #[error("load failed: {0}")]
    LoadFailed(String),
    /// A generation call failed.
    #[error("invoke failed: {0}")]
    InvokeFailed(String),
    /// Module id not present in the loaded stack.
    #[error("module not found '{0}'")]
    ModuleNotFound(ModuleId),

    // -- Composition --------------------------------------------------------
    /// Overlay admitted against a different base digest.
    #[error("stale admission: admitted against base {admitted}, current base {current}")]
    StaleAdmission {
        admitted: BaseDigest,
        current: BaseDigest,
    },
    /// Two overlays share a name.
    #[error("duplicate overlay name '{0}'")]
    DuplicateOverlayName(OverlayName),
    /// Overlay targets a slot the base does not have.
    #[error("missing target slot '{0}'")]
    MissingTarget(ModuleId),
    /// Two overlays replace the same slot.
    #[error("replace collision on slot '{0}'")]
    ReplaceCollision(ModuleId),
    /// A `replaces` overlay was activated after an `extends` overlay on
    /// the same slot (chains are base → optional replaces → extends…).
    #[error("replace after extends on slot '{0}'")]
    ReplaceAfterExtends(ModuleId),
    /// A module that is not an extends layer's slot module imports
    /// `clay:prev` (base and replaces modules never may).
    #[error(
        "invalid 'clay:prev' import in module '{module}': only an extends layer's slot module may import 'clay:prev'"
    )]
    InvalidPrevImport { module: ModuleId },
    /// Manifest (or base slot definition) is structurally invalid.
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    /// Base defines a slot twice.
    #[error("duplicate slot '{0}'")]
    DuplicateSlot(ModuleId),
    /// Two modules share an id.
    #[error("duplicate module id '{0}'")]
    DuplicateModuleId(ModuleId),
    /// Overlay targets a slot but ships no module for it.
    #[error("overlay '{overlay}' provides no module for targeted slot '{slot}'")]
    MissingReplacementModule {
        overlay: OverlayName,
        slot: ModuleId,
    },
    /// `Runtime::drop` named an overlay that is not active.
    #[error("overlay '{0}' is not active")]
    OverlayNotActive(OverlayName),

    // -- Identifiers --------------------------------------------------------
    /// Identifier failed validation.
    #[error("invalid {kind} '{value}': {reason}")]
    InvalidIdentifier {
        kind: &'static str,
        value: String,
        reason: String,
    },
    /// Version string is not valid semver.
    #[error("invalid version '{value}': {reason}")]
    InvalidVersion { value: String, reason: String },
}
