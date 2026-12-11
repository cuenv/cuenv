//! Evaluation of the target project and the module-wide uniqueness check.
//!
//! State is keyed by the CUE module path and the project name, so two
//! projects with the same name anywhere in one module would share state and
//! delete each other's resources. Commands that change or plan changes check
//! every instance of every CUE package in the module first, and refuse to run
//! when any instance cannot be evaluated (it could hide a project with the
//! same name) or when the module-wide evaluation does not include the target
//! itself (the CUE loader skips some directories, and a project there would
//! escape the check). The state store records the last writer for
//! information only; there is no ownership fence (ADR-0012).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cuenv_core::ModuleEvaluation;
use cuenv_core::cue::{
    InstanceFailures, ModuleEvalOptions, PackageScope, SkippedDirectories, SkippedDirectory,
    SkippedReason,
};
use cuenv_core::error::{CueDiagnosticKind, CueFailure};

use cuenv_core::manifest::Project;
use cuenv_core::module::NamedProject;
use cuenv_infrastructure::references::{
    ExpressionEvaluator, LoweredReferences, Selection, SourceAddress,
};
use cuenv_infrastructure::{ProjectInstance, TenantKey};
use cuenv_manifest::context::ContextDefinition;
use cuenv_manifest::environment::Env;
use cuenv_manifest::manifest::{
    Infrastructure, InfrastructureSelectionError, InfrastructureState, ProviderEnvironment,
};

use super::action::CueDiagnostics;
use super::invocation::Invocation;
use crate::cli::CliError;
use crate::commands::module_evaluation::PathEvaluation;

/// Whether the command checks that the project name is unique in the module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NameCheck {
    /// Evaluate every instance of every package in the module and refuse a
    /// duplicate name, an instance that does not evaluate, or a target the
    /// module-wide evaluation leaves out (`plan`, `apply`, `destroy`,
    /// `import`, `state migrate`, `state rename`).
    WholeModule,
    /// Evaluate only the target, so a broken sibling never blocks
    /// repairing state, but refuse a target in a directory the module-wide
    /// loader skips (`state remove`, `state recover`, `state restore`): a
    /// copy of a project there (`_old/app`, `.backup/app`) has the same
    /// project name, so it would change the real project's state.
    TargetNotSkipped,
    /// Evaluate only the target (`state list`, `state locks`, `state pull`,
    /// `state adopt`, `unlock`), so a broken sibling never blocks
    /// inspecting or unlocking state.
    TargetOnly,
}

/// How much of the infrastructure configuration a command needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Needs {
    /// The selected configuration's providers, resources and data sources, complete and
    /// concrete (`plan`, `apply`, `destroy`).
    Configuration,
    /// Only `infrastructure.state` (`state list`, `state remove`,
    /// `state recover`, `state adopt`, `unlock`): state can always be listed,
    /// unlocked and removed, even when the configuration around it is
    /// incomplete or the selected environment is no longer declared.
    StateOnly,
}

/// What to evaluate.
#[derive(Debug, Clone, Copy)]
pub(super) struct TargetRequest<'request> {
    /// Directory of the project.
    pub(super) path: &'request str,
    /// CUE package of the project.
    pub(super) package: &'request str,
    /// Whether to check the project name across the module.
    pub(super) name_check: NameCheck,
    /// How much of the configuration the command needs.
    pub(super) needs: Needs,
    /// Selected named infrastructure environment, if any.
    pub(super) environment: Option<&'request str>,
    /// Whether a failed evaluation prints its CUE errors in full.
    pub(super) diagnostics: CueDiagnostics,
}

/// How much the project declares at the top level of `infrastructure`, which
/// a selected environment replaces entirely: what a run without `--env` would
/// act on, and whether the providers of state recorded without `--env` are
/// still declared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct TopLevel {
    /// Number of top-level `providers`.
    pub(super) providers: usize,
    /// Number of top-level `resources`.
    pub(super) resources: usize,
    /// Number of top-level `data` sources.
    pub(super) data_sources: usize,
}

/// Whether the environment a run selected is one the project declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EnvironmentSelection {
    /// The run did not select an environment.
    NotSelected,
    /// The selected environment is declared.
    Declared,
    /// The selected environment is not declared (a state-only command may
    /// still address state recorded for an environment that was removed from
    /// the configuration, or mistyped its name).
    NotDeclared,
}

/// Evaluated inputs for one run.
#[derive(Debug)]
pub(super) struct Target {
    /// Module path, project name and the selected environment.
    pub(super) tenant: TenantKey,
    /// The same project without an environment: the identity runs without
    /// `--env` use.
    pub(super) unselected_tenant: TenantKey,
    /// The CUE instance (directory and package) the project comes from.
    pub(super) instance: ProjectInstance,
    /// The project's `infrastructure` block.
    pub(super) infrastructure: Infrastructure,
    /// Named environment selected by the global CLI flag.
    pub(super) environment: Option<String>,
    /// Every environment the project declares in `infrastructure.environments`.
    pub(super) declared_environments: Vec<String>,
    /// What the project declares at the top level.
    pub(super) top_level: TopLevel,
    /// Whether the selected environment is declared.
    pub(super) selection: EnvironmentSelection,
    /// What provider processes inherit from the cuenv process environment,
    /// as the selected configuration says.
    pub(super) provider_environment: ProviderEnvironment,
    /// Things the operator should know that do not stop the run.
    pub(super) warnings: Vec<String>,
    /// Names of the environment variables the project's remote cache is
    /// configured to read credentials from (`cache.remote.auth`).
    pub(super) remote_cache_credential_variables: Vec<String>,
    /// Project environment variables, including only the selected overlay.
    pub(super) project_environment: Option<Env>,
    /// The project's named contexts, which select `env.context` variables.
    pub(super) contexts: HashMap<String, ContextDefinition>,
    /// Canonical project directory.
    pub(super) project_directory: PathBuf,
    /// The output references of the selected configuration, which the engine
    /// fills with real values at plan and apply time.
    pub(super) configuration_evaluator: Option<Arc<ExpressionEvaluator>>,
}

/// Evaluate the target project and, when asked, check its name is unique.
///
/// # Errors
///
/// Returns an error when the path does not resolve, evaluation fails, the
/// project has no `infrastructure` block, another instance in the module uses
/// the same project name, an instance in the module cannot be evaluated, or
/// the module-wide evaluation does not include the target.
pub(super) fn evaluate(request: TargetRequest<'_>) -> Result<Target, CliError> {
    let project_path = Path::new(request.path).canonicalize().map_err(|error| {
        CliError::config(format!("cannot resolve path {}: {error}", request.path))
    })?;
    let locator = super::locator::load(&project_path)
        .map_err(locator_evaluation_failure)?
        .filter(|locator| locator.project_package == request.package);
    let (target_path, package, project_fields) = if let Some(locator) = &locator {
        if locator.package == request.package {
            return Err(CliError::config(
                "the infrastructure package must differ from the project package",
            ));
        }
        let project = crate::commands::module_evaluation::evaluate_path(PathEvaluation {
            target_path: &project_path,
            package: request.package,
            concrete_paths: vec!["name".to_string()],
            export_paths: vec![
                "name".to_string(),
                "env".to_string(),
                CONTEXTS_PATH.to_string(),
                CACHE_PATH.to_string(),
                "infrastructure".to_string(),
            ],
        })
        .map_err(|error| {
            safe_evaluation_failure(
                error,
                "the owning CUE project could not be evaluated",
                request.diagnostics,
            )
        })?;
        let relative =
            cuenv_core::cue::discovery::compute_relative_path(&project_path, &project.root);
        let fields = project
            .get(Path::new(&relative))
            .ok_or_else(|| CliError::config("the owning project could not be evaluated"))?
            .value
            .clone();
        if fields.get("infrastructure").is_some() {
            return Err(CliError::config(
                "the project declares both inline infrastructure and .infrastructure.cue",
            ));
        }
        (
            locator.directory.clone(),
            locator.package.as_str(),
            Some(fields),
        )
    } else {
        (project_path.clone(), request.package, None)
    };
    // A command that needs the configuration requires all of it to be
    // concrete, exactly as `cue export` does: output references are concrete
    // descriptors, never open values. State-only commands need
    // `infrastructure.state` alone.
    let concrete_paths = vec![
        match request.needs {
            Needs::Configuration => "infrastructure",
            Needs::StateOnly => "infrastructure.state",
        }
        .to_string(),
    ];

    // Export the infrastructure object leniently so its complete set of
    // top-level keys reaches the DTO's unknown-field check. Only selected
    // paths are required concrete; unselected named values are removed before
    // deserialization.
    // A state-only command exports `infrastructure.state` alone: CUE reports
    // the semantic errors of the providers and resources (a missing version,
    // an undeclared reference) while those values are exported, and such an
    // error must not keep state from being listed, unlocked or removed.
    let infrastructure_path = match request.needs {
        Needs::Configuration => "infrastructure",
        Needs::StateOnly => "infrastructure.state",
    };
    let mut export_paths = exported_paths(infrastructure_path);
    // `state migrate` is state-only too, and reads its target from here.
    if request.needs == Needs::StateOnly {
        export_paths.push("infrastructure.migrateStateTo".to_string());
    }
    let exact = crate::commands::module_evaluation::evaluate_path_exactly(PathEvaluation {
        target_path: &target_path,
        package,
        concrete_paths: concrete_paths.clone(),
        export_paths: export_paths.clone(),
    })
    .map_err(|error| {
        explain_concrete_failure(ConcreteFailure {
            target_path: &target_path,
            package,
            environment: request.environment,
            export_paths,
            error,
            diagnostics: request.diagnostics,
        })
    })?;
    let mut module = exact.module;
    let relative_path =
        cuenv_core::cue::discovery::compute_relative_path(&target_path, &module.root);
    if request.needs == Needs::Configuration
        && let Some(text) = exact.text.get(&relative_path)
    {
        refuse_rounded_numbers(text.as_str(), request.environment)?;
    }
    if let Some(fields) = project_fields {
        let instance = module
            .instances
            .get_mut(Path::new(&relative_path))
            .ok_or_else(|| CliError::config("the infrastructure package could not be evaluated"))?;
        let value = instance.value.as_object_mut().ok_or_else(|| {
            CliError::config("the infrastructure package must evaluate to an object")
        })?;
        for field in ["name", "env", CONTEXTS_PATH, CACHE_PATH] {
            value.remove(field);
            if let Some(field_value) = fields.get(field) {
                value.insert(field.to_string(), field_value.clone());
            }
        }
    }
    let projection_request = TargetRequest { package, ..request };
    let projection = project_target(&module, &target_path, &projection_request)?;
    let ProjectedTarget {
        project,
        infrastructure,
        declared_environments,
        top_level,
        remote_cache_credential_variables,
        configuration_evaluator,
    } = projection;
    let infrastructure = infrastructure.ok_or_else(|| missing_infrastructure(&project.name))?;
    let selection = match request.environment {
        None => EnvironmentSelection::NotSelected,
        Some(name)
            if declared_environments
                .iter()
                .any(|declared| declared == name) =>
        {
            EnvironmentSelection::Declared
        }
        Some(_) => EnvironmentSelection::NotDeclared,
    };
    let project_relative_path =
        cuenv_core::cue::discovery::compute_relative_path(&project_path, &module.root);
    let instance = ProjectInstance::try_new(&project_relative_path, request.package)
        .map_err(|error| super::failure(&error, &Invocation::default()))?;

    match request.name_check {
        NameCheck::WholeModule => check_unique_name(&UniquenessCheck {
            diagnostics: request.diagnostics,
            module_root: &module.root,
            project_name: &project.name,
            target: &instance,
            state: &infrastructure.state,
        })?,
        NameCheck::TargetNotSkipped => refuse_skipped_target(&instance, &project.name)?,
        NameCheck::TargetOnly => {}
    }

    let module_path = cuenv_infrastructure::read_module_path(&module.root)
        .map_err(|error| super::failure(&error, &Invocation::default()))?;
    let unselected_tenant = TenantKey::try_new(&module_path, &project.name)
        .map_err(|error| super::failure(&error, &Invocation::default()))?;
    let tenant = if let Some(name) = request.environment {
        TenantKey::with_environment(module_path, project.name, name)
    } else {
        Ok(unselected_tenant.clone())
    }
    .map_err(|error| super::failure(&error, &Invocation::default()))?;
    Ok(Target {
        tenant,
        unselected_tenant,
        instance,
        provider_environment: infrastructure.provider_environment,
        infrastructure,
        environment: request.environment.map(str::to_owned),
        declared_environments,
        top_level,
        selection,
        warnings: Vec::new(),
        remote_cache_credential_variables,
        project_environment: project.env,
        contexts: project.contexts,
        project_directory: project_path,
        configuration_evaluator,
    })
}

