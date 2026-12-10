//! Validated identifier types.
//!
//! Invariant I4: overlays are named, versioned layers. Names, module ids,
//! effect names, and capability ids are validated at construction so an
//! invalid identifier can never enter the substrate.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{Error, Result};

fn invalid(kind: &'static str, value: &str, reason: impl Into<String>) -> Error {
    Error::InvalidIdentifier {
        kind,
        value: value.to_string(),
        reason: reason.into(),
    }
}

/// Validate a `/`-separated path-like identifier (overlay names, module ids).
///
/// Rejects empty values, `@`, `:`, `\`, whitespace/control characters,
/// leading/trailing `/`, empty segments, and `.` / `..` segments. Each
/// segment may contain only ASCII letters, digits, `-`, `_`, and `.`.
fn validate_path_like(kind: &'static str, value: &str) -> Result<String> {
    if value.is_empty() {
        return Err(invalid(kind, value, "must not be empty"));
    }
    if value.contains('@') {
        return Err(invalid(kind, value, "must not contain '@'"));
    }
    if value.contains(':') {
        return Err(invalid(kind, value, "must not contain ':'"));
    }
    if value.contains('\\') {
        return Err(invalid(kind, value, "must not contain '\\'"));
    }
    if value.starts_with('/') || value.ends_with('/') {
        return Err(invalid(kind, value, "must not start or end with '/'"));
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid(
            kind,
            value,
            "must not contain whitespace or control characters",
        ));
    }
    for segment in value.split('/') {
        if segment.is_empty() {
            return Err(invalid(kind, value, "must not contain empty segments"));
        }
        if segment == "." || segment == ".." {
            return Err(invalid(
                kind,
                value,
                "must not contain '.' or '..' segments",
            ));
        }
        if !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(invalid(
                kind,
                value,
                "segments may contain only ASCII letters, digits, '-', '_' and '.'",
            ));
        }
    }
    Ok(value.to_string())
}

/// Validate a single-token identifier (effect and capability names).
fn validate_token(kind: &'static str, value: &str) -> Result<String> {
    if value.is_empty() {
        return Err(invalid(kind, value, "must not be empty"));
    }
    if value.contains('@')
        || value.contains(':')
        || value.contains('/')
        || value.contains('\\')
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid(
            kind,
            value,
            "must not contain '@', ':', '/', '\\', whitespace or control characters",
        ));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(invalid(
            kind,
            value,
            "may contain only ASCII letters, digits, '-', '_' and '.'",
        ));
    }
    Ok(value.to_string())
}

/// Macro generating the common string-id boilerplate (Display, FromStr,
/// serde via validated construction).
macro_rules! string_id {
    ($name:ident, $kind:literal, $validate:ident) => {
        impl $name {
            /// Validate and wrap `value`.
            pub fn new(value: impl AsRef<str>) -> Result<Self> {
                Ok(Self($validate($kind, value.as_ref())?))
            }

            /// The validated identifier as a string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = Error;

            fn from_str(s: &str) -> Result<Self> {
                Self::new(s)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                Self::new(value).map_err(serde::de::Error::custom)
            }
        }
    };
}

/// Path-like overlay name, e.g. `format/compact-json`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OverlayName(String);

string_id!(OverlayName, "overlay name", validate_path_like);

/// Module / slot identifier, e.g. `format`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleId(String);

string_id!(ModuleId, "module id", validate_path_like);

/// Effect primitive name, e.g. `exec`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EffectName(String);

string_id!(EffectName, "effect name", validate_token);

/// Capability identifier an effect requires, e.g. `exec-run`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CapabilityId(String);

string_id!(CapabilityId, "capability id", validate_token);

/// Semantic version of an overlay.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Version(semver::Version);

