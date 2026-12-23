//! Module evaluation and instance metadata.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::Error;
use crate::tasks::SourceLocation;

use super::{deserialize, node_checks, task_refs, task_sources};

/// The top-level field of a cuenv project that holds its task graph.
///
/// Callers of the CUE engine name it in the evaluation options so the engine
/// can name sequence items before export; the engine itself has no opinion
/// about which field that is.
pub const TASK_FIELD: &str = "tasks";

/// Reference metadata extracted from CUE evaluation.
/// Maps field paths (e.g., "./tasks.docs.deploy.dependsOn[0]") to their reference paths (e.g., "tasks.build").
pub type ReferenceMap = HashMap<String, String>;

/// Source metadata extracted from CUE evaluation.
/// Maps field paths (e.g., "./tasks.build") to the source location of that field.
pub type SourceMap = HashMap<String, SourceLocation>;

/// Canonical reference metadata retained for command-specific lowering.
#[derive(Debug, Clone)]
pub struct DirectReference {
    /// Canonical CUE field path for exact validation exemptions.
    pub path: String,
    /// Structured destination labels, preserving quoting and special labels.
    pub labels: Vec<String>,
    /// Terminal same-instance target labels.
    pub target: Vec<String>,
    /// Bare primitive declaration type, empty for unsupported declarations.
    pub primitive_type: String,
    /// Whether lowering preserves the full expression's constraints.
    pub supported: bool,
}

/// Optional metadata extracted alongside evaluated CUE instances.
#[derive(Debug, Clone, Default)]
pub struct ModuleEvaluationMetadata {
    /// Canonical native references, kept separately from legacy AST metadata.
    pub direct_references: HashMap<String, Vec<DirectReference>>,
    /// CUE reference path each referencing field was written as, used to
    /// name task references.
    pub references: Option<ReferenceMap>,
    /// Where each field's value was originally defined, injected into task
    /// objects as `_source` to resolve their default working directory.
    pub sources: Option<SourceMap>,
    /// Where each field itself appears (the use site rather than the
    /// definition), injected into task objects as `_callerSource`.
    pub caller_sources: Option<SourceMap>,
    /// Where values are declared, by field path, for an evaluation that
    /// does not inject task sources: only what tells a project's own
    /// stamps from a same-named project's (the instance's `name`, and the
    /// project of each stamp) is read from it. `sources` serves when set.
    pub declarations: Option<SourceMap>,
}

/// Raw CUE evaluation payload used to build a [`ModuleEvaluation`].
pub struct ModuleEvaluationInput {
    /// Path to the CUE module root (directory containing `cue.mod/`).
    pub root: PathBuf,
    /// Evaluated JSON value of each instance, keyed by its path relative to
    /// the module root.
    pub raw_instances: HashMap<String, serde_json::Value>,
    /// Relative paths of the instances that declare a project `name`.
    pub project_paths: Vec<String>,
    /// Reference and source metadata extracted alongside the instances.
    pub metadata: ModuleEvaluationMetadata,
}

/// Result of evaluating an entire CUE module
///
/// Contains all evaluated instances (directories with env.cue files)
/// from a CUE module, enabling cross-instance analysis.
#[derive(Debug, Clone)]
pub struct ModuleEvaluation {
    /// Native references keyed by instance and field path.
    pub direct_references: HashMap<String, Vec<DirectReference>>,
    /// Path to the CUE module root (directory containing cue.mod/)
    pub root: PathBuf,

    /// Map of relative path to evaluated instance
    pub instances: HashMap<PathBuf, Instance>,
}

/// Project selection and reference metadata for a raw module evaluation.
#[derive(Debug, Clone)]
pub struct ModuleEvaluationOptions {
    /// Paths of instances declaring a project name.
    pub project_paths: Vec<String>,
    /// Reference metadata extracted from CUE evaluation.
    pub references: Option<ReferenceMap>,
}

impl ModuleEvaluation {
    /// Create a new module evaluation from raw FFI result
    ///
    /// # Arguments
    /// * `root` - Path to the CUE module root
    /// * `raw_instances` - Map of relative paths to evaluated JSON values
    /// * `options` - Project paths and reference metadata
    #[must_use]
    pub fn from_raw(
        root: PathBuf,
        raw_instances: HashMap<String, serde_json::Value>,
        options: ModuleEvaluationOptions,
    ) -> Self {
        let ModuleEvaluationOptions {
            project_paths,
            references,
        } = options;
        Self::from_raw_parts(ModuleEvaluationInput {
            root,
            raw_instances,
            project_paths,
            metadata: ModuleEvaluationMetadata {
                references,
                ..ModuleEvaluationMetadata::default()
            },
        })
    }

