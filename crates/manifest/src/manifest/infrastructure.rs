use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, HashMap};

use crate::environment::EnvValue;

// ============================================================================
// Infrastructure as Code Types
// ============================================================================

/// Infrastructure managed through Terraform provider plugins.
///
/// Based on `#Infrastructure` in schema/infrastructure.cue.
///
/// Every infrastructure type rejects unknown fields. The schema closes these
/// definitions too, but a project that does not unify with `#Project` (or a
/// caller that builds the JSON itself) would otherwise have a misspelled
/// field silently ignored: `resource:` for `resources:` would read as "no
/// resources" and plan the deletion of everything. Hidden fields, definitions
/// and `let` bindings are never exported, so they are unaffected.
///
/// The top-level `providers`, `resources` and `provider_environment` are the
/// configuration used when no environment is selected. Use
/// [`Infrastructure::select`] to decode a project's raw `infrastructure`
/// value for the environment a command runs against.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Infrastructure {
    /// Where managed resource state is stored. One database serves the
    /// top-level configuration and every named environment.
    pub state: InfrastructureState,

    /// Where `cuenv infrastructure state migrate` copies the state to. While
    /// it is set, `plan` and `apply` warn that a migration is under way.
    #[serde(
        default,
        rename = "migrateStateTo",
        skip_serializing_if = "Option::is_none"
    )]
    pub migrate_state_to: Option<InfrastructureState>,

    /// Provider plugins, keyed by local provider name (for example `random`).
    #[serde(default)]
    pub providers: BTreeMap<String, InfrastructureProvider>,

    /// Managed resources, keyed by resource name.
    #[serde(default)]
    pub resources: BTreeMap<String, ManagedResourceDeclaration>,

    /// Read-only provider data sources; their results are never stored in state.
    #[serde(default)]
    pub data: BTreeMap<String, DataSourceDeclaration>,

    /// Ephemeral resources: values that exist only while a run needs them and
    /// reach nothing but write-only arguments and other ephemeral resources.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ephemeral: BTreeMap<String, EphemeralResourceDeclaration>,

    /// The variables of `vars` that providers receive, pulled by name. A
    /// scoped value is selected with the selected environment and the
    /// contexts active for the infrastructure action.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, EnvValue>,

    /// What provider processes inherit from the cuenv process environment.
    #[serde(default, rename = "providerEnvironment")]
    pub provider_environment: ProviderEnvironment,

    /// Complete provider and resource sets selected with `--env`.
    #[serde(default)]
    pub environments: BTreeMap<String, InfrastructureConfiguration>,

    /// CI workflows that `cuenv sync ci` emits for this infrastructure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflows: Option<InfrastructureWorkflows>,

    /// The exported `state` while it holds scoped values (`schema.#Scoped`).
    ///
    /// [`Self::state`] is decoded with the selected environment and no
    /// context. A command that runs with contexts active (`apply` and `plan`
    /// differ) selects the state again from this value with
    /// [`Self::state_in`].
    #[serde(skip)]
    pub scoped_state: Option<serde_json::Value>,
}

/// CI workflows that plan on pull requests and apply on `apply.on`, emitted
/// for the project's `ci.providers`.
///
/// Based on `#InfrastructureWorkflows` in schema/infrastructure.cue.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InfrastructureWorkflows {
    /// The pull request plan workflow.
    #[serde(default)]
    pub plan: InfrastructurePlanWorkflow,
    /// The apply workflow.
    #[serde(default)]
    pub apply: InfrastructureApplyWorkflow,
}

/// The pull request plan workflow.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InfrastructurePlanWorkflow {
    /// Post the plan as a pull request comment that later runs edit.
    #[serde(default = "default_true")]
    pub comment: bool,
    /// GitHub environment for the plan job, whose secrets (for example
    /// read-only cloud credentials) only the plan job receives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
}

impl Default for InfrastructurePlanWorkflow {
    fn default() -> Self {
        Self {
            comment: true,
            environment: None,
        }
    }
}

/// The apply workflow.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InfrastructureApplyWorkflow {
    /// What triggers an apply.
    #[serde(default)]
    pub on: InfrastructureApplyTrigger,
    /// The branch whose pushes apply, when `on` is `push`.
    #[serde(default = "default_apply_branch")]
    pub branch: String,
    /// Tag patterns whose pushes apply, when `on` is `tag`.
    #[serde(default = "default_apply_tags")]
    pub tags: Vec<String>,
    /// Also allow manual runs when `on` is not `manual`.
    #[serde(default = "default_true")]
    pub manual: bool,
    /// GitHub environment for the apply job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Apply only the plan reviewed on the merged pull request: the apply
    /// passes the reviewed plan digest from its plan comment to
    /// `--expect-plan`.
    #[serde(default, rename = "requireReviewedPlan")]
    pub require_reviewed_plan: bool,
}

impl Default for InfrastructureApplyWorkflow {
    fn default() -> Self {
        Self {
            on: InfrastructureApplyTrigger::default(),
            branch: default_apply_branch(),
            tags: default_apply_tags(),
            manual: true,
            environment: None,
            require_reviewed_plan: false,
        }
    }
}

/// What triggers an infrastructure apply workflow.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum InfrastructureApplyTrigger {
    /// Pushes to the configured branch.
    #[default]
    Push,
    /// Pushed tags matching the configured patterns.
    Tag,
    /// Published GitHub releases.
    Release,
    /// Manual runs only.
    Manual,
}

const fn default_true() -> bool {
    true
}

fn default_apply_branch() -> String {
    "main".to_string()
}

fn default_apply_tags() -> Vec<String> {
    vec!["v*".to_string()]
}

/// The complete provider and resource configuration for one named environment.
///
/// Based on `#InfrastructureConfiguration` in schema/infrastructure.cue. A
/// selected environment replaces the top-level configuration entirely:
/// nothing is inherited from the top-level `providers`, `resources` or
/// `providerEnvironment`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InfrastructureConfiguration {
    /// Provider plugins, keyed by local provider name.
    #[serde(default)]
    pub providers: BTreeMap<String, InfrastructureProvider>,

    /// Managed resources, keyed by resource name.
    #[serde(default)]
    pub resources: BTreeMap<String, ManagedResourceDeclaration>,

    /// Read-only data sources belonging only to this configuration.
    #[serde(default)]
    pub data: BTreeMap<String, DataSourceDeclaration>,

    /// Ephemeral resources belonging only to this configuration.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ephemeral: BTreeMap<String, EphemeralResourceDeclaration>,

    /// What this environment's provider processes inherit from the cuenv
    /// process environment.
    #[serde(default, rename = "providerEnvironment")]
    pub provider_environment: ProviderEnvironment,
}

