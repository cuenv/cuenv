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
//! environment themselves, and they do not express every setting cuenv
//! supports (a pinned AWS version, a GCP `apiUrl`, a 1Password attribute
//! reference, an Infisical personal secret). Whenever a read needs one of
//! those, or the caller withholds a variable the provider would read (see
//! [`withheld`]), the resolver hands that read to cuenv's native resolver, so
//! no setting stops working and no withheld credential is used.
//!
//! [`SecretResolver`]: cuenv_secrets::SecretResolver

mod backend;
#[cfg(feature = "onepassword")]
mod onepassword_cli;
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