/// The fields of the project every evaluation of this command exports: its
/// name, its values, the part of `infrastructure` the command needs, and the
/// `cache` block, where the remote cache names the variables its credentials
/// are read from (see [`remote_cache_credential_variables`]).
fn exported_paths(infrastructure_path: &str) -> Vec<String> {
    vec![
        "name".to_string(),
        "env".to_string(),
        CONTEXTS_PATH.to_string(),
        infrastructure_path.to_string(),
        CACHE_PATH.to_string(),
    ]
}

/// The field of the project that defines its named contexts.
const CONTEXTS_PATH: &str = "contexts";

/// The field of the project that configures its caches.
const CACHE_PATH: &str = "cache";

/// The environment variables the project's remote cache reads its
/// credentials from (`cache.remote.auth`), if it names any.
///
/// Read from the raw value, leniently: this command has no use for the rest of
/// the cache configuration, so a cache block that is incomplete or does not
/// decode never stops it, and no variable is named when the block does not
/// say so plainly.
fn remote_cache_credential_variables(project: &serde_json::Value) -> Vec<String> {
    let Some(auth) = project.pointer("/cache/remote/auth") else {
        return Vec::new();
    };
    let text = |pointer: &str| {
        auth.pointer(pointer)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    [text("/bearerTokenEnv"), text("/header/valueEnv")]
        .into_iter()
        .flatten()
        .collect()
}

/// The project and the infrastructure the evaluation selected.
#[derive(Debug)]
struct ProjectedTarget {
    project: Project,
    infrastructure: Option<Infrastructure>,
    /// Every environment `infrastructure.environments` declares.
    declared_environments: Vec<String>,
    /// What the top level of `infrastructure` declares.
    top_level: TopLevel,
    /// The variables the remote cache reads its credentials from.
    remote_cache_credential_variables: Vec<String>,
    /// The output references of the selected configuration.
    configuration_evaluator: Option<Arc<ExpressionEvaluator>>,
}

fn project_target(
    module: &ModuleEvaluation,
    target_path: &Path,
    request: &TargetRequest<'_>,
) -> Result<ProjectedTarget, CliError> {
    let environment = request.environment;
    let relative_path =
        cuenv_core::cue::discovery::compute_relative_path(target_path, &module.root);
    let instance = module.get(Path::new(&relative_path)).ok_or_else(|| {
        CliError::config(format!(
            "No CUE instance found at path: {}",
            target_path.display()
        ))
    })?;
    let mut selected = instance.clone();
    let lowered = if request.needs == Needs::Configuration {
        lower_references(&mut selected.value, environment)?
    } else {
        LoweredReferences::default()
    };
    let declared_environments = match request.needs {
        Needs::Configuration => declared_environment_names(&selected.value),
        Needs::StateOnly => declared_environments_if_evaluable(target_path, request.package),
    };
    // The CLI resolves only the selected overlay. Other overlays may remain
    // incomplete CUE values and must not enter Env deserialization.
    if let Some(overlays) = selected.value.pointer_mut("/env/environment")
        && let Some(overlays) = overlays.as_object_mut()
    {
        overlays.retain(|name, _| environment == Some(name.as_str()));
    }
    let project_name = instance
        .value
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<unknown>")
        .to_owned();
    // The cache block is only read for the variables it names; it is taken out
    // before the project is decoded, so it cannot stop the command.
    let remote_cache_credential_variables = remote_cache_credential_variables(&selected.value);
    if let Some(project) = selected.value.as_object_mut() {
        project.remove(CACHE_PATH);
    }
    let project = selected.deserialize().map_err(|_| {
        let message = if selected
            .value
            .get("env")
            .is_some_and(|env| serde_json::from_value::<Env>(env.clone()).is_err())
        {
            "the project `env` configuration could not be decoded"
        } else {
            "the CUE project could not be decoded"
        };
        CliError::config_with_help(message, PRIVATE_CUE_DIAGNOSTIC_HELP)
    })?;
    // Ordinary Project decoding keeps infrastructure as raw JSON. Only this
    // command consumes it, decoding strictly just the selected configuration.
    let top_level = match request.needs {
        Needs::Configuration => top_level_declarations(&selected.value),
        // Only a run without `--env` that has environments to mention needs it.
        Needs::StateOnly if environment.is_none() && !declared_environments.is_empty() => {
            top_level_resources_if_evaluable(target_path, request.package)
        }
        Needs::StateOnly => TopLevel::default(),
    };
    let selection = SelectionContext {
        request,
        project_name: &project_name,
        declared_environments: &declared_environments,
    };
    let mut infrastructure = selected
        .value
        .get("infrastructure")
        .cloned()
        .map(|value| select_infrastructure(value, &selection))
        .transpose()?;
    if let Some(infrastructure) = &mut infrastructure {
        for (source, types) in lowered.output_types() {
            let declaration = match source {
                SourceAddress::Resource(address) => infrastructure.resources.get_mut(&address.name),
                SourceAddress::DataSource(address) => infrastructure.data.get_mut(&address.name),
                SourceAddress::Ephemeral(address) => {
                    infrastructure.ephemeral.get_mut(&address.name)
                }
            };
            if let Some(declaration) = declaration {
                declaration.output_types.clone_from(types);
            }
        }
    }
    Ok(ProjectedTarget {
        project,
        infrastructure,
        declared_environments,
        top_level,
        remote_cache_credential_variables,
        configuration_evaluator: lowered.into_evaluator().map(Arc::new),
    })
}

/// Refuse a number of the selected infrastructure configuration that does not
/// survive JSON decoding exactly. The engine reads exact decimals, but the
/// configuration is decoded with `f64` numbers, which would silently round it.
/// Numbers of an environment the run does not select are never decoded.
fn refuse_rounded_numbers(text: &str, environment: Option<&str>) -> Result<(), CliError> {
    use cuenv_infrastructure::references::ConfigurationSelector::Field;
    let tokens = cuenv_infrastructure::type_system::scan_json_numbers(text)
        .map_err(|_| CliError::config("the CUE configuration contains an invalid number"))?;
    let selected = |path: &[cuenv_infrastructure::references::ConfigurationSelector]| match path {
        [Field(root), Field(environments), Field(name), ..]
            if root == "infrastructure" && environments == "environments" =>
        {
            environment == Some(name.as_str())
        }
        [Field(root), Field(field), ..] if root == "infrastructure" => {
            environment.is_none()
                || !matches!(
                    field.as_str(),
                    "providers" | "resources" | "data" | "ephemeral" | "providerEnvironment"
                )
        }
        _ => false,
    };
    if tokens
        .iter()
        .any(|token| selected(&token.path) && token.number.as_json_number().is_none())
    {
        return Err(CliError::config(
            "a number in the selected infrastructure configuration cannot be represented \
             without losing precision",
        ));
    }
    Ok(())
}

/// Take the output references out of the selected configuration: the
/// top-level `infrastructure`, or the environment the run selected. An
/// environment that is not declared is reported when the configuration is
/// decoded.
fn lower_references(
    project: &mut serde_json::Value,
    environment: Option<&str>,
) -> Result<LoweredReferences, CliError> {
    let configuration = match environment {
        None => project.get_mut("infrastructure"),
        Some(name) => project
            .get_mut("infrastructure")
            .and_then(|infrastructure| infrastructure.get_mut("environments"))
            .and_then(|environments| environments.get_mut(name)),
    };
    let Some(configuration) = configuration else {
        return Ok(LoweredReferences::default());
    };
    cuenv_infrastructure::references::lower(configuration, Selection { environment })
        .map_err(|error| super::failure(&error, &Invocation::default()))
}

/// How many top-level providers, resources and data sources the project declares, counted
/// before an environment replaces them.
fn top_level_declarations(project: &serde_json::Value) -> TopLevel {
    let count = |field: &str| {
        project
            .pointer(&format!("/infrastructure/{field}"))
            .and_then(serde_json::Value::as_object)
            .map_or(0, serde_json::Map::len)
    };
    TopLevel {
        providers: count("providers"),
        resources: count("resources"),
        data_sources: count("data"),
    }
}

/// What choosing the configuration of one run needs besides its value.
struct SelectionContext<'selection> {
    request: &'selection TargetRequest<'selection>,
    project_name: &'selection str,
    declared_environments: &'selection [String],
}

/// Decode the selected configuration of the raw `infrastructure` value.
fn select_infrastructure(
    mut value: serde_json::Value,
    context: &SelectionContext<'_>,
) -> Result<Infrastructure, CliError> {
    let environment = match context.request.needs {
        Needs::Configuration => context.request.environment,
        // Only the state backend is wanted; whatever the configuration
        // around it holds (it may be incomplete, or name an environment that
        // was removed) is not decoded.
        Needs::StateOnly => {
            if let Some(infrastructure) = value.as_object_mut() {
                for field in [
                    "providers",
                    "resources",
                    "data",
                    "ephemeral",
                    "providerEnvironment",
                    "environments",
                ] {
                    infrastructure.remove(field);
                }
            }
            None
        }
    };
    Infrastructure::select(value, environment).map_err(|error| match error {
        InfrastructureSelectionError::UnknownEnvironment { requested, .. } => unknown_environment(
            context.project_name,
            &requested,
            context.declared_environments,
        ),
        other @ (InfrastructureSelectionError::NotAnObject { .. }
        | InfrastructureSelectionError::ProviderEnvironmentNotSet { .. }) => {
            CliError::config(other.to_string())
        }
        _ => CliError::config_with_help(
            "invalid `infrastructure` configuration",
            PRIVATE_CUE_DIAGNOSTIC_HELP,
        ),
    })
}

/// One path of the project's configuration, for a state-only command that
/// did not export it: found by another evaluation that is allowed to fail.
/// A part of the configuration that does not evaluate (the very reason state
/// may be stranded) must not stop the command, so a failure only means the
/// value is unknown.
fn export_if_evaluable(target_path: &Path, package: &str, path: &str) -> Option<serde_json::Value> {
    let module = crate::commands::module_evaluation::evaluate_path(PathEvaluation {
        target_path,
        package,
        concrete_paths: Vec::new(),
        export_paths: vec![path.to_string()],
    })
    .ok()?;
    let relative_path =
        cuenv_core::cue::discovery::compute_relative_path(target_path, &module.root);
    module
        .get(Path::new(&relative_path))
        .map(|instance| instance.value.clone())
}

/// The environments the project declares, when they can be found; none are
/// named otherwise, and no warning or note can name them.
fn declared_environments_if_evaluable(target_path: &Path, package: &str) -> Vec<String> {
    export_if_evaluable(target_path, package, "infrastructure.environments")
        .map_or_default(|project| declared_environment_names(&project))
}

/// What a state-only run without `--env` can tell of the top level: whether
/// `resources` or `data` is declared, which decides how it speaks of the environments.
/// The provider count is not exported and is left at zero.
fn top_level_resources_if_evaluable(target_path: &Path, package: &str) -> TopLevel {
    let resource_count = export_if_evaluable(target_path, package, "infrastructure.resources")
        .map_or(0, |project| top_level_declarations(&project).resources);
    let data_source_count = export_if_evaluable(target_path, package, "infrastructure.data")
        .map_or(0, |project| top_level_declarations(&project).data_sources);
    TopLevel {
        providers: 0,
        resources: resource_count,
        data_sources: data_source_count,
    }
}

fn declared_environment_names(project: &serde_json::Value) -> Vec<String> {
    project
        .pointer("/infrastructure/environments")
        .and_then(serde_json::Value::as_object)
        .map_or_default(|environments| environments.keys().cloned().collect())
}

/// Names printed in messages never carry control characters, whatever was
/// typed after `--env`.
pub(super) fn escape_control_characters(text: &str) -> String {
    text.chars()
        .flat_map(|character| {
            if character.is_control() {
                character.escape_default().collect::<Vec<_>>()
            } else {
                vec![character]
            }
        })
        .collect()
}