    /// Create a new module evaluation from raw FFI result and source metadata.
    ///
    /// Source locations are injected into task objects before deserialization so
    /// task execution can derive the correct default working directory.
    #[must_use]
    pub fn from_raw_parts(input: ModuleEvaluationInput) -> Self {
        let ModuleEvaluationInput {
            root,
            raw_instances,
            project_paths,
            metadata,
        } = input;

        // Convert project paths to a set for O(1) lookup
        let project_set: std::collections::HashSet<&str> =
            project_paths.iter().map(String::as_str).collect();

        // The directory each project name of this evaluation means, which
        // a message about an input that leaves its project points at.
        let named_paths: Vec<(PathBuf, String)> = raw_instances
            .iter()
            .filter(|(path, _)| project_set.contains(path.as_str()))
            .filter_map(|(path, value)| {
                let name = value.get("name")?.as_str()?;
                Some((relative_instance_path(path), name.to_string()))
            })
            .collect();
        let projects: std::collections::BTreeMap<String, PathBuf> =
            super::declaring_directories(named_paths.iter().map(|(path, name)| {
                super::NamedProject {
                    path: path.as_path(),
                    name,
                }
            }))
            .into_iter()
            .map(|(name, path)| (name.to_string(), path.to_path_buf()))
            .collect();

        let instances = raw_instances
            .into_iter()
            .map(|(path, mut value)| {
                let path_buf = PathBuf::from(&path);
                // The engine reports an instance with a `name` field as a project.
                let kind = if project_set.contains(path.as_str()) {
                    InstanceKind::Project
                } else {
                    InstanceKind::Base
                };

                // A project's scripts run as tasks of the same name, so every
                // reader of the project, and the checks below, see them.
                let mut script_problems = std::collections::BTreeMap::new();
                if matches!(kind, InstanceKind::Project) {
                    crate::scripts::into_tasks(
                        &mut value,
                        crate::scripts::Location {
                            root: &root,
                            instance: &slash_path(&relative_instance_path(&path)),
                        },
                        &mut script_problems,
                    );
                }

                // A node another project stamped is never named by bare
                // reference metadata: inspect the stamps before any name is
                // assigned, while whole sequences still carry theirs.
                let declarations = node_checks::Declarations {
                    instance: &path,
                    at: metadata.sources.as_ref().or(metadata.declarations.as_ref()),
                };
                let mut diagnostics = node_checks::check_identities(&mut value, declarations);
                for (task, problems) in script_problems {
                    diagnostics.tasks.entry(task).or_default().extend(problems);
                }

                // Enrich task references with _name using CUE reference metadata.
                if let Some(ref refs) = metadata.references {
                    task_refs::enrich_task_refs(&mut value, &path, refs);
                }

                // Enrich task objects with source metadata for default workdir resolution.
                if let Some(ref source_map) = metadata.sources {
                    task_sources::enrich_task_sources(
                        &mut value,
                        &path,
                        task_sources::TaskSourceMaps {
                            definitions: source_map,
                            callers: metadata.caller_sources.as_ref(),
                        },
                    );
                }

                // Remove what the identity checks marked, and inputs a
                // lenient export lets through that would fail the whole
                // project; record each against its node.
                let instance_path = relative_instance_path(&path);
                node_checks::check_inputs(
                    &mut value,
                    diagnostics,
                    node_checks::InstancePlace {
                        path: &instance_path,
                        projects: &projects,
                        declarations,
                    },
                );

                // Process task output references: replace ref objects with
                // placeholder strings and collect auto-dependency pairs.
                // Must happen before Task deserialization (ref objects would
                // fail Vec<String> deserialization in Task.args).
                let output_ref_deps = crate::tasks::output_refs::process_output_refs(&mut value);

                let instance = Instance {
                    path: path_buf.clone(),
                    kind,
                    value,
                    output_ref_deps,
                };
                (path_buf, instance)
            })
            .collect();

        Self {
            root,
            instances,
            direct_references: metadata.direct_references,
        }
    }

    /// Get all Base instances (directories without a `name` field)
    pub fn bases(&self) -> impl Iterator<Item = &Instance> {
        self.instances
            .values()
            .filter(|i| matches!(i.kind, InstanceKind::Base))
    }

