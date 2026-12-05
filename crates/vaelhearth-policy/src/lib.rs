//! Trust, capability enforcement, and secret redaction policies for Vaelhearth.

#![forbid(unsafe_code)]

pub mod capability;
pub mod redaction;
pub mod trust;

pub use capability::{Capability, CapabilityPolicy};
pub use redaction::{REDACTED_PLACEHOLDER, SecretRedactor, should_redact_key};
pub use trust::{ProjectTrust, TrustStatusReport, TrustStore, default_state_home};