/// "declared environments: dev, prod", or that there are none.
pub(super) fn declared_environments_phrase(declared: &[String]) -> String {
    if declared.is_empty() {
        "the project declares no infrastructure environments".to_string()
    } else {
        format!(
            "declared environments: {}",
            declared
                .iter()
                .map(|name| escape_control_characters(name))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// The error for `--env NAME` when the project declares no such environment.
fn unknown_environment(project_name: &str, name: &str, declared: &[String]) -> CliError {
    CliError::config_with_help(
        format!(
            "project '{project_name}' has no infrastructure environment named '{}'",
            escape_control_characters(name)
        ),
        format!(
            "Environment names are case-sensitive and each environment is a complete \
             configuration under `infrastructure.environments`; the top-level providers and \
             resources and data sources are not inherited. {}. If the environment was removed from the \
             configuration and its state still exists, `state list` and `state remove` (with \
             the same --env) still reach it: `state remove` forgets records without touching \
             the real objects, and to delete the objects themselves, restore the configuration \
             of the environment so that `destroy` can run.",
            capitalized(&declared_environments_phrase(declared))
        ),
    )
}

fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

fn missing_infrastructure(project_name: &str) -> CliError {
    CliError::config(format!(
        "project '{project_name}' has no `infrastructure` block"
    ))
}

const PRIVATE_CUE_DIAGNOSTIC_HELP: &str = "Inspect the local CUE source and configuration types. Detailed diagnostics are withheld because they can contain private configuration values or keys; `--show-diagnostics` prints them.";

/// What an evaluation failure says about itself without the CUE error text:
/// an import that did not resolve (the path and where it is written) and a
/// file that does not parse (where), and for a provider package that is
/// missing, what generates it.
fn evaluation_failure_help(failures: &[CueFailure]) -> String {
    let mut help = String::new();
    if failures.iter().any(missing_provider_import) {
        help.push_str(
            "A generated provider package is missing: run `cuenv sync infrastructure` to \
             generate it. ",
        );
    }
    let lines = diagnostic_lines(failures);
    if !lines.is_empty() {
        help.push_str(&lines.join("; "));
        help.push_str(". ");
    }
    help
}

/// CUE and FFI errors can contain arbitrary field names, values and source
/// snippets before provider sensitivity information is available. Preserve
/// only errors produced by cuenv itself whose origin is known to be safe,
/// and the diagnostics of a CUE error that hold no value (see
/// [`evaluation_failure_help`]); `--show-diagnostics` shows the whole error.
fn safe_evaluation_failure(
    error: cuenv_core::Error,
    subject: &'static str,
    diagnostics: CueDiagnostics,
) -> CliError {
    match error {
        cuenv_core::Error::Eval(eval) => {
            let mut help = evaluation_failure_help(eval.failed_instances());
            match diagnostics {
                CueDiagnostics::Withheld => help.push_str(PRIVATE_CUE_DIAGNOSTIC_HELP),
                CueDiagnostics::Shown => {
                    help.push_str("CUE reported: ");
                    help.push_str(&eval.to_string());
                }
            }
            CliError::eval_with_help(subject, help)
        }
        cuenv_core::Error::Configuration(ref detail)
            if detail
                .message
                .starts_with("No CUE module found (looking for cue.mod/)")
                || detail
                    .message
                    .starts_with("No env.cue files declaring package '") =>
        {
            CliError::from(error)
        }
        cuenv_core::Error::Configuration(_) => {
            CliError::config_with_help(subject, PRIVATE_CUE_DIAGNOSTIC_HELP)
        }
        other => CliError::from(other),
    }
}

/// Locator evaluation and decoding may similarly report arbitrary CUE keys
/// and values. Keep the explicit filesystem and package-identity errors.
fn locator_evaluation_failure(error: CliError) -> CliError {
    match &error {
        CliError::Config { message, .. }
            if message.starts_with("cannot evaluate ") || message.starts_with("invalid ") =>
        {
            CliError::config_with_help(
                "the .infrastructure.cue locator could not be evaluated or decoded",
                PRIVATE_CUE_DIAGNOSTIC_HELP,
            )
        }
        _ => error,
    }
}

/// What [`explain_concrete_failure`] needs to know.
#[derive(Debug)]
struct ConcreteFailure<'failure> {
    target_path: &'failure Path,
    package: &'failure str,
    environment: Option<&'failure str>,
    export_paths: Vec<String>,
    error: cuenv_core::Error,
    diagnostics: CueDiagnostics,
}

/// A failed evaluation with the concrete path may only mean the project has
/// no `infrastructure` block (the bridge fails a missing concrete path).
/// Tell that case apart by evaluating once more without the requirement;
/// this runs only on the failure path.
fn explain_concrete_failure(failure: ConcreteFailure<'_>) -> CliError {
    let ConcreteFailure {
        target_path,
        package,
        environment,
        export_paths,
        error,
        diagnostics,
    } = failure;
    let lenient = crate::commands::module_evaluation::evaluate_path(PathEvaluation {
        target_path,
        package,
        concrete_paths: Vec::new(),
        export_paths,
    });
    if let Ok(module) = lenient {
        let relative_path =
            cuenv_core::cue::discovery::compute_relative_path(target_path, &module.root);
        if let Some(instance) = module.get(Path::new(&relative_path)) {
            let project_name = instance
                .value
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("<unknown>");
            if instance.value.get("infrastructure").is_none() {
                return missing_infrastructure(project_name);
            }
            let declared = declared_environment_names(&instance.value);
            if let Some(name) = environment
                && !declared.iter().any(|declared| declared == name)
            {
                return unknown_environment(project_name, name, &declared);
            }
        }
    }
    safe_evaluation_failure(
        error,
        "the CUE infrastructure configuration could not be evaluated",
        diagnostics,
    )
}

/// The only fields of each instance the uniqueness check reads.
const NAME_PATH: &str = "name";
const INFRASTRUCTURE_PATH: &str = "infrastructure";

/// What the uniqueness check needs to know about one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InstanceSummary {
    /// The instance's `name`, when it is a string.
    name: Option<String>,
    /// Whether it has an `infrastructure` block (a regular field, not only
    /// an optional declaration).
    has_infrastructure: bool,
}

impl InstanceSummary {
    /// Whether the instance would share the target's state: it declares
    /// the same project name and an `infrastructure` block. A child
    /// directory inherits its ancestors' fields in CUE, so a child without
    /// its own `name` shares its parent's; that only matters for state when
    /// the `infrastructure` block is present too, and then it is a real
    /// conflict.
    fn shares_state_with(&self, project_name: &str) -> bool {
        self.has_infrastructure && self.name.as_deref() == Some(project_name)
    }
}

/// Every instance of every package in the module, keyed by its normalized
/// `<directory>:<package>` identity, and the directories the evaluation
/// left out.
#[derive(Debug, Default)]
struct ModuleInstances {
    instances: BTreeMap<String, InstanceSummary>,
    skipped: Vec<SkippedDirectory>,
}

/// Normalize a `<directory>:<package>` key of an all-packages evaluation
/// to the form [`ProjectInstance`] uses. Package names are identifiers, so
/// the key splits at its last colon.
fn normalized_key(key: &str) -> String {
    key.rsplit_once(':')
        .and_then(|(directory, package)| ProjectInstance::try_new(directory, package).ok())
        .map_or_else(|| key.to_string(), |instance| instance.as_str().to_string())
}

/// Which packages the uniqueness scan evaluates.
#[derive(Debug, Clone, Copy)]
enum ScanScope<'package> {
    /// Every package: needed where state is keyed without the package, so a
    /// project name must be unique across packages.
    AllPackages,
    /// Only this package: state keyed by package cannot collide across
    /// packages, so an instance of another package, however broken, cannot
    /// matter.
    Package(&'package str),
}

/// Evaluate every instance of the packages in `scope`, recursively, exporting only
/// `name` and whether `infrastructure` exists. Any instance that fails to
/// load, build or export fails the whole call, so nothing that could
/// declare the same project is silently left out; the directories the
/// loader does not visit are reported. No concrete paths: other instances
/// only need to evaluate, not to be complete infrastructure.
fn module_instances(
    module_root: &Path,
    scope: ScanScope<'_>,
) -> Result<ModuleInstances, cuenv_core::cue::CueEngineError> {
    let (package_scope, package_name) = match scope {
        ScanScope::AllPackages => (PackageScope::All, ""),
        ScanScope::Package(package) => (PackageScope::Named, package),
    };
    let options = ModuleEvalOptions {
        recursive: true,
        package_scope,
        instance_failures: InstanceFailures::Fail,
        export_paths: vec![NAME_PATH.to_string()],
        presence_paths: vec![INFRASTRUCTURE_PATH.to_string()],
        skipped_directories: SkippedDirectories::Report,
        exclude_directories: crate::commands::module_evaluation::gitignored_directories(
            module_root,
        ),
        ..Default::default()
    };
    let evaluation = cuenv_core::cue::evaluate_module(module_root, package_name, Some(&options))?;
    let instances = evaluation
        .instances
        .iter()
        .map(|(key, value)| {
            let normalized = match scope {
                ScanScope::AllPackages => normalized_key(key),
                ScanScope::Package(package) => ProjectInstance::try_new(key, package)
                    .map_or_else(|_| key.clone(), |instance| instance.as_str().to_string()),
            };
            let (directory, package) = normalized.rsplit_once(':').unwrap_or((".", ""));
            let locator = super::locator::load(&module_root.join(directory)).map_err(|error| {
                cuenv_core::cue::CueEngineError::configuration(error.to_string())
            })?;
            let has_infrastructure = evaluation
                .present
                .get(key)
                .is_some_and(|present| present.iter().any(|path| path == INFRASTRUCTURE_PATH))
                || locator.is_some_and(|locator| locator.project_package == package);
            let summary = InstanceSummary {
                name: value
                    .get(NAME_PATH)
                    .and_then(serde_json::Value::as_str)
                    .map(ToString::to_string),
                has_infrastructure,
            };
            Ok((normalized, summary))
        })
        .collect::<Result<_, cuenv_core::cue::CueEngineError>>()?;
    Ok(ModuleInstances {
        instances,
        skipped: evaluation.skipped_directories,
    })
}

/// Inputs for [`check_unique_name`].
struct UniquenessCheck<'check> {
    diagnostics: CueDiagnostics,
    module_root: &'check Path,
    project_name: &'check str,
    target: &'check ProjectInstance,
    /// The state backend: the SQL backends key state without the package,
    /// so for them a project name is checked across every package too.
    state: &'check InfrastructureState,
}

/// The directory part of an instance identity.
fn instance_directory(instance: &ProjectInstance) -> &str {
    instance.directory()
}

/// Refuse a target in a directory the module-wide loader skips by its name.
fn refuse_skipped_target(target: &ProjectInstance, project_name: &str) -> Result<(), CliError> {
    skipped_by_name(target).map_or(Ok(()), |skipped| {
        Err(CliError::config_with_help(
            format!(
                "refusing to change the state of project '{}' from {target}: the module-wide \
                 evaluation leaves that directory out, so this may be a copy of the project \
                 whose name the real project also uses",
                escape_control_characters(project_name)
            ),
            skipped_help(&skipped),
        ))
    })
}

/// Why the loader left out `skipped`, and what to do about it.
fn skipped_help(skipped: &SkippedDirectory) -> String {
    let path = &skipped.path;
    let why = match skipped.reason {
        SkippedReason::Dot => format!("its directory '{path}' starts with '.'"),
        SkippedReason::Underscore => format!("its directory '{path}' starts with '_'"),
        SkippedReason::Testdata => format!("it is inside '{path}', a 'testdata' directory"),
        SkippedReason::NestedModule => {
            format!("it is inside '{path}', which holds its own cue.mod (another CUE module)")
        }
        SkippedReason::Unreadable => format!("its directory '{path}' cannot be read"),
        SkippedReason::Excluded => {
            format!("it is inside '{path}', which the repository's .gitignore files ignore")
        }
        _ => format!("the loader skipped its directory '{path}'"),
    };
    format!(
        "The CUE loader leaves this project out when it loads every package of the module: \
         {why}. A project the loader leaves out cannot be checked for a duplicate name, so it \
         cannot manage infrastructure. Move it to a directory whose path has no component \
         starting with '.' or '_', no 'testdata', no nested CUE module and no ignored \
         directory{}.",
        if skipped.reason == SkippedReason::Unreadable {
            ", or make the directory readable"
        } else {
            ""
        }
    )
}