/// What a provider process inherits from the cuenv process environment.
///
/// Based on `providerEnvironment` in schema/infrastructure.cue. In both modes
/// the project's own variables that the running action's policy allows are
/// added last.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ProviderEnvironment {
    /// The ambient environment, minus the credentials of cuenv's own secret
    /// resolvers (unless the project passes them explicitly).
    #[default]
    Inherit,
    /// An empty environment except `PATH`, `HOME`, proxy and TLS variables.
    Isolated,
}

/// An infrastructure command that an `allowInfrastructure` policy can name.
///
/// Based on `#InfrastructureAction` in schema/policy.cue; the serde names are
/// the CUE strings, so a name outside this set fails deserialization.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum InfrastructurePolicyAction {
    /// `cuenv infrastructure plan`.
    Plan,
    /// `cuenv infrastructure apply`.
    Apply,
    /// `cuenv infrastructure import`.
    Import,
    /// `cuenv infrastructure destroy`.
    Destroy,
    /// `cuenv infrastructure state list`.
    StateList,
    /// `cuenv infrastructure state remove`.
    StateRemove,
    /// `cuenv infrastructure state recover`.
    StateRecover,
    /// `cuenv infrastructure state adopt` (retired; does nothing).
    StateAdopt,
    /// `cuenv infrastructure state pull`.
    StatePull,
    /// `cuenv infrastructure state restore`.
    StateRestore,
    /// `cuenv infrastructure state migrate`.
    StateMigrate,
    /// `cuenv infrastructure state rename`.
    StateRename,
    /// `cuenv infrastructure unlock`.
    Unlock,
}

impl InfrastructurePolicyAction {
    /// Every action, in declaration order.
    pub const ALL: [Self; 13] = [
        Self::Plan,
        Self::Apply,
        Self::Import,
        Self::Destroy,
        Self::StateList,
        Self::StateRemove,
        Self::StateRecover,
        Self::StateAdopt,
        Self::StatePull,
        Self::StateRestore,
        Self::StateMigrate,
        Self::StateRename,
        Self::Unlock,
    ];

    /// The name used in CUE and in messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Apply => "apply",
            Self::Import => "import",
            Self::Destroy => "destroy",
            Self::StateList => "state-list",
            Self::StateRemove => "state-remove",
            Self::StateRecover => "state-recover",
            Self::StateAdopt => "state-adopt",
            Self::StatePull => "state-pull",
            Self::StateRestore => "state-restore",
            Self::StateMigrate => "state-migrate",
            Self::StateRename => "state-rename",
            Self::Unlock => "unlock",
        }
    }
}