    /// Get all Project instances (directories with a `name` field)
    pub fn projects(&self) -> impl Iterator<Item = &Instance> {
        self.instances
            .values()
            .filter(|i| matches!(i.kind, InstanceKind::Project))
    }

    /// Get the root instance (the module root directory)
    #[must_use]
    pub fn root_instance(&self) -> Option<&Instance> {
        self.instances.get(Path::new("."))
    }

    /// Get an instance by its relative path
    #[must_use]
    pub fn get(&self, path: &Path) -> Option<&Instance> {
        self.instances.get(path)
    }

    /// Count of Base instances
    #[must_use]
    pub fn base_count(&self) -> usize {
        self.bases().count()
    }

    /// Count of Project instances
    #[must_use]
    pub fn project_count(&self) -> usize {
        self.projects().count()
    }

    /// Get all ancestor paths for a given path
    ///
    /// Returns paths from immediate parent up to (and including) the root ".".
    /// Returns empty vector if path is already the root.
    #[must_use]
    pub fn ancestors(&self, path: &Path) -> Vec<PathBuf> {
        // Root has no ancestors
        if path == Path::new(".") {
            return Vec::new();
        }

        let mut ancestors = Vec::new();
        let mut current = path.to_path_buf();

        while let Some(parent) = current.parent() {
            if parent.as_os_str().is_empty() {
                // Reached filesystem root, add "." as the module root path
                ancestors.push(PathBuf::from("."));
                break;
            }
            ancestors.push(parent.to_path_buf());
            current = parent.to_path_buf();
        }

        ancestors
    }

    /// Check if a field value in a child instance is inherited from an ancestor
    ///
    /// Returns true if the field exists in both the child and an ancestor,
    /// and the values are equal (indicating inheritance via CUE unification).
    #[must_use]
    pub fn is_inherited(&self, child_path: &Path, field: &str) -> bool {
        let Some(child) = self.instances.get(child_path) else {
            return false;
        };

        let Some(child_value) = child.value.get(field) else {
            return false;
        };

        // Check each ancestor
        for ancestor_path in self.ancestors(child_path) {
            if let Some(ancestor) = self.instances.get(&ancestor_path)
                && let Some(ancestor_value) = ancestor.value.get(field)
                && child_value == ancestor_value
            {
                return true;
            }
        }

        false
    }
}

/// An instance's path relative to the module root as a path, empty for the
/// root itself.
fn relative_instance_path(path: &str) -> PathBuf {
    Path::new(path)
        .components()
        .filter(|component| !matches!(component, std::path::Component::CurDir))
        .collect()
}

/// A single evaluated CUE instance (directory with env.cue)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    /// Relative path from module root to this instance
    pub path: PathBuf,

    /// Whether this is a Base or Project instance
    pub kind: InstanceKind,

    /// The raw evaluated JSON value
    pub value: serde_json::Value,

    /// Auto-inferred dependencies from task output references.
    #[serde(default, skip_serializing)]
    pub output_ref_deps: Vec<crate::tasks::output_refs::OutputRefDep>,
}

impl Instance {
    /// Deserialize this instance into a [`Project`](crate::manifest::Project),
    /// expanding shorthand cross-project references.
    ///
    /// # Errors
    ///
    /// Returns an error if the instance JSON does not match the Project schema.
    pub fn to_project(&self) -> crate::Result<crate::manifest::Project> {
        let mut project: crate::manifest::Project = self.deserialize()?;
        project.expand_cross_project_references(&self.path);
        Ok(project)
    }

    /// Deserialize this instance's value into a typed struct
    ///
    /// This enables commands to extract strongly-typed configuration
    /// from the evaluated CUE without re-evaluating.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when the instance evaluated to `null`
    /// or its value does not match the shape of `T`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cuenv_core::module::{Instance, InstanceKind};
    /// use serde::Deserialize;
    ///
    /// #[derive(Deserialize)]
    /// struct ProjectName { name: String }
    /// let instance = Instance {
    ///     path: ".".into(),
    ///     kind: InstanceKind::Project,
    ///     value: serde_json::json!({"name": "example"}),
    ///     output_ref_deps: vec![],
    /// };
    /// let project: ProjectName = instance.deserialize()?;
    /// assert_eq!(project.name, "example");
    /// # Ok::<(), cuenv_core::Error>(())
    /// ```
    pub fn deserialize<T: DeserializeOwned>(&self) -> crate::Result<T> {
        if self.value.is_null() {
            return Err(Error::configuration(format!(
                "CUE instance at {} evaluated to null — cannot deserialize as {}. \
                 This typically means the CUE evaluator returned no data for this path.",
                self.path.display(),
                std::any::type_name::<T>(),
            )));
        }

        serde_json::from_value(self.value.clone()).map_err(|fallback_error| {
            let error_detail =
                deserialize::detailed_deserialize_error::<T>(&self.value, &fallback_error);
            Error::configuration(format!(
                "Failed to deserialize {} as {}: {}",
                self.path.display(),
                std::any::type_name::<T>(),
                error_detail
            ))
        })
    }