impl Version {
    /// Construct from numeric components.
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self(semver::Version::new(major, minor, patch))
    }

    /// Parse a semver string.
    pub fn parse(value: &str) -> Result<Self> {
        value
            .parse()
            .map(Self)
            .map_err(|e: semver::Error| Error::InvalidVersion {
                value: value.to_string(),
                reason: e.to_string(),
            })
    }

    pub fn major(&self) -> u64 {
        self.0.major
    }

    pub fn minor(&self) -> u64 {
        self.0.minor
    }

    pub fn patch(&self) -> u64 {
        self.0.patch
    }

    /// The underlying `semver::Version`.
    pub fn as_semver(&self) -> &semver::Version {
        &self.0
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for Version {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

/// SHA-256 hex digest (64 lowercase hex characters) of base content.
///
/// An [`crate::AdmittedOverlay`] is bound to the digest of the base it was
/// admitted against; activation against a different digest is rejected
/// with [`Error::StaleAdmission`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BaseDigest(String);

impl BaseDigest {
    /// Validate a 64-character hex digest; uppercase input is normalized
    /// to lowercase.
    pub fn from_hex(value: &str) -> Result<Self> {
        if value.len() != 64 || !value.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(invalid(
                "base digest",
                value,
                "must be a 64-character SHA-256 hex digest",
            ));
        }
        Ok(Self(value.to_ascii_lowercase()))
    }

    pub(crate) fn from_sha256(bytes: &[u8; 32]) -> Self {
        let mut hex = String::with_capacity(64);
        for byte in bytes {
            hex.push_str(&format!("{byte:02x}"));
        }
        Self(hex)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BaseDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for BaseDigest {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::from_hex(s)
    }
}

impl Serialize for BaseDigest {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for BaseDigest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::from_hex(&value).map_err(serde::de::Error::custom)
    }
}

/// Monotonic identifier of a loaded generation within an isolate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GenerationId(pub u64);

impl fmt::Display for GenerationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_name_accepts_valid_path_like_names() {
        for valid in [
            "format/compact-json",
            "observation/product-jsonld",
            "a",
            "x_y-1.2",
        ] {
            let name = OverlayName::new(valid).unwrap();
            assert_eq!(name.as_str(), valid);
            assert_eq!(name.to_string(), valid);
            assert_eq!(valid.parse::<OverlayName>().unwrap(), name);
        }
    }

    #[test]
    fn overlay_name_rejects_invalid_names() {
        for invalid in [
            "", "@scope/x", "a:b", "../x", "a/../b", "/a", "a/", "a//b", "a b", "a\\b", ".",
        ] {
            assert!(
                matches!(
                    OverlayName::new(invalid),
                    Err(Error::InvalidIdentifier { .. })
                ),
                "expected {invalid:?} to be rejected"
            );
        }
    }

    #[test]
    fn module_id_validation() {
        assert!(ModuleId::new("format").is_ok());
        assert!(ModuleId::new("observation/json-ld").is_ok());
        for invalid in ["", "@x", "a:b", "/a", "a//b"] {
            assert!(matches!(
                ModuleId::new(invalid),
                Err(Error::InvalidIdentifier { .. })
            ));
        }
    }

    #[test]
    fn effect_and_capability_name_validation() {
        assert!(EffectName::new("exec").is_ok());
        assert!(CapabilityId::new("exec-run").is_ok());
        for invalid in ["", "@x", "a:b", "a/b", "a b"] {
            assert!(EffectName::new(invalid).is_err(), "effect {invalid:?}");
            assert!(
                CapabilityId::new(invalid).is_err(),
                "capability {invalid:?}"
            );
        }
    }

    #[test]
    fn version_parsing() {
        let v = Version::parse("1.2.3-alpha.1+build").unwrap();
        assert_eq!(v.major(), 1);
        assert_eq!(v.minor(), 2);
        assert_eq!(v.patch(), 3);
        assert_eq!(v.to_string(), "1.2.3-alpha.1+build");
        assert_eq!(Version::new(0, 1, 0).to_string(), "0.1.0");
        for invalid in ["", "1.2", "v1.2.3", "01.2.3", "a.b.c"] {
            assert!(
                matches!(Version::parse(invalid), Err(Error::InvalidVersion { .. })),
                "expected {invalid:?} rejected"
            );
        }
    }

    #[test]
    fn base_digest_validation() {
        let lower = "a".repeat(64);
        let upper = "A".repeat(64);
        assert_eq!(
            BaseDigest::from_hex(&upper).unwrap().as_str(),
            lower.as_str()
        );
        for invalid in ["", "abc", &"g".repeat(64), &"a".repeat(63), &"a".repeat(65)] {
            assert!(BaseDigest::from_hex(invalid).is_err(), "digest {invalid:?}");
        }
    }

    #[test]
    fn generation_id_wraps_u64() {
        assert_eq!(GenerationId(7).0, 7);
        assert_eq!(GenerationId(7).to_string(), "7");
    }

    #[test]
    fn identifiers_round_trip_through_serde() {
        let name = OverlayName::new("format/compact-json").unwrap();
        let json = serde_json::to_string(&name).unwrap();
        assert_eq!(json, "\"format/compact-json\"");
        assert_eq!(serde_json::from_str::<OverlayName>(&json).unwrap(), name);
        assert!(serde_json::from_str::<OverlayName>("\"@bad\"").is_err());
        assert!(serde_json::from_str::<Version>("\"0.1\"").is_err());
        let version = Version::new(1, 2, 3);
        assert_eq!(
            serde_json::from_str::<Version>(&serde_json::to_string(&version).unwrap()).unwrap(),
            version
        );
    }
}