/// The skipped directory that holds the target, if any.
fn skipped_target<'module>(
    module: &'module ModuleInstances,
    target: &ProjectInstance,
) -> Option<&'module SkippedDirectory> {
    let directory = instance_directory(target);
    module.skipped.iter().find(|skipped| {
        directory == skipped.path
            || directory
                .strip_prefix(skipped.path.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// The first directory on the target's path that the loader skips by its
/// name, for when the evaluation reported none (it failed outright).
fn skipped_by_name(target: &ProjectInstance) -> Option<SkippedDirectory> {
    let directory = instance_directory(target);
    let mut path = String::new();
    for component in directory.split('/').filter(|component| *component != ".") {
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(component);
        let reason = if component.starts_with('.') {
            Some(SkippedReason::Dot)
        } else if component.starts_with('_') {
            Some(SkippedReason::Underscore)
        } else if component == "testdata" {
            Some(SkippedReason::Testdata)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Some(SkippedDirectory { path, reason });
        }
    }
    None
}

/// The error for a uniqueness scan whose evaluation failed: it names the
/// directory and package of every instance that failed, never the CUE error
/// text, which can hold configuration keys and values. An import of a
/// generated provider package that is missing says to run `cuenv sync
/// infrastructure`.
fn unevaluable_instances(
    check: &UniquenessCheck<'_>,
    error: &cuenv_core::cue::CueEngineError,
) -> CliError {
    let failures = match error {
        cuenv_core::cue::CueEngineError::CueParse { failures, .. } => {
            crate::commands::convert_failures(failures.clone())
        }
        _ => Vec::new(),
    };
    let mut message = format!(
        "cannot confirm that project name '{}' is unique in this CUE module: ",
        check.project_name
    );
    if failures.is_empty() {
        message.push_str("one or more CUE instances could not be evaluated");
    } else {
        message.push_str("these CUE instances could not be evaluated: ");
        message.push_str(&failed_instance_list(&failures));
    }
    let mut help = evaluation_failure_help(&failures);
    help.push_str(&skipped_by_name(check.target).map_or_else(
        || {
            "Infrastructure state is keyed by module path and project name, and an \
             instance that does not evaluate could declare a project with the same \
             name. Inspect and fix the module's CUE instances; `state list` and \
             `unlock` still work meanwhile."
                .to_string()
        },
        |skipped| skipped_help(&skipped),
    ));
    if check.diagnostics == CueDiagnostics::Shown
        && let cuenv_core::cue::CueEngineError::CueParse {
            message: cue_message,
            ..
        } = error
    {
        help.push_str(" CUE reported: ");
        help.push_str(cue_message);
    }
    CliError::eval_with_help(message, help)
}

/// How many failed instances an error names before it counts the rest.
const NAMED_FAILED_INSTANCES: usize = 10;

/// `directory (package name)` of every failed instance, the first few of
/// them.
fn failed_instance_list(failures: &[CueFailure]) -> String {
    let named: Vec<String> = failures
        .iter()
        .take(NAMED_FAILED_INSTANCES)
        .map(|failure| match failure.instance.rsplit_once(':') {
            Some((directory, package)) => format!("{directory} (package {package})"),
            None => failure.instance.clone(),
        })
        .collect();
    let rest = failures.len().saturating_sub(NAMED_FAILED_INSTANCES);
    if rest == 0 {
        named.join(", ")
    } else {
        format!("{}, and {rest} more", named.join(", "))
    }
}

/// Whether an instance failed on an import of a generated provider package.
fn missing_provider_import(failure: &CueFailure) -> bool {
    failure.diagnostics.iter().any(|diagnostic| {
        diagnostic.kind == CueDiagnosticKind::Import
            && diagnostic
                .import_path
                .as_deref()
                .is_some_and(|path| cuenv_infrastructure::cue_imports::provider_of(path).is_some())
    })
}

/// What the bridge reports of the errors that hold no configuration value:
/// the import that did not resolve, and where a file does not parse.
fn diagnostic_lines(failures: &[CueFailure]) -> Vec<String> {
    failures
        .iter()
        .flat_map(|failure| &failure.diagnostics)
        .map(
            |diagnostic| match (&diagnostic.kind, &diagnostic.import_path) {
                (CueDiagnosticKind::Import, Some(path)) => format!(
                    "import \"{path}\" cannot be resolved at {}:{}:{}",
                    diagnostic.file, diagnostic.line, diagnostic.column
                ),
                (CueDiagnosticKind::Import, None) => format!(
                    "an import cannot be resolved at {}:{}:{}",
                    diagnostic.file, diagnostic.line, diagnostic.column
                ),
                (CueDiagnosticKind::Syntax, _) => format!(
                    "syntax error at {}:{}:{}",
                    diagnostic.file, diagnostic.line, diagnostic.column
                ),
            },
        )
        .collect()
}

fn check_unique_name(check: &UniquenessCheck<'_>) -> Result<(), CliError> {
    // Object-store state is keyed by package too, so only the target's
    // package can hold a project that would share its state; the SQL
    // backends key without the package and need every package.
    let scope = if matches!(check.state, InfrastructureState::S3(_)) {
        ScanScope::Package(check.target.package())
    } else {
        ScanScope::AllPackages
    };
    let module = module_instances(check.module_root, scope)
        .map_err(|error| unevaluable_instances(check, &error))?;

    // Fail closed when the evaluation did not include the target itself:
    // the loader skipped its directory, so it would skip a duplicate there
    // as well.
    if !module.instances.contains_key(check.target.as_str()) {
        return Err(CliError::config_with_help(
            format!(
                "cannot confirm that project name '{}' is unique in this CUE module: the \
                 module-wide evaluation does not include this project's instance {}",
                check.project_name, check.target
            ),
            skipped_target(&module, check.target)
                .cloned()
                .or_else(|| skipped_by_name(check.target))
                .map_or_else(
                    || {
                        "The module-wide evaluation loads every package with CUE's `./...` \
                         pattern and did not produce this instance. Check that --path names \
                         the project directory and --package the package that declares the \
                         project."
                            .to_string()
                    },
                    |skipped| skipped_help(&skipped),
                ),
        ));
    }

    // Project names are unique in the evaluated package.
    let package = check.target.package();
    let named: Vec<(PathBuf, String)> = module
        .instances
        .iter()
        .filter_map(|(key, summary)| {
            let (directory, instance_package) = key.rsplit_once(':')?;
            (instance_package == package)
                .then(|| summary.name.clone())
                .flatten()
                .map(|name| (PathBuf::from(directory), name))
        })
        .collect();
    let package_duplicates =
        cuenv_core::module::duplicate_project_names(named.iter().map(|(path, name)| {
            NamedProject {
                path: path.as_path(),
                name: name.as_str(),
            }
        }));
    if !package_duplicates.is_empty() {
        return Err(CliError::from(cuenv_core::module::duplicate_names_error(
            &package_duplicates,
        )));
    }
    if matches!(check.state, InfrastructureState::S3(_)) {
        // Object-store state is keyed by package too.
        return Ok(());
    }

    let duplicates: Vec<&str> = module
        .instances
        .iter()
        .filter(|(key, summary)| {
            key.as_str() != check.target.as_str() && summary.shares_state_with(check.project_name)
        })
        .map(|(key, _)| key.as_str())
        .collect();
    if duplicates.is_empty() {
        return Ok(());
    }
    Err(CliError::config_with_help(
        format!(
            "project name '{}' with an `infrastructure` block is also declared by {} in this \
             CUE module; infrastructure state is keyed by module path and project name, so \
             they would share state",
            check.project_name,
            duplicates.join(", ")
        ),
        "Give each project in the module a unique `name`. A directory below a project inherits \
         the project's `name` and `infrastructure`, and cannot declare another `name` in the \
         same package (the two values conflict): put the files of that directory in a \
         different CUE package, or move them out from under the project.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_infrastructure::references::ConfigurationEvaluator as _;

    type TestResult<Success = ()> = Result<Success, Box<dyn std::error::Error>>;

    fn native_fixture(body: &str) -> TestResult<tempfile::TempDir> {
        let directory = tempfile::tempdir()?;
        std::fs::create_dir(directory.path().join("cue.mod"))?;
        std::fs::create_dir(directory.path().join("schema"))?;
        std::fs::write(
            directory.path().join("cue.mod/module.cue"),
            "module: \"example.com/native\"\nlanguage: version: \"v0.18.0\"\n",
        )?;
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        // `infrastructure.cue` and the definitions its state token uses.
        for file in ["infrastructure.cue", "env.cue", "secrets.cue", "policy.cue"] {
            std::fs::copy(
                repository.join("schema").join(file),
                directory.path().join("schema").join(file),
            )?;
        }
        std::fs::write(
            directory.path().join("env.cue"),
            format!(
                r#"package cuenv
import "example.com/native/schema"
name: "native"
infrastructure: schema.#Infrastructure & {{
 state: turso: url: "http://127.0.0.1:8080"
 providers: fake: {{source: "example/fake", path: "/not-started"}}
 {body}
}}
"#
            ),
        )?;
        Ok(directory)
    }

    fn evaluate_native_fixture(
        directory: &Path,
        environment: Option<&str>,
    ) -> Result<Target, CliError> {
        evaluate(TargetRequest {
            path: &directory.to_string_lossy(),
            package: "cuenv",
            name_check: NameCheck::TargetOnly,
            needs: Needs::Configuration,
            environment,
            diagnostics: CueDiagnostics::default(),
        })
    }

    #[test]
    fn separate_infrastructure_retains_project_identity_environment_and_selectors() -> TestResult {
        let directory = native_fixture("")?;
        std::fs::write(
            directory.path().join("env.cue"),
            "package cuenv\nname: \"native\"\nenv: TOKEN: \"project-token\"\n",
        )?;
        std::fs::write(
            directory.path().join(".infrastructure.cue"),
            "package config\ndirectory: \"infra\"\n\"package\": \"infrastructure\"\n",
        )?;
        std::fs::create_dir(directory.path().join("infra"))?;
        std::fs::write(
            directory.path().join("infra/stack.cue"),
            r#"package infrastructure
import "example.com/native/schema"
infrastructure: schema.#Infrastructure & {
 state: turso: url: "http://127.0.0.1:8080"
 providers: fake: {source: "example/fake", path: "/not-started"}
 resources: {
  primary: {type: "fake_plain", outputs: id: type: "string"}
  record: {type: "fake_plain", configuration: name: infrastructure.resources.primary.outputs.id}
 }
}
"#,
        )?;
        std::fs::write(
            directory.path().join("other.cue"),
            "package docs\nname: \"native\"\n",
        )?;
        let target = evaluate_native_fixture(directory.path(), None)?;
        assert_eq!(target.tenant.project(), "native");
        assert_eq!(target.instance.as_str(), ".:cuenv");
        assert!(target.project_environment.is_some());
        assert_eq!(
            target.infrastructure.resources["primary"]
                .output_types
                .get("id"),
            Some(&cuenv_manifest::manifest::InfrastructureOutputType::String)
        );
        assert!(target.infrastructure.resources["record"].configuration["name"].is_null());
        let reference = &target
            .configuration_evaluator
            .as_ref()
            .ok_or("missing evaluator")?
            .references()[0];
        assert_eq!(reference.source.to_string(), "fake_plain.primary");
        assert_eq!(reference.attribute.name(), "id");
        let whole_module = evaluate(TargetRequest {
            path: &directory.path().to_string_lossy(),
            package: "cuenv",
            name_check: NameCheck::WholeModule,
            needs: Needs::Configuration,
            environment: None,
            diagnostics: CueDiagnostics::default(),
        })?;
        assert_eq!(whole_module.instance.as_str(), ".:cuenv");
        Ok(())
    }

    #[test]
    fn separate_infrastructure_rejects_ambiguous_inline_configuration() -> TestResult {
        let directory = native_fixture("")?;
        std::fs::create_dir(directory.path().join("infra"))?;
        std::fs::write(
            directory.path().join(".infrastructure.cue"),
            "package config\ndirectory: \"infra\"\n\"package\": \"infrastructure\"\n",
        )?;
        let result = evaluate_native_fixture(directory.path(), None);
        assert!(
            result
                .err()
                .is_some_and(|error| error.to_string().contains("both inline"))
        );
        Ok(())
    }

    #[test]
    fn locator_for_another_package_does_not_hide_inline_infrastructure() -> TestResult {
        let directory = native_fixture("")?;
        std::fs::write(
            directory.path().join("env.cue"),
            "package cuenv\nname: \"native\"\n",
        )?;
        std::fs::create_dir(directory.path().join("infra"))?;
        std::fs::write(
            directory.path().join(".infrastructure.cue"),
            "package config\ndirectory: \"infra\"\n\"package\": \"infrastructure\"\n",
        )?;
        std::fs::write(
            directory.path().join("operations.cue"),
            r#"package operations
name: "operations"
infrastructure: {
 state: turso: url: "http://127.0.0.1:8080"
 providers: fake: {source: "example/fake", path: "/not-started"}
}
"#,
        )?;
        let target = evaluate(TargetRequest {
            path: &directory.path().to_string_lossy(),
            package: "operations",
            name_check: NameCheck::WholeModule,
            needs: Needs::Configuration,
            environment: None,
            diagnostics: CueDiagnostics::default(),
        })?;
        assert_eq!(target.tenant.project(), "operations");
        assert_eq!(target.instance.as_str(), ".:operations");
        Ok(())
    }

    #[test]
    fn separate_infrastructure_cannot_supply_the_project_environment() -> TestResult {
        let directory = native_fixture("")?;
        std::fs::write(
            directory.path().join("env.cue"),
            "package cuenv\nname: \"native\"\n",
        )?;
        std::fs::create_dir(directory.path().join("infra"))?;
        std::fs::write(
            directory.path().join(".infrastructure.cue"),
            "package config\ndirectory: \"infra\"\n\"package\": \"infrastructure\"\n",
        )?;
        std::fs::write(
            directory.path().join("infra/stack.cue"),
            r#"package infrastructure
env: BAD: "must-not-be-used"
cache: remote: auth: bearerTokenEnv: "BAD_CACHE_TOKEN"
infrastructure: {
 state: turso: url: "http://127.0.0.1:8080"
 providers: fake: {source: "example/fake", path: "/not-started"}
}
"#,
        )?;
        let target = evaluate_native_fixture(directory.path(), None)?;
        assert!(target.project_environment.is_none());
        assert_eq!(target.remote_cache_credential_variables, [] as [String; 0]);
        Ok(())
    }

    #[test]
    fn native_selectors_keep_provenance_and_output_types() -> TestResult {
        use cuenv_manifest::manifest::InfrastructureOutputType;
        let direct = native_fixture(
            r#"resources: {
 primary: {type: "fake_plain", outputs: id: type: "string"}
 record: {type: "fake_plain", configuration: name: infrastructure.resources.primary.outputs.id}
}"#,
        )?;
        let target = evaluate_native_fixture(direct.path(), None)?;
        let evaluator = target
            .configuration_evaluator
            .as_ref()
            .ok_or("missing evaluator")?;
        assert_eq!(evaluator.references().len(), 1);
        assert_eq!(
            evaluator.references()[0].source.to_string(),
            "fake_plain.primary"
        );
        assert_eq!(evaluator.references()[0].attribute.name(), "id");
        let native = target.infrastructure;
        assert!(native.resources["record"].configuration["name"].is_null());
        assert_eq!(
            native.resources["primary"].output_types.get("id"),
            Some(&InfrastructureOutputType::String)
        );
        cuenv_infrastructure::validate_configuration(&native, None)?;
        Ok(())
    }

    #[test]
    fn nested_references_stay_null_until_their_source_is_known() -> TestResult {
        use cuenv_infrastructure::references::{ConfigurationSpecialization, OutputIdentity};
        use cuenv_infrastructure::type_system::Value;

        let directory = native_fixture(
            r#"resources: {
 primary: {type: "fake_plain", outputs: id: type: "string"}
 record: {type: "fake_plain", configuration: outer: inner: {
  token: infrastructure.resources.primary.outputs.id
  label: "unchanged"
 }}
}"#,
        )?;
        let target = evaluate_native_fixture(directory.path(), None)?;
        let evaluator = target
            .configuration_evaluator
            .as_ref()
            .ok_or("missing evaluator")?;
        let reference = evaluator
            .references()
            .first()
            .ok_or("missing reference")?
            .clone();
        assert_eq!(reference.destination.len(), 3);
        assert!(!reference.computed);
        assert!(
            target.infrastructure.resources["record"].configuration["outer"]["inner"]["token"]
                .is_null()
        );

        let sources = BTreeMap::new();
        let unknown = evaluator.specialize(&ConfigurationSpecialization {
            consumer: &reference.consumer,
            sources: &sources,
            deferred: std::slice::from_ref(&reference),
        })?;
        assert_eq!(
            unknown.configuration["outer"]["inner"]["token"],
            serde_json::Value::Null
        );
        assert_eq!(
            unknown.configuration["outer"]["inner"]["label"],
            "unchanged"
        );
        assert_eq!(unknown.unresolved, vec![reference.clone()]);

        // The configuration is read once: editing the source afterwards
        // changes nothing this run plans or applies.
        std::fs::write(
            directory.path().join("env.cue"),
            "package cuenv\ninvalid: _|_\n",
        )?;
        let known = BTreeMap::from([(
            OutputIdentity {
                source: reference.source.clone(),
                attribute: reference.attribute.clone(),
            },
            Value::String("expected".into()),
        )]);
        let filled = evaluator.specialize(&ConfigurationSpecialization {
            consumer: &reference.consumer,
            sources: &known,
            deferred: &[],
        })?;
        assert_eq!(filled.configuration["outer"]["inner"]["token"], "expected");
        assert_eq!(filled.unresolved, Vec::new());
        Ok(())
    }

    #[test]
    fn nested_native_references_connect_both_namespaces_in_named_environments() -> TestResult {
        use cuenv_infrastructure::references::{
            ConfigurationEvaluator, ConfigurationSpecialization, OutputIdentity,
        };
        use cuenv_infrastructure::type_system::Value;

        for environment in [None, Some("dev")] {
            let root = environment.map_or("infrastructure", |_| "infrastructure.environments.dev");
            let configuration = format!(
                r#"
providers: fake: {{source: "example/fake", path: "/not-started"}}
resources: {{
 source: {{type: "fake_plain", outputs: id: type: "string"}}
 consumer: {{type: "fake_plain", configuration: nested: [{{
  managed: {root}.resources.source.outputs.id
  lookup: {root}.data.source.outputs.id
 }}]}}
}}
data: {{
 source: {{type: "fake_lookup", outputs: id: type: "string"}}
 consumer: {{type: "fake_lookup", configuration: nested: [{{
  managed: {root}.resources.source.outputs.id
  lookup: {root}.data.source.outputs.id
 }}]}}
}}"#
            );
            let body = environment.map_or_else(
                || configuration.clone(),
                |_| format!("environments: dev: {{ {configuration} }}"),
            );
            let directory = native_fixture(&body)?;
            let target = evaluate_native_fixture(directory.path(), environment)?;
            let evaluator = target.configuration_evaluator.ok_or("missing evaluator")?;
            assert_eq!(evaluator.references().len(), 4);
            for reference in evaluator.references().iter().step_by(2) {
                let consumer = &reference.consumer;
                let references = evaluator
                    .references()
                    .iter()
                    .filter(|item| &item.consumer == consumer)
                    .cloned()
                    .collect::<Vec<_>>();
                assert_eq!(references.len(), 2);
                let sources = references
                    .iter()
                    .map(|item| {
                        (
                            OutputIdentity {
                                source: item.source.clone(),
                                attribute: item.attribute.clone(),
                            },
                            Value::String(item.source.to_string()),
                        )
                    })
                    .collect::<BTreeMap<_, _>>();
                let result = evaluator.specialize(&ConfigurationSpecialization {
                    consumer,
                    sources: &sources,
                    deferred: &[],
                })?;
                assert_eq!(
                    result.configuration["nested"][0]["managed"],
                    "fake_plain.source"
                );
                assert_eq!(
                    result.configuration["nested"][0]["lookup"],
                    "data.fake_lookup.source"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn native_numeric_fills_preserve_precision_without_changing_json_object_keys() -> TestResult {
        use cuenv_infrastructure::references::{
            ConfigurationEvaluator, ConfigurationSpecialization, OutputIdentity,
        };
        use cuenv_infrastructure::type_system::{Number, Value};

        let directory = native_fixture(
            r#"resources: {
 primary: {type: "fake_plain", outputs: id: type: "number"}
 consumer: {type: "fake_plain", configuration: {
  nested: token: infrastructure.resources.primary.outputs.id
  ordinary: {"$serde_json::private::Number": "42"}
 }}
}"#,
        )?;
        let target = evaluate_native_fixture(directory.path(), None)?;
        let evaluator = target.configuration_evaluator.ok_or("missing evaluator")?;
        let reference = evaluator.references().first().ok_or("missing reference")?;
        let number = "9007199254740993.1234567890123456789";
        let sources = BTreeMap::from([(
            OutputIdentity {
                source: reference.source.clone(),
                attribute: reference.attribute.clone(),
            },
            Value::Number(number.parse::<Number>()?),
        )]);
        let result = evaluator.specialize(&ConfigurationSpecialization {
            consumer: &reference.consumer,
            sources: &sources,
            deferred: &[],
        })?;
        assert_eq!(result.configuration["nested"]["token"], number);
        assert_eq!(
            result.configuration["ordinary"]["$serde_json::private::Number"],
            "42"
        );
        Ok(())
    }

    #[test]
    fn lossy_selected_numbers_fail_closed_but_unselected_numbers_do_not_block() -> TestResult {
        let large = "9007199254740993.1234567890123456789";
        let directory = native_fixture(&format!(
            r#"resources: record: {{type: "fake_plain", configuration: amount: {large}}}"#
        ))?;
        let error = evaluate_native_fixture(directory.path(), None)
            .expect_err("lossy selected number must fail");
        assert!(error.to_string().contains("without losing precision"));
        assert!(!error.to_string().contains(large));

        let directory = native_fixture(&format!(
            r#"environments: {{
 dev: {{providers: fake: {{source: "example/fake", path: "/not-started"}}, resources: record: {{type: "fake_plain", configuration: amount: 1}}}}
 unused: {{providers: fake: {{source: "example/fake", path: "/not-started"}}, resources: record: {{type: "fake_plain", configuration: amount: {large}}}}}
}}"#
        ))?;
        let target = evaluate_native_fixture(directory.path(), Some("dev"))?;
        assert_eq!(
            target.infrastructure.resources["record"].configuration["amount"],
            1
        );
        Ok(())
    }

    #[test]
    fn pre_provider_errors_hide_computed_configuration_keys_and_values() -> TestResult {
        let key = "computed-sensitive-map-key";
        let value = "synthetic-sensitive-value";
        for (body, expected, exit_code) in [
            (
                format!(
                    r#"let secretKey = "{key}"
resources: record: {{type: "fake_plain", configuration: labels: {{"\(secretKey)": 9007199254740993.1234567890123456789}}}}"#
                ),
                "without losing precision",
                2,
            ),
            (
                format!(
                    r#"let secretKey = "{key}"
resources: primary: {{type: "fake_plain", outputs: id: type: "string"}}
providers: fake: configuration: labels: {{"\(secretKey)": infrastructure.resources.primary.outputs.id}}"#
                ),
                "may only set a resource or data source `configuration` argument",
                2,
            ),
            (
                format!(
                    r#"let secretKey = "{key}"
resources: record: {{type: "fake_plain", configuration: labels: {{"\(secretKey)": "{value}" & "different"}}}}"#
                ),
                "the CUE infrastructure configuration could not be evaluated",
                3,
            ),
        ] {
            let directory = native_fixture(&body)?;
            let error = evaluate_native_fixture(directory.path(), None)
                .expect_err("invalid configuration must fail");
            let printed = error.to_string();
            assert_eq!(crate::cli::exit_code_for(&error), exit_code, "{printed}");
            assert!(printed.contains(expected), "{printed}");
            assert!(!printed.contains(key), "{printed}");
            assert!(!printed.contains(value), "{printed}");
            assert!(
                !printed.contains("9007199254740993.1234567890123456789"),
                "{printed}"
            );
        }
        Ok(())
    }

    /// The message and help of an error, as printed.
    fn rendered(error: &CliError) -> String {
        format!("{} {}", error.message(), error.help().unwrap_or_default())
    }

    fn evaluate_with(directory: &Path, diagnostics: CueDiagnostics) -> Result<Target, CliError> {
        evaluate(TargetRequest {
            path: &directory.to_string_lossy(),
            package: "cuenv",
            name_check: NameCheck::TargetOnly,
            needs: Needs::Configuration,
            environment: None,
            diagnostics,
        })
    }

    #[test]
    fn syntax_errors_show_where_the_file_does_not_parse_and_nothing_else() -> TestResult {
        let directory = native_fixture("")?;
        let file = directory.path().join("env.cue");
        let original = std::fs::read_to_string(&file)?;
        std::fs::write(&file, format!("{original}\nbroken: {{\n"))?;
        let error =
            evaluate_native_fixture(directory.path(), None).expect_err("invalid syntax must fail");
        let printed = rendered(&error);
        assert_eq!(crate::cli::exit_code_for(&error), 3);
        assert!(printed.contains("could not be evaluated"), "{printed}");
        assert!(printed.contains("syntax error at env.cue:"), "{printed}");
        assert!(!printed.contains("broken"), "{printed}");
        assert!(printed.contains("--show-diagnostics"), "{printed}");
        Ok(())
    }

    #[test]
    fn a_missing_import_shows_the_package_and_where_it_is_written() -> TestResult {
        let directory = native_fixture("")?;
        let file = directory.path().join("env.cue");
        let original = std::fs::read_to_string(&file)?;
        std::fs::write(
            &file,
            original.replacen(
                "package cuenv\n",
                "package cuenv\nimport missing \"registry.terraform.io/hashicorp/missing\"\n",
                1,
            ),
        )?;
        let error = evaluate_native_fixture(directory.path(), None)
            .expect_err("a missing provider package must fail");
        let printed = rendered(&error);
        assert!(
            printed.contains(
                "import \"registry.terraform.io/hashicorp/missing\" cannot be resolved at env.cue:2:"
            ),
            "{printed}"
        );
        assert!(printed.contains("cuenv sync infrastructure"), "{printed}");
        Ok(())
    }

    #[test]
    fn a_value_conflict_stays_withheld_until_diagnostics_are_requested() -> TestResult {
        let value = "synthetic-conflicting-value";
        let directory = native_fixture(&format!(
            r#"resources: record: {{type: "fake_plain", configuration: name: "{value}" & "different"}}"#
        ))?;
        let withheld = evaluate_with(directory.path(), CueDiagnostics::Withheld)
            .expect_err("a conflict must fail");
        let printed = rendered(&withheld);
        assert!(!printed.contains(value), "{printed}");
        assert!(!printed.contains("syntax error"), "{printed}");
        assert!(printed.contains("--show-diagnostics"), "{printed}");
        let shown = evaluate_with(directory.path(), CueDiagnostics::Shown)
            .expect_err("a conflict must fail");
        assert!(rendered(&shown).contains(value), "{}", rendered(&shown));
        Ok(())
    }

    #[test]
    fn project_decoding_hides_computed_environment_keys_and_values() -> TestResult {
        let directory = native_fixture("")?;
        let file = directory.path().join("env.cue");
        let original = std::fs::read_to_string(&file)?;
        std::fs::write(
            &file,
            format!(
                r#"{original}
let secretKey = "SYNTHETIC_PRIVATE_KEY"
env: "\(secretKey)": {{value: "ordinary", policies: [{{allowInfrastructure: ["synthetic-sensitive-value"]}}]}}
"#
            ),
        )?;
        let error =
            evaluate_native_fixture(directory.path(), None).expect_err("invalid env must fail");
        let printed = error.to_string();
        assert_eq!(crate::cli::exit_code_for(&error), 2);
        assert!(printed.contains("`env`"), "{printed}");
        assert!(!printed.contains("SYNTHETIC_PRIVATE_KEY"), "{printed}");
        assert!(!printed.contains("synthetic-sensitive-value"), "{printed}");
        Ok(())
    }

    #[test]
    fn infrastructure_decoding_hides_untyped_invalid_values() -> TestResult {
        let directory = native_fixture("")?;
        std::fs::write(
            directory.path().join("env.cue"),
            r#"package cuenv
name: "native"
infrastructure: {
 state: turso: url: "http://127.0.0.1:8080"
 providerEnvironment: "synthetic-sensitive-value"
 providers: fake: {source: "example/fake", path: "/not-started"}
 resources: record: {type: "fake_plain", configuration: name: "ordinary"}
}
"#,
        )?;
        let error = evaluate_native_fixture(directory.path(), None)
            .expect_err("invalid infrastructure must fail");
        let printed = error.to_string();
        assert_eq!(crate::cli::exit_code_for(&error), 2);
        assert!(
            printed.contains("invalid `infrastructure` configuration"),
            "{printed}"
        );
        assert!(!printed.contains("synthetic-sensitive-value"), "{printed}");
        Ok(())
    }

    #[test]
    fn missing_package_retains_explicit_configuration_error() -> TestResult {
        let directory = native_fixture("")?;
        std::fs::remove_file(directory.path().join("env.cue"))?;
        let error =
            evaluate_native_fixture(directory.path(), None).expect_err("missing package must fail");
        assert_eq!(crate::cli::exit_code_for(&error), 2);
        assert!(
            error
                .to_string()
                .contains("No env.cue files declaring package 'cuenv'"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn uniqueness_scan_hides_computed_keys_and_conflicting_values() -> TestResult {
        let directory = native_fixture(
            r#"resources: record: {type: "fake_plain", configuration: name: "ordinary"}"#,
        )?;
        let sibling = directory.path().join("sibling");
        std::fs::create_dir(&sibling)?;
        std::fs::write(
            sibling.join("env.cue"),
            r#"package other
import "example.com/native/schema"
name: "sibling"
infrastructure: schema.#Infrastructure & {
 let secretKey = "sibling-sensitive-key"
 state: turso: url: "http://127.0.0.1:8080"
 providers: fake: {source: "example/fake", path: "/not-started"}
 resources: record: {type: "fake_plain", configuration: labels: {"\(secretKey)": "sibling-sensitive-value" & "different"}}
}
"#,
        )?;
        let error = evaluate(TargetRequest {
            path: &directory.path().to_string_lossy(),
            package: "cuenv",
            name_check: NameCheck::WholeModule,
            needs: Needs::Configuration,
            environment: None,
            diagnostics: CueDiagnostics::default(),
        })
        .expect_err("invalid sibling must prevent a uniqueness check");
        let printed = error.to_string();
        assert_eq!(crate::cli::exit_code_for(&error), 3);
        assert!(printed.contains("unique"), "{printed}");
        assert!(!printed.contains("sibling-sensitive-key"), "{printed}");
        assert!(!printed.contains("sibling-sensitive-value"), "{printed}");
        let printed = rendered(&error);
        assert!(printed.contains("sibling (package other)"), "{printed}");
        assert!(!printed.contains("sibling-sensitive-key"), "{printed}");
        assert!(!printed.contains("sibling-sensitive-value"), "{printed}");
        Ok(())
    }

    /// A sibling instance of another package that does not evaluate.
    fn add_broken_sibling(directory: &Path) -> TestResult {
        let sibling = directory.join("sibling");
        std::fs::create_dir(&sibling)?;
        std::fs::write(
            sibling.join("env.cue"),
            "package other\nname: \"sibling\"\nvalue: \"one\" & \"two\"\n",
        )?;
        Ok(())
    }

    #[test]
    fn an_unresolved_provider_import_in_another_instance_says_to_sync() -> TestResult {
        let directory = native_fixture("")?;
        let sibling = directory.path().join("sibling");
        std::fs::create_dir(&sibling)?;
        std::fs::write(
            sibling.join("env.cue"),
            "package other\nimport \"registry.terraform.io/hashicorp/random\"\nname: \"sibling\"\nx: random.y\n",
        )?;
        let error = evaluate(TargetRequest {
            path: &directory.path().to_string_lossy(),
            package: "cuenv",
            name_check: NameCheck::WholeModule,
            needs: Needs::Configuration,
            environment: None,
            diagnostics: CueDiagnostics::default(),
        })
        .expect_err("an unresolved import must prevent a uniqueness check");
        let printed = rendered(&error);
        assert!(printed.contains("sibling (package other)"), "{printed}");
        assert!(printed.contains("cuenv sync infrastructure"), "{printed}");
        assert!(
            printed.contains("sibling/env.cue:2:"),
            "the import's position is shown: {printed}"
        );
        Ok(())
    }

    #[test]
    fn object_store_state_is_not_blocked_by_a_broken_instance_of_another_package() -> TestResult {
        let directory = native_fixture("")?;
        let file = directory.path().join("env.cue");
        let original = std::fs::read_to_string(&file)?;
        std::fs::write(
            &file,
            original.replace(
                r#"state: turso: url: "http://127.0.0.1:8080""#,
                r#"state: s3: {
  bucket: "state"
  region: "auto"
  endpoint: "https://example.r2.cloudflarestorage.com"
  accessKeyId: "id"
  secretAccessKey: "secret"
 }"#,
            ),
        )?;
        add_broken_sibling(directory.path())?;
        let request = TargetRequest {
            path: &directory.path().to_string_lossy(),
            package: "cuenv",
            name_check: NameCheck::WholeModule,
            needs: Needs::Configuration,
            environment: None,
            diagnostics: CueDiagnostics::default(),
        };
        evaluate(request)?;
        // The turso state of the same project does need every package.
        std::fs::write(&file, original)?;
        let error = evaluate(request).expect_err("shared state needs every package");
        assert!(
            rendered(&error).contains("sibling (package other)"),
            "{}",
            rendered(&error)
        );
        Ok(())
    }

    #[test]
    fn locator_cue_errors_hide_conflicting_values() -> TestResult {
        let directory = native_fixture("")?;
        std::fs::write(
            directory.path().join(".infrastructure.cue"),
            r#"package cuenv
directory: "locator-sensitive-value" & "different"
"package": "infrastructure"
"#,
        )?;
        let error =
            evaluate_native_fixture(directory.path(), None).expect_err("invalid locator must fail");
        assert_eq!(crate::cli::exit_code_for(&error), 2);
        assert!(error.to_string().contains(".infrastructure.cue"));
        assert!(!error.to_string().contains("locator-sensitive-value"));
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER"]
    async fn nested_native_reference_plans_and_applies_with_fake_provider() -> TestResult {
        use cuenv_infrastructure::type_system::Value;
        use cuenv_infrastructure::{
            ApplyContext, Cancellation, EngineOptions, EngineSetup, InfrastructureEngine,
            MemoryStateStore, PlanMode, StateStore,
        };

        let provider = std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?;
        let directory = native_fixture(
            r#"resources: {
 producer: {type: "fake_token_source", outputs: token: type: "string", configuration: name: "native"}
 consumer: {type: "fake_token_consumer", configuration: config: {
  token: infrastructure.resources.producer.outputs.token
  label: "ordinary-sibling"
 }}
}"#,
        )?;
        let file = directory.path().join("env.cue");
        let original = std::fs::read_to_string(&file)?;
        std::fs::write(
            &file,
            original.replace(
                "\"/not-started\"",
                &format!(
                    "{}, configuration: directory: {}",
                    serde_json::to_string(&provider)?,
                    serde_json::to_string(directory.path())?
                ),
            ),
        )?;
        let target = evaluate_native_fixture(directory.path(), None)?;
        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        store.migrate().await?;
        let mut engine = InfrastructureEngine::new(EngineSetup {
            tenant: target.tenant.clone(),
            store: Arc::clone(&store),
            infrastructure: target.infrastructure,
            options: EngineOptions {
                project_directory: directory.path().to_path_buf(),
                plugin_cache_directory: None,
                withheld_environment_variables: Vec::new(),
                provider_environment_variables: BTreeMap::new(),
                unrecorded_directory: Some(directory.path().join("unrecorded")),
                cancellation: Cancellation::default(),
                locked_providers: BTreeMap::new(),
            },
        });
        engine.set_configuration_evaluator(
            target.configuration_evaluator.ok_or("missing evaluator")?,
        );
        let lock = store
            .lock(&target.tenant, "native nested reference test")
            .await?;
        let plan = engine.plan(PlanMode::Apply).await?;
        let source_index = plan
            .changes
            .iter()
            .position(|change| change.address.name == "producer")
            .ok_or("source not planned")?;
        let consumer_index = plan
            .changes
            .iter()
            .position(|change| change.address.name == "consumer")
            .ok_or("consumer not planned")?;
        assert!(source_index < consumer_index);
        let consumer = &plan.changes[consumer_index];
        assert_eq!(consumer.sensitive, ["config"]);
        let Value::Object(after) = &consumer.after else {
            return Err("consumer plan is not an object".into());
        };
        let Some(Value::Object(config)) = after.get("config") else {
            return Err("missing nested config".into());
        };
        assert_eq!(config.get("token"), Some(&Value::Unknown));
        assert!(cuenv_infrastructure::render_plan(&plan).contains("config = (sensitive)"));
        engine
            .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
            .await?;
        let records = store.list(&target.tenant).await?;
        let source = records
            .iter()
            .find(|record| record.address.name == "producer")
            .ok_or("source not recorded")?;
        let consumer = records
            .iter()
            .find(|record| record.address.name == "consumer")
            .ok_or("consumer not recorded")?;
        assert_eq!(consumer.state["config"]["token"], source.state["token"]);
        assert_eq!(consumer.dependencies, ["fake_token_source.producer"]);
        assert_eq!(consumer.sensitive_attributes, ["config"]);
        let token = source.state["token"].as_str().ok_or("missing token")?;
        assert!(!cuenv_events::redact(token).contains(token));
        store.unlock(&target.tenant, &lock).await?;
        engine.shutdown().await;
        Ok(())
    }

    #[test]
    fn native_data_selectors_lower_both_consumer_namespaces_without_name_collisions() -> TestResult
    {
        use cuenv_manifest::manifest::InfrastructureOutputType;

        for environment in [None, Some("dev")] {
            let root = environment.map_or_else(
                || "infrastructure".to_string(),
                |name| format!("infrastructure.environments.{name}"),
            );
            let configuration = format!(
                r#"providers: fake: {{source: "example/fake", path: "/not-started"}}
resources: {{
 primary: {{type: "fake_plain", outputs: id: type: "string"}}
 unused: {{type: "fake_plain", outputs: unused: type: "bool"}}
 record: {{type: "fake_plain", configuration: {{
  managed: {root}.resources.primary.outputs.id
  lookup: {root}.data.primary.outputs.id
 }}}}
}}
data: {{
 primary: {{type: "fake_lookup", outputs: id: type: "number"}}
 unused: {{type: "fake_lookup", outputs: unused: type: "bool"}}
 record: {{type: "fake_lookup", configuration: {{
  managed: {root}.resources.primary.outputs.id
  lookup: {root}.data.primary.outputs.id
 }}}}
}}"#
            );
            let body = environment.map_or_else(
                || configuration.clone(),
                |name| format!("environments: {name}: {{ {configuration} }}"),
            );
            let directory = native_fixture(&body)?;
            let infrastructure =
                evaluate_native_fixture(directory.path(), environment)?.infrastructure;
            for consumer in [
                &infrastructure.resources["record"],
                &infrastructure.data["record"],
            ] {
                assert!(consumer.configuration["managed"].is_null());
                assert!(consumer.configuration["lookup"].is_null());
            }
            assert_eq!(
                infrastructure.resources["primary"].output_types["id"],
                InfrastructureOutputType::String
            );
            assert_eq!(
                infrastructure.data["primary"].output_types["id"],
                InfrastructureOutputType::Number
            );
            let serialized = serde_json::to_value(infrastructure)?;
            for namespace in ["resources", "data"] {
                for name in ["primary", "unused"] {
                    assert!(serialized[namespace][name].get("outputs").is_none());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn native_data_selectors_support_aliases_and_quoted_labels() -> TestResult {
        let directory = native_fixture(
            r#"let alias = infrastructure.data["source-key"].outputs["_id"]
_fieldAlias: infrastructure.data["source-key"].outputs["_id"]
data: {
 "source-key": {type: "fake_lookup", outputs: "_id": type: "string"}
 record: {type: "fake_lookup", configuration: {
  viaLet: alias
  viaField: _fieldAlias
  "_argument": infrastructure.data["source-key"].outputs["_id"]
 }}
}"#,
        )?;
        let target = evaluate_native_fixture(directory.path(), None)?;
        for value in target.infrastructure.data["record"].configuration.values() {
            assert!(value.is_null());
        }
        let references = target
            .configuration_evaluator
            .as_ref()
            .ok_or("missing evaluator")?
            .references();
        assert_eq!(references.len(), 3);
        for reference in references {
            assert_eq!(reference.source.to_string(), "data.fake_lookup.source-key");
            assert_eq!(reference.attribute.name(), "_id");
        }
        Ok(())
    }

    #[test]
    fn native_data_selectors_reject_cross_environment_and_top_level_references() -> TestResult {
        for (environment, consumer_root, producer_root) in [
            (Some("dev"), "environments.dev.", ""),
            (Some("dev"), "environments.dev.", "environments.prod."),
            (None, "", "environments.dev."),
        ] {
            for producer_namespace in ["resources", "data"] {
                for consumer_namespace in ["resources", "data"] {
                    let producer_fields = producer_root.replace('.', ": ");
                    let consumer_fields = consumer_root.replace('.', ": ");
                    let directory = native_fixture(&format!(
                        r#"{producer_fields}{producer_namespace}: primary: {{type: "fake_plain", outputs: id: type: "string"}}
environments: {{
 dev: providers: fake: {{source: "example/fake", path: "/not-started"}}
 prod: providers: fake: {{source: "example/fake", path: "/not-started"}}
}}
{consumer_fields}{consumer_namespace}: record: {{type: "fake_plain", configuration: name: infrastructure.{producer_root}{producer_namespace}.primary.outputs.id}}"#
                    ))?;
                    let error = evaluate_native_fixture(directory.path(), environment).unwrap_err();
                    assert!(
                        error.to_string().contains("another environment"),
                        "{producer_root}{producer_namespace} -> {consumer_root}{consumer_namespace}: {error}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn data_only_top_level_and_named_environments_are_complete_separate_configurations()
    -> TestResult {
        let directory = native_fixture(
            r#"data: top: {type: "fake_lookup", configuration: name: "top"}
environments: {
 dev: {
  providers: fake: {source: "example/fake", path: "/not-started"}
  data: selected: {type: "fake_lookup", configuration: name: "dev"}
 }
 unused: {
  providers: fake: {source: "example/fake", path: "/not-started"}
  data: other: {type: "fake_lookup", configuration: name: "unused"}
 }
}"#,
        )?;
        let top = evaluate_native_fixture(directory.path(), None)?;
        assert!(top.infrastructure.resources.is_empty());
        assert_eq!(top.infrastructure.data.len(), 1);
        assert_eq!(top.infrastructure.data["top"].configuration["name"], "top");
        assert_eq!(top.top_level.resources, 0);
        assert_eq!(top.top_level.data_sources, 1);
        let selected = evaluate_native_fixture(directory.path(), Some("dev"))?;
        assert_eq!(selected.infrastructure.data.len(), 1);
        assert_eq!(
            selected.infrastructure.data["selected"].configuration["name"],
            "dev"
        );
        assert_eq!(selected.top_level, top.top_level);
        Ok(())
    }

    #[test]
    fn state_only_commands_keep_the_migration_target() -> TestResult {
        let directory = native_fixture(
            r#"migrateStateTo: s3: {
 bucket: "state"
 region: "auto"
 endpoint: "https://example.r2.cloudflarestorage.com"
 accessKeyId: "id"
 secretAccessKey: "secret"
}"#,
        )?;
        let state = evaluate(TargetRequest {
            path: &directory.path().to_string_lossy(),
            package: "cuenv",
            name_check: NameCheck::TargetOnly,
            needs: Needs::StateOnly,
            environment: None,
            diagnostics: CueDiagnostics::default(),
        })?;
        assert!(matches!(
            state.infrastructure.migrate_state_to,
            Some(InfrastructureState::S3(_))
        ));
        Ok(())
    }

    #[test]
    fn configuration_must_be_concrete_but_state_only_commands_do_not_require_it() -> TestResult {
        let directory = native_fixture(
            r#"data: incomplete: {type: "fake_lookup", configuration: name: string}
environments: dev: {
 providers: fake: {source: "example/fake", path: "/not-started"}
 data: complete: {type: "fake_lookup", configuration: name: "dev"}
}"#,
        )?;
        // Plain `cue export` rejects the project, whichever environment is selected.
        assert!(evaluate_native_fixture(directory.path(), None).is_err());
        assert!(evaluate_native_fixture(directory.path(), Some("dev")).is_err());
        let state = evaluate(TargetRequest {
            path: &directory.path().to_string_lossy(),
            package: "cuenv",
            name_check: NameCheck::TargetOnly,
            needs: Needs::StateOnly,
            environment: None,
            diagnostics: CueDiagnostics::default(),
        })?;
        assert!(state.infrastructure.data.is_empty());
        assert_eq!(state.top_level.data_sources, 1);
        Ok(())
    }

    #[test]
    fn invalid_data_output_references_fail_before_external_side_effects() -> TestResult {
        for body in [
            r#"data: {primary: {type: "fake_lookup", outputs: id: type: "string"}, record: {type: "fake_lookup", configuration: name: infrastructure.data.missing.outputs.id}}"#,
            r#"data: {primary: {type: "fake_lookup", outputs: id: string & =~"^prefix"}, record: {type: "fake_lookup", configuration: name: infrastructure.data.primary.outputs.id}}"#,
            r#"data: {primary: {type: "fake_lookup", outputs: id: *"default" | string}, record: {type: "fake_lookup", configuration: name: infrastructure.data.primary.outputs.id}}"#,
            r#"data: {primary: {type: "fake_lookup", outputs: ids: [...string]}, record: {type: "fake_lookup", configuration: names: infrastructure.data.primary.outputs.ids}}"#,
            r#"data: primary: {type: "fake_lookup", outputs: id: type: "string"}
providers: fake: configuration: name: infrastructure.data.primary.outputs.id"#,
        ] {
            let directory = native_fixture(body)?;
            assert!(
                evaluate_native_fixture(directory.path(), None).is_err(),
                "{body}"
            );
        }
        Ok(())
    }

    #[test]
    fn native_selectors_support_aliases_conjunctions_and_quoted_labels() -> TestResult {
        let directory = native_fixture(
            r#"let alias = infrastructure.resources["source-key"].outputs["_id"]
 _fieldAlias: infrastructure.resources["source-key"].outputs["_id"]
 resources: {
 "source-key": {type: "fake_plain", outputs: {"_id": type: "string", "true": type: "string"}}
 record: {type: "fake_plain", configuration: {
  direct: infrastructure.resources["source-key"].outputs["_id"]
  viaLet: alias
  viaField: _fieldAlias
  typed: infrastructure.resources["source-key"].outputs["_id"] & {type: "string"}
  "_argument": infrastructure.resources["source-key"].outputs["_id"]
  "true": infrastructure.resources["source-key"].outputs["true"]
 }}
}"#,
        )?;
        let target = evaluate_native_fixture(directory.path(), None)?;
        for (name, value) in &target.infrastructure.resources["record"].configuration {
            assert!(value.is_null(), "{name}");
        }
        let references = target
            .configuration_evaluator
            .as_ref()
            .ok_or("missing evaluator")?
            .references();
        assert_eq!(references.len(), 6);
        for reference in references {
            assert_eq!(reference.source.to_string(), "fake_plain.source-key");
            assert!(matches!(reference.attribute.name(), "_id" | "true"));
        }
        Ok(())
    }

    #[test]
    fn ordinary_labels_named_outputs_remain_ordinary_references() -> TestResult {
        let directory = native_fixture(
            r#"resources: {
 outputs: {type: "fake_plain", configuration: name: "literal"}
 record: {type: "fake_plain", configuration: outputs: infrastructure.resources.outputs.configuration.name}
}"#,
        )?;
        let configuration = evaluate_native_fixture(directory.path(), None)?.infrastructure;
        assert_eq!(
            configuration.resources["record"].configuration["outputs"],
            "literal"
        );
        Ok(())
    }

    #[test]
    fn narrowed_outputs_cannot_control_project_identity_or_provider_configuration() -> TestResult {
        let directory = native_fixture(
            r#"resources: primary: {type: "fake_plain", outputs: id: type: "string"}"#,
        )?;
        let file = directory.path().join("env.cue");
        let original = std::fs::read_to_string(&file)?;
        std::fs::write(
            &file,
            original.replace(
                "name: \"native\"",
                "name: infrastructure.resources.primary.outputs.id & \"native\"",
            ),
        )?;
        assert!(evaluate_native_fixture(directory.path(), None).is_err());

        std::fs::write(&file, original.replace(
            "providers: fake: {source:",
            "providers: fake: {configuration: name: infrastructure.resources.primary.outputs.id & \"literal\", source:",
        ))?;
        assert!(evaluate_native_fixture(directory.path(), None).is_err());

        let directory = native_fixture(
            r#"resources: primary: {type: "fake_plain", outputs: id: type: "string"}
providerEnvironment: infrastructure.resources.primary.outputs.id"#,
        )?;
        assert!(evaluate_native_fixture(directory.path(), None).is_err());

        let directory = native_fixture(
            r#"resources: primary: {type: "fake_plain", outputs: id: type: "string"}
workflows: apply: environment: infrastructure.resources.primary.outputs.id & "production""#,
        )?;
        assert!(evaluate_native_fixture(directory.path(), None).is_err());
        Ok(())
    }

    #[test]
    fn an_environment_cannot_read_another_environments_outputs() -> TestResult {
        let directory = native_fixture(
            r#"environments: {
 dev: {providers: fake: {source: "example/fake", path: "/not-started"}, resources: record: {type: "fake_plain", configuration: name: "literal"}}
 unused: {
  providers: fake: {source: "example/fake", path: "/not-started"}
  resources: primary: {type: "fake_plain", outputs: id: type: "string"}
 }
}"#,
        )?;
        evaluate_native_fixture(directory.path(), Some("dev"))?;
        let file = directory.path().join("env.cue");
        let original = std::fs::read_to_string(&file)?;
        std::fs::write(
            &file,
            original.replace(
                r#"configuration: name: "literal""#,
                "configuration: name: infrastructure.environments.unused.resources.primary.outputs.id",
            ),
        )?;
        let error = evaluate_native_fixture(directory.path(), Some("dev"))
            .err()
            .ok_or("a reference to another environment was accepted")?;
        assert!(error.to_string().contains("another environment"), "{error}");
        Ok(())
    }

    #[test]
    fn inactive_top_level_resources_can_reference_inactive_top_level_data() -> TestResult {
        let directory = native_fixture(
            r#"data: lookup: {type: "fake_lookup", outputs: id: type: "string"}
resources: unused: {type: "fake_plain", configuration: name: infrastructure.data.lookup.outputs.id}
environments: dev: {
 providers: fake: {source: "example/fake", path: "/not-started"}
 resources: record: {type: "fake_plain", configuration: name: "literal"}
}"#,
        )?;
        let target = evaluate_native_fixture(directory.path(), Some("dev"))?;
        assert_eq!(
            target.infrastructure.resources["record"].configuration["name"],
            "literal"
        );
        Ok(())
    }

    #[test]
    fn native_selectors_use_only_the_selected_environment() -> TestResult {
        let directory = native_fixture(
            r#"environments: "outputs": {
 providers: fake: {source: "example/fake", path: "/not-started"}
 resources: {
 primary: {type: "fake_plain", outputs: id: type: "string"}
 record: {type: "fake_plain", configuration: name: infrastructure.environments.outputs.resources.primary.outputs.id}
 }
}
environments: unused: providers: fake: {source: "example/fake", path: "/not-started"}"#,
        )?;
        let configuration =
            evaluate_native_fixture(directory.path(), Some("outputs"))?.infrastructure;
        assert!(configuration.resources["record"].configuration["name"].is_null());
        Ok(())
    }

    #[test]
    fn ordinary_defaulted_structs_are_preserved() -> TestResult {
        let directory = native_fixture(
            r#"resources: record: {type: "fake_plain", configuration: name: *{} | {field: string, another: int}}"#,
        )?;
        let configuration = evaluate_native_fixture(directory.path(), None)?.infrastructure;
        assert_eq!(
            configuration.resources["record"].configuration["name"],
            serde_json::json!({})
        );
        let directory = native_fixture(
            r#"resources: record: {type: "fake_plain", configuration: {names: *[] | [for value in [{name: "literal"}] {value.name}], chain: *[] | [for item in [1] let alias = item {value: alias}]}}"#,
        )?;
        let configuration = evaluate_native_fixture(directory.path(), None)?.infrastructure;
        assert_eq!(
            configuration.resources["record"].configuration["names"],
            serde_json::json!([])
        );
        assert_eq!(
            configuration.resources["record"].configuration["chain"],
            serde_json::json!([])
        );
        Ok(())
    }

    #[test]
    fn invalid_output_references_fail_before_external_side_effects() -> TestResult {
        for body in [
            r#"resources: {primary: {type: "fake_plain", outputs: id: type: "string"}, record: {type: "fake_plain", configuration: name: infrastructure.resources.missing.outputs.id}}"#,
            r#"resources: {primary: {type: "fake_plain", outputs: id: string & =~"^prefix"}, record: {type: "fake_plain", configuration: name: infrastructure.resources.primary.outputs.id}}"#,
            r#"resources: {primary: {type: "fake_plain", outputs: id: number & >0}, record: {type: "fake_plain", configuration: name: infrastructure.resources.primary.outputs.id}}"#,
            r#"resources: {primary: {type: "fake_plain", outputs: id: *"default" | string}, record: {type: "fake_plain", configuration: name: infrastructure.resources.primary.outputs.id}}"#,
            // An output has no value in CUE: it cannot be narrowed, compared,
            // interpolated or computed with.
            r#"resources: {primary: {type: "fake_plain", outputs: id: type: "string"}, record: {type: "fake_plain", configuration: name: infrastructure.resources.primary.outputs.id & "literal"}}"#,
            r#"resources: {primary: {type: "fake_plain", outputs: id: type: "string"}, record: {type: "fake_plain", configuration: name: "prefix-\(infrastructure.resources.primary.outputs.id)"}}"#,
            r#"resources: {primary: {type: "fake_plain", outputs: id: type: "number"}, record: {type: "fake_plain", configuration: name: infrastructure.resources.primary.outputs.id + 1}}"#,
            r#"data: {primary: {type: "fake_lookup", outputs: id: type: "string"}, record: {type: "fake_lookup", configuration: name: "prefix-\(infrastructure.data.primary.outputs.id)"}}"#,
            r#"resources: {primary: {type: "fake_plain", outputs: id: type: "string"}, record: {type: "fake_plain", configuration: {name: "n", if (infrastructure.resources.primary.outputs.id & "ok") == "ok" {extra: "e"}}}}"#,
            // A string that carries an encoded reference is refused.
            r#"import "encoding/json"
resources: {primary: {type: "fake_plain", outputs: id: type: "string"}, record: {type: "fake_plain", configuration: name: json.Marshal(infrastructure.resources.primary.outputs.id)}}"#,
            // A list output is read through #Select, never whole.
            r#"resources: {primary: {type: "fake_plain", outputs: ids: type: "list"}, record: {type: "fake_plain", configuration: names: infrastructure.resources.primary.outputs.ids}}"#,
            r#"resources: {primary: {type: "fake_plain", outputs: id: type: "string"}, record: {type: "fake_plain", configuration: {name: infrastructure.resources.primary.outputs.id, missing!: string}}}"#,
            r#"resources: {primary: {type: "fake_plain", outputs: id: type: "string"}, record: {type: "fake_plain", configuration: {name: infrastructure.resources.primary.outputs.id, unknown: string}}}"#,
            r#"providers: fake: configuration: name: infrastructure.resources.primary.outputs.id
resources: primary: {type: "fake_plain", outputs: id: type: "string"}"#,
        ] {
            let directory = native_fixture(body)?;
            assert!(
                evaluate_native_fixture(directory.path(), None).is_err(),
                "{body}"
            );
        }
        Ok(())
    }

    #[test]
    fn functions_compute_values_from_outputs_at_plan_time() -> TestResult {
        use cuenv_infrastructure::references::{ConfigurationSpecialization, OutputIdentity};
        use cuenv_infrastructure::type_system::{Number, Value};

        let directory = native_fixture(
            r#"resources: {
 primary: {type: "fake_plain", outputs: {id: type: "string", size: type: "number", tags: type: "list"}}
 record: {type: "fake_plain", configuration: {
  name: schema.#Format & {parts: ["prefix-", infrastructure.resources.primary.outputs.id, "-", infrastructure.resources.primary.outputs.size]}
  digest: schema.#Sha256 & {of: infrastructure.resources.primary.outputs.id}
  first: schema.#Select & {from: infrastructure.resources.primary.outputs.tags, path: [0], type: "string"}
 }}
}"#,
        )?;
        let target = evaluate_native_fixture(directory.path(), None)?;
        let evaluator = target
            .configuration_evaluator
            .as_ref()
            .ok_or("missing evaluator")?;
        let computed = evaluator
            .references()
            .iter()
            .filter(|reference| reference.computed)
            .count();
        assert_eq!(computed, 3, "format reads two sources, sha256 one");
        let consumer = evaluator
            .references()
            .first()
            .ok_or("missing reference")?
            .consumer
            .clone();
        let source = evaluator.references()[0].source.clone();
        let output = |name: &str| OutputIdentity {
            source: source.clone(),
            attribute: cuenv_infrastructure::references::OutputPath::attribute(name),
        };
        let tags = evaluator
            .references()
            .iter()
            .find(|reference| reference.attribute.name() == "tags")
            .ok_or("missing select reference")?;
        let sources = BTreeMap::from([
            (output("id"), Value::String("abc".into())),
            (output("size"), Value::Number("12".parse::<Number>()?)),
            (
                OutputIdentity {
                    source: tags.source.clone(),
                    attribute: tags.attribute.clone(),
                },
                Value::String("first-tag".into()),
            ),
        ]);
        let result = evaluator.specialize(&ConfigurationSpecialization {
            consumer: &consumer,
            sources: &sources,
            deferred: &[],
        })?;
        assert_eq!(result.configuration["name"], "prefix-abc-12");
        assert_eq!(
            result.configuration["digest"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(result.configuration["first"], "first-tag");
        Ok(())
    }

    #[test]
    fn keys_normalize_like_instances() {
        assert_eq!(normalized_key("./app:cuenv"), "app:cuenv");
        assert_eq!(normalized_key(".:cuenv"), ".:cuenv");
        assert_eq!(normalized_key("broken"), "broken");
    }

    #[test]
    fn the_skipped_directory_holding_the_target_explains_it() {
        let module = ModuleInstances {
            instances: BTreeMap::new(),
            skipped: vec![
                SkippedDirectory {
                    path: "deploy/_staging".to_string(),
                    reason: SkippedReason::Underscore,
                },
                SkippedDirectory {
                    path: "deploy/_stag".to_string(),
                    reason: SkippedReason::Underscore,
                },
            ],
        };
        let inside = ProjectInstance::try_new("deploy/_staging/app", "cuenv").unwrap();
        let skipped = skipped_target(&module, &inside).unwrap();
        assert_eq!(skipped.path, "deploy/_staging");
        let help = skipped_help(skipped);
        assert!(help.contains("'deploy/_staging' starts with '_'"), "{help}");

        let exact = ProjectInstance::try_new("deploy/_stag", "cuenv").unwrap();
        assert_eq!(
            skipped_target(&module, &exact).unwrap().path,
            "deploy/_stag"
        );

        let elsewhere = ProjectInstance::try_new("deploy/app", "cuenv").unwrap();
        assert!(skipped_target(&module, &elsewhere).is_none());
    }
}