impl std::fmt::Display for InfrastructurePolicyAction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Why a project's raw `infrastructure` value could not be selected.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InfrastructureSelectionError {
    /// The value is not an object.
    #[error("`infrastructure` must be an object, found {found}")]
    NotAnObject {
        /// The JSON type that was found.
        found: &'static str,
    },
    /// The requested environment is not declared.
    #[error("{}", unknown_environment_message(.requested, .declared))]
    UnknownEnvironment {
        /// The environment that was requested.
        requested: String,
        /// The environments the project declares, in name order.
        declared: Vec<String>,
    },
    /// The top level sets `providerEnvironment` to `"isolated"` but the
    /// selected environment does not set it, so the environment would
    /// silently fall back to `inherit`.
    #[error(
        "the top-level `providerEnvironment` is \"isolated\", but infrastructure environment \
         '{environment}' does not set it: an environment replaces the whole top-level \
         configuration, so set `providerEnvironment` on it explicitly (`\"isolated\"` to keep \
         providers isolated, or `\"inherit\"`); falling back to `inherit` silently would give \
         providers the ambient environment the top level withholds"
    )]
    ProviderEnvironmentNotSet {
        /// The selected environment.
        environment: String,
    },
    /// The selected configuration does not match the infrastructure types
    /// (a missing `state`, a misspelled field, an incomplete value).
    #[error("invalid `infrastructure` configuration: {0}")]
    Invalid(#[from] serde_json::Error),
    /// Two contexts that are active together both have a key for a scoped
    /// value of `state`.
    #[error("`infrastructure.state`: {0}")]
    ScopedConflict(#[from] crate::scoped::ScopedConflict),
}

fn unknown_environment_message(requested: &str, declared: &[String]) -> String {
    if declared.is_empty() {
        format!(
            "infrastructure environment '{requested}' is not declared; the project declares none"
        )
    } else {
        format!(
            "infrastructure environment '{requested}' is not declared; declared environments: {}",
            declared.join(", ")
        )
    }
}

impl Infrastructure {
    /// Select a complete named configuration while retaining the common state.
    #[must_use]
    pub fn for_environment(&self, name: &str) -> Option<Self> {
        self.environments.get(name).map(|configuration| Self {
            state: self.state.clone(),
            migrate_state_to: self.migrate_state_to.clone(),
            env: self.env.clone(),
            providers: configuration.providers.clone(),
            resources: configuration.resources.clone(),
            data: configuration.data.clone(),
            ephemeral: configuration.ephemeral.clone(),
            provider_environment: configuration.provider_environment,
            environments: BTreeMap::new(),
            workflows: self.workflows.clone(),
            scoped_state: self.scoped_state.clone(),
        })
    }

    /// The state backend selected for `scope`, when the configured state
    /// holds scoped values; `None` when it does not, and [`Self::state`] is
    /// the backend for every scope.
    ///
    /// # Errors
    ///
    /// Returns [`InfrastructureSelectionError::ScopedConflict`] when two
    /// active contexts both have a key for a value, and
    /// [`InfrastructureSelectionError::Invalid`] when the selected backend
    /// does not decode.
    pub fn state_in(
        &self,
        scope: &crate::scoped::ScopeSelection,
    ) -> Result<Option<InfrastructureState>, InfrastructureSelectionError> {
        let Some(raw) = &self.scoped_state else {
            return Ok(None);
        };
        let mut selected = raw.clone();
        crate::scoped::select_in_json(&mut selected, scope.as_selection())?;
        Ok(Some(serde_json::from_value(selected)?))
    }

    /// The host variables the state backend can read with a passthrough, in
    /// every arm of every scoped value: none of them may reach a provider,
    /// whichever arm is selected.
    #[must_use]
    pub fn scoped_state_passthrough_variables(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(raw) = &self.scoped_state {
            crate::scoped::passthrough_names(raw, &mut names);
        }
        names.sort();
        names.dedup();
        names
    }

    /// Strictly decode a project's raw `infrastructure` value for the
    /// configuration a command runs against.
    ///
    /// `environment` is the name given with `--env`, or `None` for the
    /// top-level configuration. Only the selected configuration is decoded:
    /// the other environments (and, when one is selected, the top-level
    /// `providers`, `resources` and `providerEnvironment`) are discarded
    /// first, because ordinary evaluation may leave them as incomplete CUE
    /// values that would fail strict decoding. The result has an empty
    /// `environments` map and holds the selected configuration in
    /// `providers`, `resources` and `provider_environment`.
    ///
    /// # Errors
    ///
    /// Returns [`InfrastructureSelectionError::NotAnObject`] when the value
    /// is not an object, [`InfrastructureSelectionError::UnknownEnvironment`]
    /// (naming the declared environments) when `environment` is not declared,
    /// [`InfrastructureSelectionError::ProviderEnvironmentNotSet`] when the
    /// top level sets `providerEnvironment` to `"isolated"` and the selected
    /// environment does not set it (the key must be present in the raw value;
    /// refusing is safer than carrying the top-level mode over, because an
    /// environment replaces the top-level configuration entirely; a top level
    /// that says `"inherit"` needs no refusal, since an environment without
    /// the key inherits too), and
    /// [`InfrastructureSelectionError::Invalid`] when the selected
    /// configuration does not decode strictly.
    pub fn select(
        value: serde_json::Value,
        environment: Option<&str>,
    ) -> Result<Self, InfrastructureSelectionError> {
        Self::select_for(value, environment, environment)
    }

    /// As [`Self::select`], with the environment scoped values of `state`
    /// are selected with given separately. A command that needs only the
    /// state backend decodes no environment's configuration, and still
    /// reaches that environment's state.
    ///
    /// # Errors
    ///
    /// As [`Self::select`].
    pub fn select_for(
        mut value: serde_json::Value,
        environment: Option<&str>,
        state_environment: Option<&str>,
    ) -> Result<Self, InfrastructureSelectionError> {
        let found = json_type_name(&value);
        let object = value
            .as_object_mut()
            .ok_or(InfrastructureSelectionError::NotAnObject { found })?;
        if let Some(name) = environment {
            let declared: Vec<String> = object
                .get("environments")
                .and_then(serde_json::Value::as_object)
                .map_or_default(|environments| environments.keys().cloned().collect());
            if !declared.iter().any(|declared_name| declared_name == name) {
                return Err(InfrastructureSelectionError::UnknownEnvironment {
                    requested: name.to_owned(),
                    declared,
                });
            }
            // Presence in the raw value, not the decoded value: an absent key
            // and an explicit `inherit` both decode to `Inherit`.
            let selected_sets_mode = object
                .get("environments")
                .and_then(|environments| environments.get(name))
                .and_then(serde_json::Value::as_object)
                .is_none_or(|configuration| configuration.contains_key("providerEnvironment"));
            let top_level_isolates = object
                .get("providerEnvironment")
                .and_then(serde_json::Value::as_str)
                == Some("isolated");
            if top_level_isolates && !selected_sets_mode {
                return Err(InfrastructureSelectionError::ProviderEnvironmentNotSet {
                    environment: name.to_owned(),
                });
            }
            object.remove("providers");
            object.remove("resources");
            object.remove("data");
            object.remove("ephemeral");
            object.remove("providerEnvironment");
        }
        if let Some(environments) = object
            .get_mut("environments")
            .and_then(serde_json::Value::as_object_mut)
        {
            environments.retain(|declared_name, _| environment == Some(declared_name.as_str()));
        }
        // Scoped values of `state` are selected with the environment alone
        // here; a command that has contexts active selects them again.
        let scoped_state = match object.get_mut("state") {
            Some(state) if crate::scoped::contains_scoped(state) => {
                let raw = state.clone();
                crate::scoped::select_in_json(
                    state,
                    crate::environment::EnvSelection {
                        environment: state_environment,
                        contexts: &[],
                    },
                )?;
                Some(raw)
            }
            _ => None,
        };
        let mut infrastructure: Self = serde_json::from_value(value)?;
        infrastructure.scoped_state = scoped_state;
        match environment {
            None => Ok(infrastructure),
            Some(name) => infrastructure.for_environment(name).ok_or_else(|| {
                InfrastructureSelectionError::UnknownEnvironment {
                    requested: name.to_owned(),
                    declared: Vec::new(),
                }
            }),
        }
    }
}

const fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "a list",
        serde_json::Value::Object(_) => "an object",
    }
}

/// State backend configuration: exactly one backend.
///
/// Based on `#InfrastructureState` in schema/infrastructure.cue.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum InfrastructureState {
    /// Remote Turso (libSQL) database.
    Turso(TursoState),
    /// Cloudflare D1 database, reached through the Cloudflare API.
    D1(D1State),
    /// An S3-compatible bucket: AWS S3, Cloudflare R2 or MinIO. Boxed: it
    /// is much larger than the database variants.
    S3(Box<S3State>),
}

/// One credential of a state backend: where it is configured and its value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StateCredentialField<'state> {
    /// The configuration field, for messages, such as
    /// `infrastructure.state.s3.accessKeyId`.
    pub field: &'static str,
    /// The configured value; `None` when the field is optional and unset.
    pub token: Option<&'state StateToken>,
}

impl InfrastructureState {
    /// The authentication token of a database backend. One database serves
    /// every environment, so there is one token. `None` for a Turso
    /// database configured without one, and for S3, which has several
    /// credentials (see [`Self::credentials`]).
    #[must_use]
    pub const fn token(&self) -> Option<&StateToken> {
        match self {
            Self::Turso(turso) => turso.token.as_ref(),
            Self::D1(d1) => Some(&d1.token),
            Self::S3(_) => None,
        }
    }

