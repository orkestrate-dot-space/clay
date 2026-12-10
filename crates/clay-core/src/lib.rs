//! `clay-core`: the Rust substrate for isolates, overlay composition,
//! admission, and effect injection.
//!
//! Phase 0 provides the substrate vocabulary with no engine dependency:
//! validated identifiers and one grouped [`Error`] ([`ids`], [`error`]),
//! capabilities and the budget-checked [`EffectTable`] ([`capability`]),
//! overlay manifests and pure `compose` ([`manifest`]), admission types
//! including the unforgeable [`AdmittedOverlay`] ([`admission`]), the
//! [`Isolate`]/[`Generation`] backend traits ([`isolate`]), and a
//! test-only [`MockIsolate`] behind the `testing` feature.
//!
//! Phase 2 adds the admission pipeline ([`admit`]: schema, capability,
//! budget, declared tests) and the [`Runtime`] facade
//! (`submit`/`activate`/`drop`/`invoke`).

pub mod admission;
pub mod capability;
pub mod error;
pub mod ids;
pub mod isolate;
pub mod manifest;
#[cfg(any(feature = "testing", test))]
pub mod mock;
pub mod runtime;
mod schema;

pub use admission::{
    admit, AdmissionOutcome, AdmissionReport, AdmittedOverlay, CheckKind, CheckOutcome, CheckResult,
};
pub use capability::{
    CallLogEntry, CapabilityGrant, CapabilitySet, EffectHandler, EffectSpec, EffectTable,
    RollbackClass,
};
pub use error::{Error, Result};
pub use ids::{BaseDigest, CapabilityId, EffectName, GenerationId, ModuleId, OverlayName, Version};
pub use isolate::{Generation, Isolate, ResourceLimits};
pub use manifest::{
    compose, Base, Language, Module, ModuleStack, Overlay, OverlayManifest, OverlayManifestBuilder,
    Slot, StackLayer,
};
#[cfg(any(feature = "testing", test))]
pub use mock::MockIsolate;
pub use runtime::Runtime;
