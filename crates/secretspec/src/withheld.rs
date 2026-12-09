//! Withheld host environment.
//!
//! A cuenv caller can reserve host variable names (a task that defines its own
//! `INFISICAL_TOKEN`, say) so a resolver never reads the host's value of that
//! name. The previous resolvers honoured that by removing the names from the
//! child processes they spawned or by never reading them. SecretSpec providers
//! run in this process and read the environment themselves, so a name they
//! would read cannot be hidden from them. Rather than resolve with a credential
//! the caller reserved, the resolver stops.

use cuenv_secrets::{ResolveSecret, SecretError, is_withheld_env};

/// Fail when the caller reserves a variable of `families` that is set in the
/// host environment.
///
/// `families` are variable name prefixes the provider reads (`OP_`, `AWS_`).
pub fn reject_withheld(
    request: ResolveSecret<'_>,
    provider: &str,
    families: &[&str],
) -> Result<(), SecretError> {
    reject_withheld_in(request, provider, families, |name| {
        std::env::var_os(name).is_some()
    })
}

fn reject_withheld_in(
    request: ResolveSecret<'_>,
    provider: &str,
    families: &[&str],
    is_set: impl Fn(&str) -> bool,
) -> Result<(), SecretError> {
    let reserved = request
        .withheld_env
        .iter()
        .find(|name| is_covered(request.withheld_env, name, families) && is_set(name));
    match reserved {
        None => Ok(()),
        Some(name) => Err(SecretError::resolution_failed(
            request.name,
            format!(
                "the {provider} resolver reads {name} from the host environment inside the cuenv \
                 process, but this task reserves {name}; cuenv will not resolve this secret with \
                 the host's value. Unset {name} in the host environment or stop reserving it"
            ),
        )),
    }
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

    fn run(withheld: &[&str], set: &[&str]) -> Result<(), SecretError> {
        let spec = SecretSpec::new("ref");
        let withheld: BTreeSet<String> = withheld.iter().map(|n| (*n).to_string()).collect();
        reject_withheld_in(
            ResolveSecret {
                name: "DB",
                spec: &spec,
                withheld_env: &withheld,
            },
            "Infisical",
            &["INFISICAL_"],
            |name| set.contains(&name),
        )
    }

    #[test]
    fn nothing_withheld_resolves() {
        assert!(run(&[], &["INFISICAL_TOKEN"]).is_ok());
    }

    #[test]
    fn withheld_name_the_host_does_not_set_resolves() {
        assert!(run(&["INFISICAL_TOKEN"], &[]).is_ok());
    }

    #[test]
    fn withheld_name_of_another_provider_resolves() {
        assert!(run(&["AWS_PROFILE"], &["AWS_PROFILE"]).is_ok());
    }

    #[test]
    fn withheld_credential_set_in_the_host_stops_resolution() {
        let error = run(&["INFISICAL_TOKEN"], &["INFISICAL_TOKEN"]).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("INFISICAL_TOKEN"), "{message}");
        assert!(message.contains("DB"), "{message}");
    }
}