    /// Get the project name if this is a Project instance
    #[must_use]
    pub fn project_name(&self) -> Option<&str> {
        if matches!(self.kind, InstanceKind::Project) {
            self.value.get("name").and_then(|v| v.as_str())
        } else {
            None
        }
    }

    /// Get a field value from the evaluated config
    #[must_use]
    pub fn field(&self, field: &str) -> Option<&serde_json::Value> {
        self.value.get(field)
    }

    /// Check if a field exists in the evaluated config
    #[must_use]
    pub fn has_field(&self, field: &str) -> bool {
        self.value.get(field).is_some()
    }
}

/// The kind of CUE instance
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstanceKind {
    /// A Base instance (no `name` field) - typically intermediate/root config
    Base,
    /// A Project instance (has `name` field) - a leaf node with full features
    Project,
}

impl std::fmt::Display for InstanceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Base => write!(f, "Base"),
            Self::Project => write!(f, "Project"),
        }
    }
}

fn slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Project;
    use crate::tasks::{SourceLocation, TaskNode};
    use serde_json::json;

    fn create_test_module() -> ModuleEvaluation {
        let mut raw = HashMap::new();

        // Root (Base)
        raw.insert(
            ".".to_string(),
            json!({
                "env": { "SHARED": "value" },
                "owners": { "rules": { "default": { "pattern": "**", "owners": ["@owner"] } } }
            }),
        );

        // Project with inherited owners
        raw.insert(
            "projects/api".to_string(),
            json!({
                "name": "api",
                "env": { "SHARED": "value" },
                "owners": { "rules": { "default": { "pattern": "**", "owners": ["@owner"] } } }
            }),
        );

        // Project with local owners
        raw.insert(
            "projects/web".to_string(),
            json!({
                "name": "web",
                "env": { "SHARED": "value" },
                "owners": { "rules": { "local": { "pattern": "**", "owners": ["@web-team"] } } }
            }),
        );

        // Specify which paths are projects (simulating CUE schema verification)
        let project_paths = vec!["projects/api".to_string(), "projects/web".to_string()];

        ModuleEvaluation::from_raw(
            PathBuf::from("/test/repo"),
            raw,
            crate::module::ModuleEvaluationOptions {
                project_paths,
                references: None,
            },
        )
    }

    #[test]
    fn test_instance_kind_detection() {
        let module = create_test_module();

        assert_eq!(module.base_count(), 1);
        assert_eq!(module.project_count(), 2);

        let root = module.root_instance().unwrap();
        assert!(matches!(root.kind, InstanceKind::Base));

        let api = module.get(Path::new("projects/api")).unwrap();
        assert!(matches!(api.kind, InstanceKind::Project));
        assert_eq!(api.project_name(), Some("api"));
    }

    #[test]
    fn test_ancestors() {
        let module = create_test_module();

        let ancestors = module.ancestors(Path::new("projects/api"));
        assert_eq!(ancestors.len(), 2);
        assert_eq!(ancestors[0], PathBuf::from("projects"));
        assert_eq!(ancestors[1], PathBuf::from("."));

        let root_ancestors = module.ancestors(Path::new("."));
        assert_eq!(root_ancestors, [] as [std::path::PathBuf; 0]);
    }

    #[test]
    fn test_is_inherited() {
        let module = create_test_module();

        // api's owners should be inherited (same as root)
        assert!(module.is_inherited(Path::new("projects/api"), "owners"));

        // web's owners should NOT be inherited (different from root)
        assert!(!module.is_inherited(Path::new("projects/web"), "owners"));

        // env is the same, so should be inherited
        assert!(module.is_inherited(Path::new("projects/api"), "env"));
    }

    #[test]
    fn test_instance_kind_display() {
        assert_eq!(InstanceKind::Base.to_string(), "Base");
        assert_eq!(InstanceKind::Project.to_string(), "Project");
    }

    #[test]
    fn test_instance_deserialize() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct TestConfig {
            name: String,
            env: std::collections::HashMap<String, String>,
        }

        let instance = Instance {
            path: PathBuf::from("test/path"),
            kind: InstanceKind::Project,
            value: json!({
                "name": "my-project",
                "env": { "FOO": "bar" }
            }),
            output_ref_deps: vec![],
        };

        let config: TestConfig = instance.deserialize().unwrap();
        assert_eq!(config.name, "my-project");
        assert_eq!(config.env.get("FOO"), Some(&"bar".to_string()));
    }

    #[test]
    fn test_instance_deserialize_error() {
        #[derive(Debug, Deserialize)]
        struct RequiredFields {
            #[serde(rename = "required_field")]
            _required_field: String,
        }

        let instance = Instance {
            path: PathBuf::from("test/path"),
            kind: InstanceKind::Base,
            value: json!({}), // Missing required field
            output_ref_deps: vec![],
        };

        let result: crate::Result<RequiredFields> = instance.deserialize();
        assert!(result.is_err());

        let err = result.unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("test/path"),
            "Error should mention path: {}",
            msg
        );
        assert!(
            msg.contains("RequiredFields"),
            "Error should mention target type: {}",
            msg
        );
    }

    #[test]
    fn test_instance_deserialize_error_includes_field_path_and_vars_hint() {
        let instance = Instance {
            path: PathBuf::from("projects/klustered.dev"),
            kind: InstanceKind::Project,
            value: json!({
                "name": "klustered.dev",
                "vars": {
                    "BROKEN": {
                        "unexpected": "shape"
                    }
                }
            }),
            output_ref_deps: vec![],
        };

        let result: crate::Result<Project> = instance.deserialize();
        assert!(result.is_err());

        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("at `vars") && msg.contains("BROKEN"),
            "Error should include field path to invalid env key: {}",
            msg
        );
        assert!(
            msg.contains("Hint: `vars` values must be"),
            "Error should include env value hint: {}",
            msg
        );
    }

    // ==========================================================================
    // Additional ModuleEvaluation tests
    // ==========================================================================

    #[test]
    fn test_module_evaluation_empty() {
        let module = ModuleEvaluation::from_raw(
            PathBuf::from("/test"),
            HashMap::new(),
            crate::module::ModuleEvaluationOptions {
                project_paths: vec![],
                references: None,
            },
        );

        assert_eq!(module.base_count(), 0);
        assert_eq!(module.project_count(), 0);
        assert!(module.root_instance().is_none());
    }

    #[test]
    fn test_module_evaluation_root_only() {
        let mut raw = HashMap::new();
        raw.insert(".".to_string(), json!({"key": "value"}));

        let module = ModuleEvaluation::from_raw(
            PathBuf::from("/test"),
            raw,
            crate::module::ModuleEvaluationOptions {
                project_paths: vec![],
                references: None,
            },
        );

        assert_eq!(module.base_count(), 1);
        assert_eq!(module.project_count(), 0);
        assert!(module.root_instance().is_some());
    }

    #[test]
    fn test_module_evaluation_get_nonexistent() {
        let module = ModuleEvaluation::from_raw(
            PathBuf::from("/test"),
            HashMap::new(),
            crate::module::ModuleEvaluationOptions {
                project_paths: vec![],
                references: None,
            },
        );

        assert!(module.get(Path::new("nonexistent")).is_none());
    }

    #[test]
    fn test_module_evaluation_multiple_projects() {
        let mut raw = HashMap::new();
        raw.insert("proj1".to_string(), json!({"name": "proj1"}));
        raw.insert("proj2".to_string(), json!({"name": "proj2"}));
        raw.insert("proj3".to_string(), json!({"name": "proj3"}));

        let project_paths = vec![
            "proj1".to_string(),
            "proj2".to_string(),
            "proj3".to_string(),
        ];

        let module = ModuleEvaluation::from_raw(
            PathBuf::from("/test"),
            raw,
            crate::module::ModuleEvaluationOptions {
                project_paths,
                references: None,
            },
        );

        assert_eq!(module.project_count(), 3);
        assert_eq!(module.base_count(), 0);
    }

    #[test]
    fn test_module_evaluation_ancestors_deep_path() {
        let module = ModuleEvaluation::from_raw(
            PathBuf::from("/test"),
            HashMap::new(),
            crate::module::ModuleEvaluationOptions {
                project_paths: vec![],
                references: None,
            },
        );

        let ancestors = module.ancestors(Path::new("a/b/c/d"));
        assert_eq!(ancestors.len(), 4);
        assert_eq!(ancestors[0], PathBuf::from("a/b/c"));
        assert_eq!(ancestors[1], PathBuf::from("a/b"));
        assert_eq!(ancestors[2], PathBuf::from("a"));
        assert_eq!(ancestors[3], PathBuf::from("."));
    }

    #[test]
    fn test_module_evaluation_is_inherited_no_child() {
        let module = ModuleEvaluation::from_raw(
            PathBuf::from("/test"),
            HashMap::new(),
            crate::module::ModuleEvaluationOptions {
                project_paths: vec![],
                references: None,
            },
        );

        // Non-existent child should return false
        assert!(!module.is_inherited(Path::new("nonexistent"), "field"));
    }

    #[test]
    fn test_module_evaluation_is_inherited_no_field() {
        let mut raw = HashMap::new();
        raw.insert("child".to_string(), json!({"other": "value"}));

        let module = ModuleEvaluation::from_raw(
            PathBuf::from("/test"),
            raw,
            crate::module::ModuleEvaluationOptions {
                project_paths: vec![],
                references: None,
            },
        );

        // Child exists but doesn't have the field
        assert!(!module.is_inherited(Path::new("child"), "missing_field"));
    }

    // ==========================================================================
    // Instance tests
    // ==========================================================================

    #[test]
    fn test_instance_get_field() {
        let instance = Instance {
            path: PathBuf::from("test"),
            kind: InstanceKind::Project,
            value: json!({
                "name": "my-project",
                "version": "1.0.0"
            }),
            output_ref_deps: vec![],
        };

        assert_eq!(instance.field("name"), Some(&json!("my-project")));
        assert_eq!(instance.field("version"), Some(&json!("1.0.0")));
        assert!(instance.field("nonexistent").is_none());
    }

    #[test]
    fn test_instance_has_field() {
        let instance = Instance {
            path: PathBuf::from("test"),
            kind: InstanceKind::Project,
            value: json!({"name": "test", "env": {}}),
            output_ref_deps: vec![],
        };

        assert!(instance.has_field("name"));
        assert!(instance.has_field("env"));
        assert!(!instance.has_field("missing"));
    }

    #[test]
    fn test_instance_project_name_base() {
        let instance = Instance {
            path: PathBuf::from("test"),
            kind: InstanceKind::Base,
            value: json!({"name": "should-be-ignored"}),
            output_ref_deps: vec![],
        };

        // Base instances don't return project name even if they have one
        assert!(instance.project_name().is_none());
    }

    #[test]
    fn test_instance_project_name_missing() {
        let instance = Instance {
            path: PathBuf::from("test"),
            kind: InstanceKind::Project,
            value: json!({}),
            output_ref_deps: vec![],
        };

        assert!(instance.project_name().is_none());
    }

    #[test]
    fn test_instance_clone() {
        let instance = Instance {
            path: PathBuf::from("original"),
            kind: InstanceKind::Project,
            value: json!({"name": "test"}),
            output_ref_deps: vec![],
        };

        let cloned = instance.clone();
        assert_eq!(cloned.path, instance.path);
        assert_eq!(cloned.kind, instance.kind);
        assert_eq!(cloned.value, instance.value);
    }

    #[test]
    fn test_instance_serialize() {
        let instance = Instance {
            path: PathBuf::from("test/path"),
            kind: InstanceKind::Project,
            value: json!({"name": "my-project"}),
            output_ref_deps: vec![],
        };

        let json = serde_json::to_string(&instance).unwrap();
        assert!(json.contains("test/path"));
        assert!(json.contains("Project"));
        assert!(json.contains("my-project"));
    }

    // ==========================================================================
    // InstanceKind tests
    // ==========================================================================

    #[test]
    fn test_instance_kind_equality() {
        assert_eq!(InstanceKind::Base, InstanceKind::Base);
        assert_eq!(InstanceKind::Project, InstanceKind::Project);
        assert_ne!(InstanceKind::Base, InstanceKind::Project);
    }

    #[test]
    fn test_instance_kind_copy() {
        let kind = InstanceKind::Project;
        let copied = kind;
        assert_eq!(kind, copied);
    }

    #[test]
    fn test_instance_kind_serialize() {
        let base_json = serde_json::to_string(&InstanceKind::Base).unwrap();
        let project_json = serde_json::to_string(&InstanceKind::Project).unwrap();

        assert!(base_json.contains("Base"));
        assert!(project_json.contains("Project"));
    }

    #[test]
    fn test_instance_kind_deserialize() {
        let base: InstanceKind = serde_json::from_str("\"Base\"").unwrap();
        let project: InstanceKind = serde_json::from_str("\"Project\"").unwrap();

        assert_eq!(base, InstanceKind::Base);
        assert_eq!(project, InstanceKind::Project);
    }

    #[test]
    fn test_from_raw_parts_injects_task_source_metadata() {
        let mut raw = HashMap::new();
        raw.insert(
            "projects/web".to_string(),
            json!({
                "name": "web",
                "tasks": {
                    "build": {
                        "command": "bun",
                        "args": ["run", "build"],
                        "hermetic": false
                    },
                    "deploy": {
                        "type": "group",
                        "main": {
                            "command": "bun",
                            "args": ["x", "wrangler", "deploy"],
                            "hermetic": false
                        }
                    }
                }
            }),
        );

        let mut sources = SourceMap::new();
        sources.insert(
            "projects/web/tasks.build".to_string(),
            SourceLocation {
                file: "projects/web/env.cue".to_string(),
                line: 10,
                column: 1,
            },
        );
        sources.insert(
            "projects/web/tasks.deploy".to_string(),
            SourceLocation {
                file: "projects/web/env.cue".to_string(),
                line: 20,
                column: 1,
            },
        );

        let module = ModuleEvaluation::from_raw_parts(ModuleEvaluationInput {
            root: PathBuf::from("/test/repo"),
            raw_instances: raw,
            project_paths: vec!["projects/web".to_string()],
            metadata: ModuleEvaluationMetadata {
                sources: Some(sources),
                ..ModuleEvaluationMetadata::default()
            },
        });

        let project = module
            .get(Path::new("projects/web"))
            .expect("project should exist")
            .deserialize::<Project>()
            .expect("project should deserialize");

        let TaskNode::Task(task) = project.tasks.get("build").expect("build task should exist")
        else {
            panic!("build should be a single task");
        };

        assert_eq!(
            task.source.as_ref().map(|source| source.file.as_str()),
            Some("projects/web/env.cue")
        );

        let deploy = project
            .tasks
            .get("deploy")
            .and_then(TaskNode::as_group)
            .expect("deploy should be a task group");
        let main = deploy
            .children
            .get("main")
            .and_then(TaskNode::as_task)
            .expect("deploy.main should be a single task");

        assert_eq!(
            main.source.as_ref().map(|source| source.file.as_str()),
            Some("projects/web/env.cue")
        );
    }

    #[test]
    fn test_from_raw_parts_prefers_authored_task_field_source_over_schema_source() {
        let mut raw = HashMap::new();
        raw.insert(
            "nix".to_string(),
            json!({
                "name": "nix",
                "tasks": {
                    "update": {
                        "description": "Update flake inputs",
                        "hermetic": false,
                        "script": "test -f flake.lock",
                        "scriptShell": "sh"
                    }
                }
            }),
        );

        let mut sources = SourceMap::new();
        sources.insert(
            "nix/tasks.update".to_string(),
            SourceLocation {
                file: "/cache/github.com/cuenv/cuenv/schema/core.cue".to_string(),
                line: 23,
                column: 1,
            },
        );
        sources.insert(
            "nix/tasks.update.description".to_string(),
            SourceLocation {
                file: "nix/env.cue".to_string(),
                line: 22,
                column: 1,
            },
        );
        sources.insert(
            "nix/tasks.update.hermetic".to_string(),
            SourceLocation {
                file: "nix/env.cue".to_string(),
                line: 25,
                column: 1,
            },
        );

        let module = ModuleEvaluation::from_raw_parts(ModuleEvaluationInput {
            root: PathBuf::from("/test/repo"),
            raw_instances: raw,
            project_paths: vec!["nix".to_string()],
            metadata: ModuleEvaluationMetadata {
                sources: Some(sources),
                ..ModuleEvaluationMetadata::default()
            },
        });

        let project = module
            .get(Path::new("nix"))
            .expect("project should exist")
            .deserialize::<Project>()
            .expect("project should deserialize");

        let TaskNode::Task(task) = project
            .tasks
            .get("update")
            .expect("update task should exist")
        else {
            panic!("update should be a single task");
        };

        assert_eq!(
            task.source.as_ref().map(|source| source.file.as_str()),
            Some("nix/env.cue")
        );
    }

    #[test]
    fn test_from_raw_parts_injects_definition_and_caller_metadata() {
        let mut raw = HashMap::new();
        raw.insert(
            "apps/web".to_string(),
            json!({
                "name": "web",
                "tasks": {
                    "build": {
                        "command": "bun",
                        "args": ["run", "build"],
                        "hermetic": false
                    }
                }
            }),
        );

        let mut sources = SourceMap::new();
        sources.insert(
            "apps/web/tasks.build".to_string(),
            SourceLocation {
                file: "templates/bun/env.cue".to_string(),
                line: 7,
                column: 1,
            },
        );

        let mut caller_sources = SourceMap::new();
        caller_sources.insert(
            "apps/web/tasks.build".to_string(),
            SourceLocation {
                file: "apps/web/env.cue".to_string(),
                line: 12,
                column: 1,
            },
        );

        let module = ModuleEvaluation::from_raw_parts(ModuleEvaluationInput {
            root: PathBuf::from("/test/repo"),
            raw_instances: raw,
            project_paths: vec!["apps/web".to_string()],
            metadata: ModuleEvaluationMetadata {
                sources: Some(sources),
                caller_sources: Some(caller_sources),
                ..ModuleEvaluationMetadata::default()
            },
        });

        let project = module
            .get(Path::new("apps/web"))
            .expect("project should exist")
            .deserialize::<Project>()
            .expect("project should deserialize");

        let TaskNode::Task(task) = project.tasks.get("build").expect("build task should exist")
        else {
            panic!("build should be a single task");
        };

        assert_eq!(
            task.source.as_ref().map(|source| source.file.as_str()),
            Some("templates/bun/env.cue")
        );
        assert_eq!(
            task.caller_source
                .as_ref()
                .map(|source| source.file.as_str()),
            Some("apps/web/env.cue")
        );
    }

    #[test]
    fn test_from_raw_parts_uses_descendant_caller_metadata_for_imported_tasks() {
        let mut raw = HashMap::new();
        raw.insert(
            "server".to_string(),
            json!({
                "name": "server",
                "tasks": {
                    "clippy": {
                        "command": "cargo",
                        "args": ["clippy", "--all-targets"],
                        "inputs": ["Cargo.toml", "src"],
                        "dir": {
                            "from": "caller"
                        },
                        "hermetic": true
                    }
                }
            }),
        );

        let mut sources = SourceMap::new();
        sources.insert(
            "server/tasks.clippy.command".to_string(),
            SourceLocation {
                file: "/cache/github.com/cuenv/cuenv/contrib/rust/tasks.cue".to_string(),
                line: 41,
                column: 1,
            },
        );

        let mut caller_sources = SourceMap::new();
        caller_sources.insert(
            "server/tasks.clippy.dir.from".to_string(),
            SourceLocation {
                file: "server/env.cue".to_string(),
                line: 269,
                column: 1,
            },
        );
        caller_sources.insert(
            "server/tasks.clippy.args[0]".to_string(),
            SourceLocation {
                file: "server/env.cue".to_string(),
                line: 270,
                column: 1,
            },
        );

        let module = ModuleEvaluation::from_raw_parts(ModuleEvaluationInput {
            root: PathBuf::from("/test/repo"),
            raw_instances: raw,
            project_paths: vec!["server".to_string()],
            metadata: ModuleEvaluationMetadata {
                sources: Some(sources),
                caller_sources: Some(caller_sources),
                ..ModuleEvaluationMetadata::default()
            },
        });

        let project = module
            .get(Path::new("server"))
            .expect("project should exist")
            .deserialize::<Project>()
            .expect("project should deserialize");

        let TaskNode::Task(task) = project
            .tasks
            .get("clippy")
            .expect("clippy task should exist")
        else {
            panic!("clippy should be a single task");
        };

        assert_eq!(
            task.source.as_ref().map(|source| source.file.as_str()),
            Some("/cache/github.com/cuenv/cuenv/contrib/rust/tasks.cue")
        );
        assert_eq!(
            task.caller_source
                .as_ref()
                .map(|source| source.file.as_str()),
            Some("server/env.cue")
        );
    }
}