    /// Where the token of a database backend is configured, for messages;
    /// for S3, the backend's block.
    #[must_use]
    pub const fn token_field(&self) -> &'static str {
        match self {
            Self::Turso(_) => "infrastructure.state.turso.token",
            Self::D1(_) => "infrastructure.state.d1.token",
            Self::S3(_) => "infrastructure.state.s3",
        }
    }

    /// Every credential the backend is configured with, in a fixed order.
    #[must_use]
    pub fn credentials(&self) -> Vec<StateCredentialField<'_>> {
        match self {
            Self::Turso(turso) => vec![StateCredentialField {
                field: "infrastructure.state.turso.token",
                token: turso.token.as_ref(),
            }],
            Self::D1(d1) => vec![StateCredentialField {
                field: "infrastructure.state.d1.token",
                token: Some(&d1.token),
            }],
            Self::S3(s3) => vec![
                StateCredentialField {
                    field: S3State::ACCESS_KEY_ID_FIELD,
                    token: Some(&s3.access_key_id),
                },
                StateCredentialField {
                    field: S3State::SECRET_ACCESS_KEY_FIELD,
                    token: Some(&s3.secret_access_key),
                },
                StateCredentialField {
                    field: S3State::SESSION_TOKEN_FIELD,
                    token: s3.session_token.as_ref(),
                },
            ],
        }
    }

    /// The tokens of every per-context credential, whichever context is
    /// active: none of them may reach a provider.
    #[must_use]
    pub fn context_tokens(&self) -> Vec<&StateToken> {
        match self {
            Self::S3(s3) => s3
                .context
                .values()
                .flat_map(|credentials| {
                    [
                        Some(&credentials.access_key_id),
                        Some(&credentials.secret_access_key),
                        credentials.session_token.as_ref(),
                    ]
                })
                .flatten()
                .collect(),
            Self::Turso(_) | Self::D1(_) => Vec::new(),
        }
    }

    /// The backend's name, as it is written in `infrastructure.state`.
    #[must_use]
    pub const fn backend(&self) -> &'static str {
        match self {
            Self::Turso(_) => "turso",
            Self::D1(_) => "d1",
            Self::S3(_) => "s3",
        }
    }
}

/// A state backend's authentication token.
///
/// Based on `#InfrastructureStateToken` in schema/infrastructure.cue: written
/// like a project environment variable, but only as a string, a secret, an
/// interpolation, or a passthrough that names its variable.
#[derive(Debug, Clone, PartialEq)]
pub enum StateToken {
    /// A literal, a secret or an interpolation, resolved like a project
    /// environment variable. Never [`EnvValue::Int`], [`EnvValue::Bool`] or
    /// [`EnvValue::WithPolicies`].
    Value(EnvValue),
    /// The named variable of the cuenv process environment.
    Passthrough {
        /// The variable's name.
        name: String,
    },
}

impl StateToken {
    /// The cuenv process variable this token reads, if it is a passthrough.
    #[must_use]
    pub fn passthrough_variable(&self) -> Option<&str> {
        match self {
            Self::Passthrough { name } => Some(name),
            Self::Value(_) => None,
        }
    }
}

/// The JSON form of `#EnvPassthrough` with its required `name`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StateTokenPassthrough {
    cuenv_passthrough: bool,
    name: String,
}

impl<'de> Deserialize<'de> for StateToken {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.get("cuenvPassthrough").is_some() {
            let passthrough: StateTokenPassthrough = serde_json::from_value(value)
                .map_err(|error| D::Error::custom(format!("invalid token passthrough: {error}")))?;
            if !passthrough.cuenv_passthrough {
                return Err(D::Error::custom(
                    "token passthrough needs `cuenvPassthrough: true`",
                ));
            }
            return Ok(Self::Passthrough {
                name: passthrough.name,
            });
        }
        match serde_json::from_value::<EnvValue>(value).map_err(D::Error::custom)? {
            token @ (EnvValue::String(_) | EnvValue::Secret(_) | EnvValue::Interpolated(_)) => {
                Ok(Self::Value(token))
            }
            EnvValue::Int(_) | EnvValue::Bool(_) => Err(D::Error::custom(
                "a state token must be a string, a secret, an interpolation or a passthrough",
            )),
            EnvValue::WithPolicies(_) => Err(D::Error::custom(
                "policies do not apply to a state token: only cuenv reads it",
            )),
            EnvValue::Scoped(_) => Err(D::Error::custom(
                "a scoped state token is not supported yet",
            )),
        }
    }
}

impl Serialize for StateToken {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Value(value) => value.serialize(serializer),
            Self::Passthrough { name } => StateTokenPassthrough {
                cuenv_passthrough: true,
                name: name.clone(),
            }
            .serialize(serializer),
        }
    }
}

/// Turso database connection settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TursoState {
    /// Database URL: `libsql://`, `https://` or `wss://`; `http://` and
    /// `ws://` only for a loopback host (a local `sqld`).
    pub url: String,

    /// Database authentication token; none for a local `sqld` that needs
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<StateToken>,
}

/// Cloudflare D1 database connection settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct D1State {
    /// Cloudflare account ID: 32 lowercase hexadecimal digits.
    pub account_id: String,

    /// D1 database ID: a lowercase UUID.
    pub database_id: String,

    /// Cloudflare API token with D1 Edit access; the API refuses every
    /// request without one.
    pub token: StateToken,
}

/// How requests name an S3 bucket.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum S3Addressing {
    /// Path style for an IP address, `localhost` or a bucket name with a
    /// dot; virtual-hosted otherwise.
    #[default]
    Auto,
    /// `https://<bucket>.<endpoint host>/<key>`.
    VirtualHosted,
    /// `https://<endpoint host>/<bucket>/<key>`.
    Path,
}

/// S3-compatible bucket settings (AWS S3, Cloudflare R2, MinIO).
///
/// Based on `#S3State` in schema/infrastructure.cue.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct S3State {
    /// Bucket name.
    pub bucket: String,

    /// Signing region; `auto` for R2.
    pub region: String,

    /// Endpoint URL; `https://s3.<region>.amazonaws.com` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,

    /// Key prefix every object of this configuration lives under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,

    /// How requests name the bucket.
    #[serde(default)]
    pub addressing: S3Addressing,

    /// Access key ID.
    pub access_key_id: StateToken,

    /// Secret access key.
    pub secret_access_key: StateToken,

    /// Session token of temporary credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<StateToken>,

    /// Credentials that replace the three above while the named context is
    /// active.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context: BTreeMap<String, S3StateCredentials>,

    /// Least time between two writes of one tenant's state, such as `1s`
    /// or `250ms`. Defaults to `1s` on R2 endpoints and none elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_write_interval: Option<String>,

    /// How many earlier versions of each tenant's state to keep.
    #[serde(default = "S3State::default_history")]
    pub history: u32,
}

