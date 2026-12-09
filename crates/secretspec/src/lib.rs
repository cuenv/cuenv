//! SecretSpec-backed secret resolvers.
//!
//! cuenv keeps its own secret machinery: the [`SecretResolver`] contract,
//! batch resolution, redaction, cache-key fingerprints, resolver policies and
//! withheld environment. What moved to [SecretSpec](https://secretspec.dev) is
//! the part that talks to a secret store. Each resolver here translates a
//! cuenv secret reference (`#OnePasswordRef`, `#InfisicalSecret`,
//! `#AwsSecret`, `#GcpSecret`) into a SecretSpec provider URI plus the
//! provider's native coordinates, and reads it through SecretSpec's
//! `Provider` trait.
//!
//! SecretSpec providers run inside the cuenv process and read the host
//! environment themselves. A resolver therefore refuses to run when the
//! caller withholds a variable that provider would read (see
//! [`withheld`]), instead of silently using the host's value.
//!
//! [`SecretResolver`]: cuenv_secrets::SecretResolver

mod backend;
mod withheld;

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "gcp")]
pub mod gcp;
#[cfg(feature = "infisical")]
pub mod infisical;
#[cfg(feature = "onepassword")]
pub mod onepassword;

#[cfg(feature = "aws")]
pub use aws::{AwsSecretConfig, AwsSecretsManagerResolver};
#[cfg(feature = "gcp")]
pub use gcp::{GcpSecretConfig, GcpSecretManagerResolver};
#[cfg(feature = "infisical")]
pub use infisical::{
    InfisicalAuthConfigError, InfisicalAuthMethod, InfisicalConfig, InfisicalResolver,
};
#[cfg(feature = "onepassword")]
pub use onepassword::{OnePasswordConfig, OnePasswordResolver};
