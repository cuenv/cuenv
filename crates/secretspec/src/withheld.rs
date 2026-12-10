//! Withheld host environment.
//!
//! A cuenv caller can reserve host variable names (a task that defines its own
//! `INFISICAL_TOKEN`, say) so a resolver never reads the host's value of that
//! name. SecretSpec providers run in this process and read the environment
//! themselves, so a name they would read cannot be hidden from them. When the
//! caller reserves such a name and the host sets it, the resolver does not use
//! SecretSpec: it hands the read to the native resolver, which removes the
//! reserved names from what it reads or spawns.

use cuenv_secrets::{ResolveSecret, is_withheld_env};

/// Whether the caller reserves a variable of `families` that is set in the
/// host environment.
///
/// `families` are variable name prefixes the provider reads (`OP_`, `AWS_`).
pub fn conflicts(request: ResolveSecret<'_>, families: &[&str]) -> bool {
    conflicts_in(request, families, |name| std::env::var_os(name).is_some())
}

fn conflicts_in(
    request: ResolveSecret<'_>,
    families: &[&str],
    is_set: impl Fn(&str) -> bool,
) -> bool {
    request
        .withheld_env
        .iter()
        .any(|name| is_covered(request.withheld_env, name, families) && is_set(name))
}

fn is_covered(
    withheld: &std::collections::BTreeSet<String>,
    name: &str,
    families: &[&str],
) -> bool {
    is_withheld_env(withheld, name)
        && families.iter().any(|family| {
            name.get(..family.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(family))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_secrets::SecretSpec;
    use std::collections::BTreeSet;

    fn run(withheld: &[&str], set: &[&str]) -> bool {
        let spec = SecretSpec::new("ref");
        let withheld: BTreeSet<String> = withheld.iter().map(|n| (*n).to_string()).collect();
        conflicts_in(
            ResolveSecret {
                name: "DB",
                spec: &spec,
                withheld_env: &withheld,
            },
            &["INFISICAL_"],
            |name| set.contains(&name),
        )
    }

    #[test]
    fn nothing_withheld_is_no_conflict() {
        assert!(!run(&[], &["INFISICAL_TOKEN"]));
    }

    #[test]
    fn withheld_name_the_host_does_not_set_is_no_conflict() {
        assert!(!run(&["INFISICAL_TOKEN"], &[]));
    }

    #[test]
    fn withheld_name_of_another_provider_is_no_conflict() {
        assert!(!run(&["AWS_PROFILE"], &["AWS_PROFILE"]));
    }

    #[test]
    fn withheld_credential_set_in_the_host_is_a_conflict() {
        assert!(run(&["INFISICAL_TOKEN"], &["INFISICAL_TOKEN"]));
    }
}
