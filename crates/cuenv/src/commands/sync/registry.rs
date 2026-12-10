//! Sync provider registry for managing and executing sync providers.

use super::provider::{SyncProvider, SyncRequest, SyncResult};
use cuenv_core::Result;

/// The provider whose generated files every other provider evaluates.
const INFRASTRUCTURE_PROVIDER: &str = "infrastructure";

/// Whether an evaluation error is CUE failing to find the generated package of
/// an infrastructure provider. Only used to fold such errors under the
/// infrastructure failure that explains them: the error is still shown in full
/// whenever infrastructure did not fail, and anything else always is.
fn is_missing_generated_import(message: &str) -> bool {
    message.contains("cannot find package \"registry.")
}

/// Registry of sync providers.
///
/// Providers are registered at startup and can be queried by name or
/// executed collectively.
pub struct SyncRegistry {
    providers: Vec<Box<dyn SyncProvider>>,
}

impl Default for SyncRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncRegistry {
    /// Create an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    /// Register a sync provider.
    pub fn register<P: SyncProvider + 'static>(&mut self, provider: P) {
        self.providers.push(Box::new(provider));
    }

    /// Get a provider by name.
    #[must_use]
    fn get(&self, name: &str) -> Option<&dyn SyncProvider> {
        self.providers
            .iter()
            .find(|p| p.name() == name)
            .map(AsRef::as_ref)
    }

    fn names(&self) -> Vec<&'static str> {
        self.providers.iter().map(|p| p.name()).collect()
    }

    pub async fn sync_selected(
        &self,
        provider_names: &[&str],
        request: SyncRequest<'_>,
    ) -> Result<String> {
        let mut outputs = Vec::new();
        let mut failures: Vec<(Vec<&str>, String)> = Vec::new();
        // Providers that could not evaluate the module because the generated
        // infrastructure provider types, whose failure is reported, are
        // missing: their errors repeat that cause.
        let mut cascaded: Vec<&str> = Vec::new();
        let mut infrastructure_failed = false;
        let mut had_error = false;

        for name in provider_names {
            let result = self.sync_provider(name, request).await;
            match result {
                Ok(r) => {
                    if !r.output.is_empty() {
                        outputs.push(format!("[{name}]\n{}", r.output));
                    }
                    had_error |= r.had_error;
                }
                Err(e) => {
                    let message = e.to_string();
                    if infrastructure_failed && is_missing_generated_import(&message) {
                        cascaded.push(name);
                        had_error = true;
                        continue;
                    }
                    infrastructure_failed |= *name == INFRASTRUCTURE_PROVIDER;
                    // Providers that all fail on the same module report the
                    // same error: say it once, naming each of them.
                    match failures.iter_mut().find(|(_, seen)| *seen == message) {
                        Some((names, _)) => names.push(name),
                        None => failures.push((vec![name], message)),
                    }
                    had_error = true;
                }
            }
        }
        outputs.extend(
            failures
                .iter()
                .map(|(names, message)| format!("[{}] Error: {message}", names.join(", "))),
        );
        if !cascaded.is_empty() {
            outputs.push(format!(
                "[{}] Error: the module could not be evaluated because the generated \
                 infrastructure provider types are missing; see the [{INFRASTRUCTURE_PROVIDER}] \
                 error above",
                cascaded.join(", ")
            ));
        }

        let combined = outputs.join("\n\n");

        if had_error {
            Err(cuenv_core::Error::configuration(combined))
        } else if combined.is_empty() {
            Ok("No sync operations performed.".to_string())
        } else {
            Ok(combined)
        }
    }

    /// Sync a specific provider by name.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider is not found or fails to sync.
    pub async fn sync_provider(&self, name: &str, request: SyncRequest<'_>) -> Result<SyncResult> {
        let provider = self.get(name).ok_or_else(|| {
            cuenv_core::Error::configuration(format!(
                "Unknown sync provider: '{}'. Available: {}",
                name,
                self.names().join(", ")
            ))
        })?;

        provider.sync(request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::CommandExecutor;
    use crate::commands::sync::provider::{SyncOptions, SyncScope};
    use async_trait::async_trait;
    use std::path::Path;

    struct TestProvider {
        name: &'static str,
        result: Result<SyncResult>,
    }

    #[async_trait]
    impl SyncProvider for TestProvider {
        fn name(&self) -> &'static str {
            self.name
        }

        async fn sync(&self, _request: SyncRequest<'_>) -> Result<SyncResult> {
            match &self.result {
                Ok(result) => Ok(result.clone()),
                Err(error) => Err(cuenv_core::Error::configuration(error.to_string())),
            }
        }
    }

    fn executor() -> CommandExecutor {
        CommandExecutor::new("cuenv".to_string())
    }

    #[tokio::test]
    async fn dispatches_selected_providers_in_requested_order() {
        let mut registry = SyncRegistry::new();
        registry.register(TestProvider {
            name: "first",
            result: Ok(SyncResult::success("one")),
        });
        registry.register(TestProvider {
            name: "second",
            result: Ok(SyncResult::success("two")),
        });
        let executor = executor();
        let options = SyncOptions::default();
        let request = SyncRequest {
            path: Path::new("."),
            package: "cuenv",
            options: &options,
            scope: SyncScope::Path,
            executor: &executor,
        };

        let output = registry
            .sync_selected(&["second", "first"], request)
            .await
            .expect("selected providers should succeed");

        assert_eq!(output, "[second]\ntwo\n\n[first]\none");
    }

    #[tokio::test]
    async fn reports_an_error_shared_by_providers_once() {
        let mut registry = SyncRegistry::new();
        for name in ["first", "second", "third"] {
            registry.register(TestProvider {
                name,
                result: Err(cuenv_core::Error::configuration("module fails")),
            });
        }
        let executor = executor();
        let options = SyncOptions::default();
        let request = SyncRequest {
            path: Path::new("."),
            package: "cuenv",
            options: &options,
            scope: SyncScope::Workspace,
            executor: &executor,
        };

        let error = registry
            .sync_selected(&["first", "second", "third"], request)
            .await
            .expect_err("shared failure should fail the request");

        assert_eq!(
            error.to_string().matches("module fails").count(),
            1,
            "{error}"
        );
        assert!(error.to_string().contains("[first, second, third] Error:"));
    }

    /// One infrastructure provider that cannot be generated leaves its imports
    /// missing, and every provider that evaluates the module then fails on
    /// them. The root cause is said once; unrelated failures still show.
    #[tokio::test]
    async fn folds_missing_import_failures_under_the_infrastructure_failure() {
        let missing =
            "import failed: cannot find package \"registry.terraform.io/acme/cloud/resources/vm\"";
        let mut registry = SyncRegistry::new();
        for (name, error) in [
            (
                "infrastructure",
                "registry.terraform.io/acme/cloud 1.0.0 is not published for plan9_amd64",
            ),
            ("vcs", missing),
            ("lock", missing),
            ("codegen", "codegen exploded"),
        ] {
            registry.register(TestProvider {
                name,
                result: Err(cuenv_core::Error::configuration(error)),
            });
        }
        let executor = executor();
        let options = SyncOptions::default();
        let request = SyncRequest {
            path: Path::new("."),
            package: "cuenv",
            options: &options,
            scope: SyncScope::Workspace,
            executor: &executor,
        };

        let error = registry
            .sync_selected(&["infrastructure", "vcs", "lock", "codegen"], request)
            .await
            .expect_err("failures fail the request")
            .to_string();

        assert_eq!(error.matches("is not published for").count(), 1, "{error}");
        assert_eq!(error.matches("cannot find package").count(), 0, "{error}");
        assert!(
            error.contains("[vcs, lock] Error: the module could not be evaluated"),
            "{error}"
        );
        assert!(
            error.contains("[codegen] Error:") && error.contains("codegen exploded"),
            "{error}"
        );
    }

    /// Without an infrastructure failure the same error is the user's to see.
    #[tokio::test]
    async fn shows_missing_import_failures_when_infrastructure_did_not_fail() {
        let mut registry = SyncRegistry::new();
        registry.register(TestProvider {
            name: "vcs",
            result: Err(cuenv_core::Error::configuration(
                "import failed: cannot find package \"registry.terraform.io/acme/cloud/resources/vm\"",
            )),
        });
        let executor = executor();
        let options = SyncOptions::default();
        let request = SyncRequest {
            path: Path::new("."),
            package: "cuenv",
            options: &options,
            scope: SyncScope::Workspace,
            executor: &executor,
        };

        let error = registry
            .sync_selected(&["vcs"], request)
            .await
            .expect_err("the failure is reported")
            .to_string();

        assert!(error.contains("cannot find package"), "{error}");
    }

    #[tokio::test]
    async fn aggregates_provider_errors_with_provider_names() {
        let mut registry = SyncRegistry::new();
        registry.register(TestProvider {
            name: "ok",
            result: Ok(SyncResult::success("done")),
        });
        registry.register(TestProvider {
            name: "broken",
            result: Err(cuenv_core::Error::configuration("boom")),
        });
        let executor = executor();
        let options = SyncOptions::default();
        let request = SyncRequest {
            path: Path::new("."),
            package: "cuenv",
            options: &options,
            scope: SyncScope::Workspace,
            executor: &executor,
        };

        let error = registry
            .sync_selected(&["ok", "broken", "missing"], request)
            .await
            .expect_err("provider errors should fail the combined request");
        let message = error.to_string();

        assert!(message.contains("[ok]\ndone"));
        assert!(message.contains("[broken] Error:"));
        assert!(message.contains("boom"));
        assert!(message.contains("[missing] Error:"));
        assert!(message.contains("Unknown sync provider"));
    }
}