/// The credentials of an S3 state bucket for one named context.
///
/// Based on `#S3StateCredentials` in schema/infrastructure.cue.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct S3StateCredentials {
    /// Access key ID.
    pub access_key_id: StateToken,

    /// Secret access key.
    pub secret_access_key: StateToken,

    /// Session token of temporary credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<StateToken>,
}

impl S3State {
    /// The same bucket with the credentials of one context, and no
    /// per-context credentials left to select.
    #[must_use]
    pub fn with_credentials(&self, credentials: &S3StateCredentials) -> Self {
        Self {
            access_key_id: credentials.access_key_id.clone(),
            secret_access_key: credentials.secret_access_key.clone(),
            session_token: credentials.session_token.clone(),
            context: BTreeMap::new(),
            ..self.clone()
        }
    }

    /// Where the access key ID is configured.
    pub const ACCESS_KEY_ID_FIELD: &'static str = "infrastructure.state.s3.accessKeyId";
    /// Where the secret access key is configured.
    pub const SECRET_ACCESS_KEY_FIELD: &'static str = "infrastructure.state.s3.secretAccessKey";
    /// Where the session token is configured.
    pub const SESSION_TOKEN_FIELD: &'static str = "infrastructure.state.s3.sessionToken";

    const fn default_history() -> u32 {
        10
    }
}

/// A Terraform provider plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InfrastructureProvider {
    /// Registry source address, for example `hashicorp/random`.
    pub source: String,

    /// Exact provider version to install from the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,

    /// Path to a local provider binary; skips registry installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,

    /// Digest of the provider schema the project's generated CUE types were
    /// made from (`sha256:<hex>`), set by a generated `#Provider`. The engine
    /// refuses a provider whose schema has a different digest.
    #[serde(
        default,
        rename = "schemaDigest",
        skip_serializing_if = "Option::is_none"
    )]
    pub schema_digest: Option<String>,

    /// OpenPGP fingerprints of the keys allowed to sign the release's
    /// `SHA256SUMS`. Empty for the default policy: HashiCorp's key for
    /// `hashicorp/` providers, otherwise any key the registry lists.
    #[serde(default, rename = "signingKeys", skip_serializing_if = "Vec::is_empty")]
    pub signing_keys: Vec<String>,

    /// Provider configuration block.
    #[serde(default, deserialize_with = "deserialize_configuration")]
    pub configuration: serde_json::Map<String, serde_json::Value>,
}

/// Primitive type of a native CUE output declaration, retained for live-schema validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfrastructureOutputType {
    /// A CUE string and Terraform string output.
    String,
    /// A CUE number and Terraform number output.
    Number,
    /// A CUE bool and Terraform boolean output.
    Boolean,
}

/// A managed resource declaration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManagedResourceDeclaration {
    /// Native output declaration types supplied by the evaluator, never provider inputs.
    #[serde(skip)]
    pub output_types: BTreeMap<String, InfrastructureOutputType>,
    /// Resource type, for example `random_pet`.
    #[serde(rename = "type")]
    pub resource_type: String,

    /// Local provider name; defaults to the resource type prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,

    /// Resources that must be applied before (and destroyed after) this one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,

    /// Resource configuration arguments.
    #[serde(default, deserialize_with = "deserialize_configuration")]
    pub configuration: serde_json::Map<String, serde_json::Value>,
}

/// A read-only provider declaration.
///
/// It has the same configuration and output shape as a managed resource.
/// Membership in `infrastructure.data` selects
/// data source RPCs; it never participates in managed state persistence.
pub type DataSourceDeclaration = ManagedResourceDeclaration;

/// Membership in `infrastructure.ephemeral` selects the ephemeral resource RPCs
/// (open, renew, close). The values exist only while a run needs them, and
/// never participate in managed state persistence.
pub type EphemeralResourceDeclaration = ManagedResourceDeclaration;

/// Deserializes a `configuration` block.
///
/// A missing field is an empty configuration (through `#[serde(default)]`).
/// An explicit `null` is rejected rather than treated as empty. CUE
/// evaluation of the `infrastructure` block requires concrete values, so an
/// unresolved reference (such as a shadowed import alias) fails there with
/// its own error and never reaches this point as `null`; a `null` here means
/// the value itself is `null`.
fn deserialize_configuration<'de, D>(
    deserializer: D,
) -> Result<serde_json::Map<String, serde_json::Value>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<serde_json::Map<String, serde_json::Value>>::deserialize(deserializer)?.ok_or_else(
        || {
            serde::de::Error::custom(
                "`configuration` must be an object, found null; leave it out for an empty \
                 configuration",
            )
        },
    )
}

impl ManagedResourceDeclaration {
    /// Local provider name: explicit `provider`, otherwise the resource
    /// type up to the first underscore (Terraform's convention).
    #[must_use]
    pub fn provider_name(&self) -> &str {
        self.provider.as_deref().unwrap_or_else(|| {
            self.resource_type
                .split_once('_')
                .map_or(self.resource_type.as_str(), |(prefix, _)| prefix)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selecting_data_sources_discards_the_other_configurations()
    -> Result<(), Box<dyn std::error::Error>> {
        let value = serde_json::json!({
            "state": {"turso": {"url": "libsql://db.turso.io"}},
            "data": {"base": {"type": "fake_lookup"}},
            "environments": {
                "development": {"data": {"selected": {"type": "fake_lookup"}}},
                "incomplete": {"data": {"invalid": {"type": null}}},
            },
        });
        let selected = Infrastructure::select(value.clone(), Some("development"))?;
        assert_eq!(selected.data.len(), 1);
        assert!(selected.data.contains_key("selected"));
        let top = Infrastructure::select(value, None)?;
        assert_eq!(top.data.len(), 1);
        assert!(top.data.contains_key("base"));
        Ok(())
    }

    #[test]
    fn s3_state_credentials_can_be_replaced_by_a_context() -> Result<(), Box<dyn std::error::Error>>
    {
        let state: S3State = serde_json::from_value(serde_json::json!({
            "bucket": "acme-cuenv-state",
            "region": "auto",
            "accessKeyId": "base-key",
            "secretAccessKey": "base-secret",
            "sessionToken": "base-session",
            "context": {
                "apply": {"accessKeyId": "apply-key", "secretAccessKey": "apply-secret"},
            },
        }))?;
        let selected = state.with_credentials(&state.context["apply"]);
        // All three credentials are replaced, so a base session token never
        // travels with a context's access key.
        assert_eq!(selected.access_key_id, state.context["apply"].access_key_id);
        assert_eq!(
            selected.secret_access_key,
            state.context["apply"].secret_access_key
        );
        assert_eq!(selected.session_token, None);
        assert!(selected.context.is_empty());
        assert_eq!(selected.bucket, state.bucket);
        assert_eq!(
            InfrastructureState::S3(Box::new(state))
                .context_tokens()
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn deserializes_infrastructure_block() {
        let infrastructure: Infrastructure = serde_json::from_value(serde_json::json!({
            "state": {"turso": {"url": "libsql://db.turso.io"}},
            "providers": {"random": {"source": "hashicorp/random", "version": "3.9.1"}},
            "resources": {
                "pet": {"type": "random_pet", "configuration": {"length": 2}},
                "identifier": {"type": "random_id", "provider": "random", "dependsOn": ["pet"], "configuration": {}},
            },
        }))
        .unwrap();
        // No token is read from anywhere unless one is configured.
        assert_eq!(infrastructure.state.token(), None);
        assert_eq!(infrastructure.resources["pet"].provider_name(), "random");
        assert_eq!(
            infrastructure.resources["identifier"].depends_on,
            vec!["pet".to_string()]
        );
    }

    #[test]
    fn missing_configuration_is_empty() {
        let provider: InfrastructureProvider =
            serde_json::from_value(serde_json::json!({"source": "hashicorp/random"})).unwrap();
        assert!(provider.configuration.is_empty());
        let declaration: ManagedResourceDeclaration =
            serde_json::from_value(serde_json::json!({"type": "random_pet"})).unwrap();
        assert!(declaration.configuration.is_empty());
    }

    #[test]
    fn object_configuration_is_preserved() {
        let declaration: ManagedResourceDeclaration = serde_json::from_value(serde_json::json!({
            "type": "random_password",
            "configuration": {"length": 16, "special": false},
        }))
        .unwrap();
        assert_eq!(declaration.configuration["length"], 16);
        assert_eq!(declaration.configuration["special"], false);
    }

    #[test]
    fn null_provider_configuration_is_rejected() {
        let error = serde_json::from_value::<InfrastructureProvider>(serde_json::json!({
            "source": "hashicorp/random",
            "configuration": null,
        }))
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("`configuration` must be an object, found null"),
            "{error}"
        );
        assert!(error.contains("leave it out"), "{error}");
    }

    #[test]
    fn null_resource_configuration_is_rejected() {
        let error = serde_json::from_value::<Infrastructure>(serde_json::json!({
            "state": {"turso": {"url": "libsql://db.turso.io"}},
            "resources": {"pet": {"type": "random_pet", "configuration": null}},
        }))
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("`configuration` must be an object, found null"),
            "{error}"
        );
    }

    #[test]
    fn non_object_configuration_is_rejected() {
        let error = serde_json::from_value::<ManagedResourceDeclaration>(serde_json::json!({
            "type": "random_pet",
            "configuration": [1, 2],
        }))
        .unwrap_err()
        .to_string();
        assert!(error.contains("expected a map"), "{error}");
    }

    #[test]
    fn unknown_fields_are_rejected_at_every_level() {
        let valid = serde_json::json!({
            "state": {"turso": {"url": "libsql://db.turso.io"}},
            "providers": {"random": {"source": "hashicorp/random", "version": "3.9.1"}},
            "resources": {"pet": {"type": "random_pet"}},
        });
        serde_json::from_value::<Infrastructure>(valid.clone()).unwrap();

        let typos: [(&[&str], &str); 5] = [
            (&[], "resource"),
            (&["state", "turso"], "authTokenEnv"),
            (&["providers", "random"], "sourcee"),
            (&["providers", "random"], "versions"),
            (&["resources", "pet"], "configurations"),
        ];
        for (path, field) in typos {
            let mut document = valid.clone();
            let target = path
                .iter()
                .fold(&mut document, |value, key| &mut value[*key]);
            target[field] = serde_json::json!({});
            let error = serde_json::from_value::<Infrastructure>(document)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(&format!("unknown field `{field}`")),
                "{field}: {error}"
            );
        }
    }

    #[test]
    fn state_names_exactly_one_known_backend() {
        let decode = |state: serde_json::Value| {
            serde_json::from_value::<Infrastructure>(serde_json::json!({"state": state}))
                .map(|infrastructure| infrastructure.state)
        };
        let d1 = decode(serde_json::json!({"d1": {
            "accountId": "0123456789abcdef0123456789abcdef",
            "databaseId": "0b2c3d4e-5f60-4718-8293-a4b5c6d7e8f9",
            "token": "d1-token",
        }}))
        .unwrap();
        let InfrastructureState::D1(settings) = &d1 else {
            panic!("{d1:?}");
        };
        assert_eq!(settings.account_id, "0123456789abcdef0123456789abcdef");
        assert_eq!(
            d1.token(),
            Some(&StateToken::Value(EnvValue::String("d1-token".to_string())))
        );

        for (state, expected) in [
            (serde_json::json!({}), "expected"),
            (
                serde_json::json!({
                    "turso": {"url": "libsql://db.turso.io"},
                    "d1": {"accountId": "a", "databaseId": "b"},
                }),
                "map with a single key",
            ),
            (
                serde_json::json!({"tursoo": {}}),
                "unknown variant `tursoo`",
            ),
            (
                serde_json::json!({"d1": {"accountId": "a", "databaseId": "b", "token": "x", "authenticationTokenEnvironmentVariable": "X"}}),
                "unknown field `authenticationTokenEnvironmentVariable`",
            ),
            (
                serde_json::json!({"d1": {"accountId": "a"}}),
                "missing field `databaseId`",
            ),
            (
                serde_json::json!({"d1": {"accountId": "a", "databaseId": "b"}}),
                "missing field `token`",
            ),
            (
                serde_json::json!({"d1": {"accountId": "a", "databaseId": "b", "token": "x", "environment": {}}}),
                "unknown field `environment`",
            ),
        ] {
            let error = decode(state.clone()).unwrap_err().to_string();
            assert!(error.contains(expected), "{state}: {error}");
        }
    }

    #[test]
    fn state_tokens_take_environment_variable_forms() {
        let decode = |token: serde_json::Value| {
            serde_json::from_value::<InfrastructureState>(
                serde_json::json!({"turso": {"url": "libsql://db.turso.io", "token": token}}),
            )
        };
        let secret = decode(serde_json::json!({"resolver": "exec", "command": "echo"})).unwrap();
        assert!(matches!(
            secret.token(),
            Some(StateToken::Value(EnvValue::Secret(_)))
        ));
        let interpolated =
            decode(serde_json::json!(["prefix-", {"resolver": "exec", "command": "echo"}]))
                .unwrap();
        assert!(matches!(
            interpolated.token(),
            Some(StateToken::Value(EnvValue::Interpolated(_)))
        ));
        let passthrough =
            decode(serde_json::json!({"cuenvPassthrough": true, "name": "CI_TURSO_TOKEN"}))
                .unwrap();
        assert_eq!(
            passthrough
                .token()
                .and_then(StateToken::passthrough_variable),
            Some("CI_TURSO_TOKEN")
        );
        assert_eq!(
            passthrough.token_field(),
            "infrastructure.state.turso.token"
        );
        // The JSON form round-trips.
        for state in [&secret, &interpolated, &passthrough] {
            let round_trip: InfrastructureState =
                serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
            assert_eq!(&round_trip, state);
        }

        for (token, expected) in [
            (serde_json::json!(42), "must be a string, a secret"),
            (serde_json::json!(true), "must be a string, a secret"),
            (
                serde_json::json!({"value": "x", "policies": []}),
                "policies do not apply to a state token",
            ),
            (
                serde_json::json!({"cuenvPassthrough": true}),
                "missing field `name`",
            ),
            (
                serde_json::json!({"cuenvPassthrough": false, "name": "X"}),
                "needs `cuenvPassthrough: true`",
            ),
        ] {
            let error = decode(token.clone()).unwrap_err().to_string();
            assert!(error.contains(expected), "{token}: {error}");
        }
    }

    #[test]
    fn provider_name_defaults_to_type_prefix() {
        let declaration = ManagedResourceDeclaration {
            output_types: BTreeMap::new(),
            resource_type: "cloudflare_dns_record".into(),
            provider: None,
            depends_on: Vec::new(),
            configuration: serde_json::Map::new(),
        };
        assert_eq!(declaration.provider_name(), "cloudflare");
    }
    fn declared_with_environments() -> serde_json::Value {
        serde_json::json!({
            "state": {"turso": {"url": "libsql://db.turso.io"}},
            "providers": {"random": {"source": "hashicorp/random", "version": "3.9.1"}},
            "resources": {"top": {"type": "random_pet"}},
            "providerEnvironment": "isolated",
            "environments": {
                "dev": {
                    "providers": {"random": {"source": "hashicorp/random", "path": "/bin/p"}},
                    "resources": {"dev": {"type": "random_pet"}},
                    "providerEnvironment": "inherit",
                },
                "prod": {
                    "providers": {"random": null},
                    "providerEnvironment": "isolated",
                },
            },
        })
    }

    #[test]
    fn provider_environment_defaults_to_inherit_and_parses_isolated() {
        let value = serde_json::json!({"state": {"turso": {"url": "libsql://db.turso.io"}}});
        let infrastructure: Infrastructure = serde_json::from_value(value).unwrap();
        assert_eq!(
            infrastructure.provider_environment,
            ProviderEnvironment::Inherit
        );
        let isolated: InfrastructureConfiguration =
            serde_json::from_value(serde_json::json!({"providerEnvironment": "isolated"})).unwrap();
        assert_eq!(isolated.provider_environment, ProviderEnvironment::Isolated);
        let error = serde_json::from_value::<InfrastructureConfiguration>(
            serde_json::json!({"providerEnvironment": "open"}),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("unknown variant `open`"), "{error}");
    }

    #[test]
    fn select_without_environment_uses_the_top_level_and_ignores_overlays() {
        let selected = Infrastructure::select(declared_with_environments(), None).unwrap();
        assert!(selected.resources.contains_key("top"));
        assert_eq!(selected.provider_environment, ProviderEnvironment::Isolated);
        assert!(selected.environments.is_empty());
    }

    #[test]
    fn select_replaces_the_top_level_with_the_named_environment() {
        let selected = Infrastructure::select(declared_with_environments(), Some("dev")).unwrap();
        assert_eq!(
            selected.resources.keys().collect::<Vec<_>>(),
            vec!["dev"],
            "top-level resources must not be inherited"
        );
        assert_eq!(selected.providers["random"].path.as_deref(), Some("/bin/p"));
        assert_eq!(selected.provider_environment, ProviderEnvironment::Inherit);
        assert!(
            matches!(&selected.state, InfrastructureState::Turso(turso) if turso.url == "libsql://db.turso.io")
        );
    }

    #[test]
    fn select_decodes_only_the_selected_environment() {
        // `prod` holds an incomplete provider (null), which must not matter
        // while `dev` is selected, and must fail when `prod` is selected.
        Infrastructure::select(declared_with_environments(), Some("dev")).unwrap();
        let error = Infrastructure::select(declared_with_environments(), Some("prod"))
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("invalid `infrastructure` configuration"),
            "{error}"
        );
    }

    #[test]
    fn select_names_the_declared_environments() {
        let error = Infrastructure::select(declared_with_environments(), Some("qa"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("'qa'"), "{error}");
        assert!(
            error.contains("declared environments: dev, prod"),
            "{error}"
        );

        let none = Infrastructure::select(
            serde_json::json!({"state": {"turso": {"url": "libsql://db.turso.io"}}}),
            Some("qa"),
        )
        .unwrap_err()
        .to_string();
        assert!(none.contains("declares none"), "{none}");
    }

    #[test]
    fn select_rejects_a_value_that_is_not_an_object() {
        for (value, found) in [
            (serde_json::json!(42), "a number"),
            (serde_json::json!(null), "null"),
            (serde_json::json!("x"), "a string"),
            (serde_json::json!([]), "a list"),
        ] {
            let error = Infrastructure::select(value, None).unwrap_err().to_string();
            assert_eq!(
                error,
                format!("`infrastructure` must be an object, found {found}")
            );
        }
    }

    #[test]
    fn select_rejects_misspelled_fields_in_the_selected_environment() {
        let mut value = declared_with_environments();
        value["environments"]["dev"]["resource"] = serde_json::json!({});
        let error = Infrastructure::select(value, Some("dev"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown field `resource`"), "{error}");
    }

    #[test]
    fn an_environment_must_set_the_provider_environment_when_the_top_level_isolates() {
        let mut value = declared_with_environments();
        value["environments"]["dev"]
            .as_object_mut()
            .unwrap()
            .remove("providerEnvironment");
        let error = Infrastructure::select(value, Some("dev")).unwrap_err();
        assert!(
            matches!(
                &error,
                InfrastructureSelectionError::ProviderEnvironmentNotSet { environment }
                    if environment == "dev"
            ),
            "{error:?}"
        );
        let text = error.to_string();
        assert!(text.contains("'dev'"), "{text}");
        assert!(text.contains("`providerEnvironment`"), "{text}");
        assert!(text.contains("\"isolated\""), "{text}");
    }

    #[test]
    fn an_explicit_top_level_inherit_lets_an_environment_without_the_key_inherit() {
        // An environment without the key silently inherits, which is exactly
        // what the top level says: there is nothing to refuse.
        let mut value = declared_with_environments();
        value["providerEnvironment"] = serde_json::json!("inherit");
        value["environments"]["dev"]
            .as_object_mut()
            .unwrap()
            .remove("providerEnvironment");
        let selected = Infrastructure::select(value.clone(), Some("dev")).unwrap();
        assert_eq!(selected.provider_environment, ProviderEnvironment::Inherit);
        // The environment can still tighten it, and the top level still runs.
        value["environments"]["dev"]["providerEnvironment"] = serde_json::json!("isolated");
        let selected = Infrastructure::select(value.clone(), Some("dev")).unwrap();
        assert_eq!(selected.provider_environment, ProviderEnvironment::Isolated);
        let top = Infrastructure::select(value, None).unwrap();
        assert_eq!(top.provider_environment, ProviderEnvironment::Inherit);
    }

    #[test]
    fn an_explicit_inherit_satisfies_the_requirement_and_is_not_confused_with_absence() {
        // `inherit` is also what an absent key decodes to: only the raw key
        // tells them apart.
        let selected = Infrastructure::select(declared_with_environments(), Some("dev")).unwrap();
        assert_eq!(selected.provider_environment, ProviderEnvironment::Inherit);
    }

    #[test]
    fn an_environment_without_the_mode_is_fine_when_the_top_level_does_not_set_one() {
        let mut value = declared_with_environments();
        value.as_object_mut().unwrap().remove("providerEnvironment");
        value["environments"]["dev"]
            .as_object_mut()
            .unwrap()
            .remove("providerEnvironment");
        let selected = Infrastructure::select(value.clone(), Some("dev")).unwrap();
        assert_eq!(selected.provider_environment, ProviderEnvironment::Inherit);
        // And the top level selects as before.
        let top = Infrastructure::select(value, None).unwrap();
        assert!(top.resources.contains_key("top"));
    }

    #[test]
    fn the_top_level_mode_alone_does_not_stop_a_run_without_an_environment() {
        let selected = Infrastructure::select(declared_with_environments(), None).unwrap();
        assert_eq!(selected.provider_environment, ProviderEnvironment::Isolated);
    }

    fn scoped_state() -> serde_json::Value {
        serde_json::json!({"state": {"s3": {
            "bucket": {"cuenvScopedVar": true, "default": "state-dev", "production": "state-prod"},
            "region": "auto",
            "endpoint": "https://x.r2.cloudflarestorage.com",
            "accessKeyId": {"cuenvScopedVar": true, "default": "read-id", "apply": "write-id"},
            "secretAccessKey": {
                "cuenvScopedVar": true,
                "default": {"cuenvPassthrough": true, "name": "READ_KEY"},
                "apply": {"cuenvPassthrough": true, "name": "WRITE_KEY"},
            },
        }}})
    }

    fn s3_of(state: &InfrastructureState) -> &S3State {
        match state {
            InfrastructureState::S3(s3) => s3,
            other => panic!("expected s3, found {}", other.backend()),
        }
    }

    #[test]
    fn scoped_state_is_decoded_for_the_selected_environment() {
        let top = Infrastructure::select(scoped_state(), None).unwrap();
        assert_eq!(s3_of(&top.state).bucket, "state-dev");
        let production =
            Infrastructure::select_for(scoped_state(), None, Some("production")).unwrap();
        assert_eq!(s3_of(&production.state).bucket, "state-prod");
    }

    #[test]
    fn scoped_state_is_selected_again_for_the_active_contexts() {
        let infrastructure = Infrastructure::select(scoped_state(), None).unwrap();
        let apply = crate::scoped::ScopeSelection {
            environment: Some("production".to_string()),
            contexts: vec!["apply".to_string()],
        };
        let state = infrastructure.state_in(&apply).unwrap().unwrap();
        assert_eq!(s3_of(&state).bucket, "state-prod");
        assert_eq!(s3_of(&state).access_key_id.passthrough_variable(), None);
        let credentials = state.credentials();
        assert_eq!(
            credentials[0]
                .token
                .and_then(StateToken::passthrough_variable),
            None
        );
        assert_eq!(
            credentials[1]
                .token
                .and_then(StateToken::passthrough_variable),
            Some("WRITE_KEY")
        );
        let read = infrastructure
            .state_in(&crate::scoped::ScopeSelection::default())
            .unwrap()
            .unwrap();
        assert_eq!(
            read.credentials()[1]
                .token
                .and_then(StateToken::passthrough_variable),
            Some("READ_KEY")
        );
    }

    #[test]
    fn every_passthrough_of_scoped_state_is_known_before_a_context_is_chosen() {
        let infrastructure = Infrastructure::select(scoped_state(), None).unwrap();
        assert_eq!(
            infrastructure.scoped_state_passthrough_variables(),
            ["READ_KEY", "WRITE_KEY"]
        );
    }

    #[test]
    fn state_without_scoped_values_has_nothing_to_select_again() {
        let value = serde_json::json!({"state": {"turso": {"url": "libsql://db.turso.io"}}});
        let infrastructure = Infrastructure::select(value, None).unwrap();
        assert!(
            infrastructure
                .state_in(&crate::scoped::ScopeSelection::default())
                .unwrap()
                .is_none()
        );
        assert_eq!(
            infrastructure.scoped_state_passthrough_variables(),
            [] as [String; 0]
        );
    }

    #[test]
    fn a_required_field_with_no_value_for_the_selection_does_not_decode() {
        let value = serde_json::json!({"state": {"s3": {
            "bucket": {"cuenvScopedVar": true, "production": "state-prod"},
            "region": "eu-west-2",
            "accessKeyId": "id",
            "secretAccessKey": "key",
        }}});
        assert!(Infrastructure::select(value.clone(), None).is_err());
        assert!(Infrastructure::select_for(value, None, Some("production")).is_ok());
    }
}
