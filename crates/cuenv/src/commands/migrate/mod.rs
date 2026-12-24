//! `cuenv migrate env`: rewrite the 0.x project `env` as `vars` and pulls.
//!
//! The old `env` delivered every variable to every task, script, service,
//! command and shell, except where a policy withheld it. The new form
//! delivers a variable only to a consumer that names it in its own `env`. The
//! command therefore does two things: it moves the old `env` into `vars`
//! (environment and context blocks become `schema.#Scoped` values), and it
//! writes, for each consumer, the pulls that keep delivering what it received
//! before.
//!
//! The old forms are read from the evaluated project, so the command works
//! while the project still uses the schema it was written against. The
//! rewrite is made on the source text by byte span: whatever the command does
//! not replace is left exactly as written. A file the command cannot rewrite
//! safely is left alone and reported with its line.

mod legacy;
mod module;
mod pulls;
mod render;
mod source;
mod state;
mod verify;

use crate::commands::{convert_engine_error, env_file};
use cuengine::{InstanceFailures, ModuleEvalOptions};
use cuenv_core::{DryRun, Error, Result};
use legacy::{Context, LegacyEnv, Scope, parse_contexts};
use regex::Regex;
use serde_json::Value;
use source::{Problem, SourceFile};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// What `cuenv migrate env` is asked to do.
#[derive(Debug, Clone)]
pub struct MigrateEnvOptions {
    /// A directory of the CUE module: the project there, and every project
    /// below it.
    pub path: PathBuf,
    /// The CUE package to evaluate.
    pub package: String,
    /// Whether to leave the files alone and only show the changes.
    pub dry_run: DryRun,
    /// A cuenv checkout whose `schema` and `contrib` check the rewritten
    /// files, when the module's own schema predates `vars`.
    pub schema: Option<PathBuf>,
}

/// What the command did.
#[derive(Debug)]
pub struct MigrateEnvOutcome {
    /// What to print.
    pub report: String,
    /// Whether anything could not be migrated.
    pub incomplete: bool,
}

/// A change to one file's text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edit {
    /// First byte replaced.
    start: usize,
    /// One past the last byte replaced.
    end: usize,
    /// The text that goes there.
    text: String,
}

/// One project instance of the module.
struct Instance {
    /// The directory, relative to the module root; empty for the root.
    dir: String,
    /// The exported project.
    json: Value,
    /// The files of the package that make it up, relative to the module root.
    files: Vec<String>,
}

impl Instance {
    fn is_project(&self) -> bool {
        self.json.get("name").is_some()
    }
}

/// A parsed file and what the command found in it.
struct FileState {
    source: SourceFile,
    findings: source::Findings,
    edits: Vec<Edit>,
}

/// Run `cuenv migrate env`.
///
/// # Errors
///
/// Returns an error when the module cannot be found or evaluated, or a file
/// cannot be read or written.
pub fn execute_migrate_env(options: &MigrateEnvOptions) -> Result<MigrateEnvOutcome> {
    let path = options.path.canonicalize().map_err(|error| {
        Error::configuration(format!("cannot read {}: {error}", options.path.display()))
    })?;
    let module_root = env_file::require_cue_module_root(&path)?;
    let instances = load_instances_of_module(&module_root, &options.package)?;
    let mut run = Run::new(&module_root, instances, &options.package)?;
    run.plan();
    // A module in which no project was found has nothing to migrate: moving the
    // dependency alone would break the project files this run never read.
    if !run.instances.iter().any(Instance::is_project) {
        run.problems
            .entry("cue.mod/module.cue".to_string())
            .or_default()
            .push(Problem {
                line: 0,
                message: format!(
                    "no project found in the CUE package `{package}`, so nothing was migrated and the dependency was left as it is; pass --package NAME if your project files use another package",
                    package = options.package
                ),
            });
    }
    let outcome = run.finish(options.dry_run, options.schema.as_deref())?;
    Ok(outcome)
}

/// Evaluate the module. One that lists both majors of cuenv, as
/// `cue mod get ...@latest` leaves it, does not evaluate as it is, so it is
/// read from a scratch copy that keeps the `@v0` entry: its old `env` is what
/// has to be read. Nothing in the module is changed here.
fn load_instances_of_module(module_root: &Path, package: &str) -> Result<Vec<Instance>> {
    let old_only = std::fs::read_to_string(module_root.join("cue.mod/module.cue"))
        .ok()
        .and_then(|text| module::old_schema_only(&text));
    let Some(old_only) = old_only else {
        return load_instances(module_root, package);
    };
    let scratch = tempfile::tempdir().map_err(|error| {
        Error::configuration(format!("cannot create a scratch directory: {error}"))
    })?;
    let texts = BTreeMap::from([("cue.mod/module.cue".to_string(), old_only)]);
    let overrides = verify::Overrides {
        texts: &texts,
        schema: None,
    };
    verify::copy_module(module_root, scratch.path(), &overrides).map_err(|error| {
        Error::configuration(format!("cannot copy the module for evaluation: {error}"))
    })?;
    load_instances(scratch.path(), package)
}

fn load_instances(module_root: &Path, package: &str) -> Result<Vec<Instance>> {
    let evaluation = ModuleEvalOptions {
        recursive: true,
        package_name: Some(package.to_string()),
        instance_failures: InstanceFailures::Fail,
        ..Default::default()
    };
    let result = cuengine::evaluate_module(module_root, package, Some(&evaluation))
        .map_err(convert_engine_error)?;
    let mut instances: Vec<Instance> = result
        .instances
        .into_iter()
        .map(|(key, json)| {
            let dir = if key == "." { String::new() } else { key };
            let absolute = module_root.join(&dir);
            let files = cuengine::instance_sources(module_root, &absolute, package)
                .map_or_default(|sources| sources.files);
            Instance { dir, json, files }
        })
        .collect();
    instances.sort_by(|a, b| {
        a.dir
            .matches('/')
            .count()
            .cmp(&b.dir.matches('/').count())
            .then_with(|| a.dir.cmp(&b.dir))
    });
    Ok(instances)
}

/// Whether `ancestor` is a directory above (or equal to) `dir`.
fn is_ancestor_dir(ancestor: &str, dir: &str) -> bool {
    ancestor.is_empty() || dir == ancestor || dir.starts_with(&format!("{ancestor}/"))
}

fn dir_of(file: &str) -> &str {
    file.rfind('/').map_or("", |at| &file[..at])
}

/// What to do about an inline pipeline task that lacks variables.
const INLINE_TASK_ADVICE: &str = "An inline task in a pipeline is a copy that the pulls on the project's own tasks do not reach: pull the variables in its own `env` with `NAME: vars.NAME`, or name the project's task in the pipeline";

/// A run over one module.
struct Run<'module> {
    module_root: &'module Path,
    package: &'module str,
    instances: Vec<Instance>,
    files: BTreeMap<String, FileState>,
    /// Problems that stop a file, by file.
    problems: BTreeMap<String, Vec<Problem>>,
    /// What the rewrite leaves for a person to finish, by file: the rest is
    /// still written.
    unfinished: BTreeMap<String, Vec<Problem>>,
    /// What the rewrite cannot keep exactly, by file.
    notes: BTreeMap<String, Vec<Problem>>,
    /// Files that move together: all or none are rewritten.
    groups: Groups,
    /// Instances that were rewritten.
    touched: BTreeSet<String>,
    /// Files with references to the old `env` that are rewritten with it.
    env_ref_files: BTreeSet<String>,
    /// The infrastructure contexts already written, by file and name.
    emitted_contexts: BTreeSet<(String, String)>,
}

#[derive(Default)]
struct Groups {
    parent: HashMap<String, String>,
}

impl Groups {
    fn find(&mut self, file: &str) -> String {
        let parent = self
            .parent
            .entry(file.to_string())
            .or_insert_with(|| file.to_string())
            .clone();
        if parent == file {
            return parent;
        }
        let root = self.find(&parent);
        self.parent.insert(file.to_string(), root.clone());
        root
    }

    fn join(&mut self, a: &str, b: &str) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.parent.insert(a, b);
        }
    }
}

impl<'module> Run<'module> {
    fn new(
        module_root: &'module Path,
        instances: Vec<Instance>,
        package: &'module str,
    ) -> Result<Self> {
        let mut run = Self {
            module_root,
            package,
            instances,
            files: BTreeMap::new(),
            problems: BTreeMap::new(),
            unfinished: BTreeMap::new(),
            notes: BTreeMap::new(),
            groups: Groups::default(),
            touched: BTreeSet::new(),
            env_ref_files: BTreeSet::new(),
            emitted_contexts: BTreeSet::new(),
        };
        run.parse_files()?;
        run.scan_removed_definitions();
        Ok(run)
    }

    fn parse_files(&mut self) -> Result<()> {
        let delete: Vec<String> = self
            .instances
            .iter()
            .flat_map(|instance| {
                legacy::parse_contexts(instance.json.get("contexts"))
                    .into_iter()
                    .filter(|(_, context)| matches!(context, Context::TaskFilter(_)))
                    .map(|(name, _)| name)
            })
            .collect();
        let wanted: BTreeSet<String> = self
            .instances
            .iter()
            .flat_map(|instance| instance.files.iter().cloned())
            .filter(|file| {
                std::path::Path::new(file)
                    .extension()
                    .is_some_and(|ext| ext == "cue")
                    && !file.ends_with(".gen.cue")
                    && !file.starts_with("cue.mod/")
            })
            .collect();
        for file in wanted {
            let text = std::fs::read_to_string(self.module_root.join(&file))
                .map_err(|error| Error::configuration(format!("cannot read {file}: {error}")))?;
            let source = match SourceFile::parse(text) {
                Ok(source) => source,
                Err(message) => {
                    self.problems
                        .entry(file.clone())
                        .or_default()
                        .push(Problem { line: 0, message });
                    continue;
                }
            };
            if source.package().as_deref() != Some(self.package) {
                continue;
            }
            let findings = source.find(&delete);
            self.files.insert(
                file.clone(),
                FileState {
                    source,
                    findings,
                    edits: Vec::new(),
                },
            );
        }
        for instance in &mut self.instances {
            instance.files.retain(|file| self.files.contains_key(file));
        }
        Ok(())
    }

    /// Definitions the 1.0 schema no longer has, used in any file of the
    /// module. `#Environment` was a map of variables, so a struct written
    /// without it means the same; the others have no replacement and are
    /// reported where they are used.
    fn scan_removed_definitions(&mut self) {
        let Ok(import) = Regex::new(
            r#"(?m)^[ \t]*(?:import[ \t]+)?(?:(\w+)[ \t]+)?"github\.com/cuenv/cuenv/schema""#,
        ) else {
            return;
        };
        let walker = walkdir::WalkDir::new(self.module_root)
            .into_iter()
            .filter_entry(|entry| {
                entry.depth() == 0
                    || ![
                        ".git",
                        "node_modules",
                        "target",
                        "cue.mod",
                        ".direnv",
                        "result",
                    ]
                    .contains(&entry.file_name().to_string_lossy().as_ref())
            });
        for entry in walker.filter_map(std::result::Result::ok) {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "cue")
                || path.to_string_lossy().ends_with(".gen.cue")
            {
                continue;
            }
            let Ok(relative) = path.strip_prefix(self.module_root) else {
                continue;
            };
            let file = relative.to_string_lossy().replace('\\', "/");
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let Some(alias) = import
                .captures(&text)
                .map(|captures| captures.get(1).map_or("schema", |m| m.as_str()).to_string())
            else {
                continue;
            };
            let Ok(uses) = Regex::new(&format!(
                r"\b{}\.#(Environment|EnvironmentVariableWithPolicies|Env|Policy|InfrastructureAction)\b(\s*&\s*)?",
                regex::escape(&alias)
            )) else {
                continue;
            };
            let mut edits = Vec::new();
            let mut problems = Vec::new();
            for found in uses.captures_iter(&text) {
                let Some(whole) = found.get(0) else {
                    continue;
                };
                let line_start = text[..whole.start()].rfind('\n').map_or(0, |at| at + 1);
                if text[line_start..whole.start()].contains("//") {
                    continue;
                }
                let name = &found[1];
                let followed_by_struct =
                    found.get(2).is_some() && text[whole.end()..].trim_start().starts_with('{');
                if name == "Environment" && followed_by_struct {
                    // The definition stays open, as `#Environment` was: a
                    // closed one would close `vars` wherever it is embedded.
                    let open = whole.end() + text[whole.end()..].find('{').unwrap_or(0) + 1;
                    edits.push(Edit {
                        start: whole.start(),
                        end: whole.end(),
                        text: String::new(),
                    });
                    edits.push(Edit {
                        start: open,
                        end: open,
                        text: "\n\t...\n".to_string(),
                    });
                } else {
                    problems.push(Problem {
                        line: source::line_of(&text, whole.start()),
                        message: format!(
                            "`{alias}.#{name}` is not in the 1.0 schema{}",
                            match name {
                                "Environment" =>
                                    ": write the variables as a plain struct (or `[string]: schema.#EnvironmentVariable`)",
                                "Policy" | "EnvironmentVariableWithPolicies" | "InfrastructureAction" =>
                                    ": policies are gone; pull the variable only in the consumers that were allowed it",
                                _ => ": use `vars` and pulls",
                            }
                        ),
                    });
                }
            }
            if edits.is_empty() && problems.is_empty() {
                continue;
            }
            if !self.files.contains_key(&file) {
                let Ok(source) = SourceFile::parse(text) else {
                    continue;
                };
                let findings = source.find(&[]);
                self.files.insert(
                    file.clone(),
                    FileState {
                        source,
                        findings,
                        edits: Vec::new(),
                    },
                );
            }
            if let Some(state) = self.files.get_mut(&file) {
                state.edits.extend(edits);
            }
            if !problems.is_empty() {
                self.problems.entry(file).or_default().extend(problems);
            }
        }
    }

    /// Work out every edit.
    fn plan(&mut self) {
        let projects: Vec<usize> = (0..self.instances.len()).collect();
        // Which files move together.
        for index in &projects {
            let instance = &self.instances[*index];
            if instance.json.get("env").is_none() && !state::has_state_context(&instance.json) {
                continue;
            }
            let own: Vec<String> = instance
                .files
                .iter()
                .filter(|file| {
                    let findings = &self.files[*file].findings;
                    findings.env_decls.len()
                        + findings.context_decls.len()
                        + findings.env_refs.len()
                        > 0
                })
                .cloned()
                .collect();
            if instance.json.get("env").is_some() {
                for file in &own {
                    if !self.files[file].findings.env_refs.is_empty() {
                        self.env_ref_files.insert(file.clone());
                    }
                }
            }
            let anchor = pulls::anchor_file(instance, &self.files);
            let mut all = own;
            all.extend(anchor);
            for pair in all.windows(2) {
                self.groups.join(&pair[0], &pair[1]);
            }
        }
        let scoped = self.scoped_names();
        self.convert_env_decls(&scoped);
        self.check_coverage();
        self.check_inline_pipeline_tasks();
        self.check_inline_twins();
        self.add_pulls();
        state::rewrite_all(self);
        self.add_schema_imports();
        self.hoist_vars();
        // Unreadable files stop their group.
        let blocked: Vec<String> = self.problems.keys().cloned().collect();
        for file in blocked {
            self.groups.find(&file);
        }
    }

    /// Files whose `vars` are all conditional get an unconditional `vars`
    /// beside them, because CUE resolves a name only against fields declared
    /// outside comprehensions.
    fn hoist_vars(&mut self) {
        for state in self.files.values_mut() {
            let Some(at) = state.findings.hoist_vars_at else {
                continue;
            };
            if state.edits.iter().any(|edit| edit.text.contains("vars")) {
                state.edits.push(Edit {
                    start: at,
                    end: at,
                    text: "// The variables below exist only when the condition holds; this keeps the name\n// `vars` resolvable for every project that unifies with this file.\nvars: {}\n\n".to_string(),
                });
            }
        }
    }

    /// Files that now use `schema.` but do not import the schema get the import.
    fn add_schema_imports(&mut self) {
        for state in self.files.values_mut() {
            let Some(at) = state.findings.import_at else {
                continue;
            };
            if state.edits.iter().any(|edit| edit.text.contains("schema.")) {
                state.edits.push(Edit {
                    start: at,
                    end: at,
                    text: "\n\nimport \"github.com/cuenv/cuenv/schema\"".to_string(),
                });
            }
        }
    }

    /// The variables that must be scoped values wherever they are declared,
    /// because one of the files that declare them gives them environments.
    fn scoped_names(&mut self) -> BTreeMap<String, BTreeSet<String>> {
        let mut scoped: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let instances: Vec<usize> = (0..self.instances.len()).collect();
        for index in instances {
            let instance = &self.instances[index];
            let contexts = legacy::parse_contexts(instance.json.get("contexts"));
            let files: Vec<String> = instance.files.clone();
            let mut names = BTreeSet::new();
            for file in &files {
                for decl in &self.files[file].findings.env_decls {
                    for leaf in &decl.leaves {
                        if let source::Leaf::Variable { arm, name, .. } = leaf
                            && render::is_scoping(arm, &contexts)
                        {
                            names.insert(name.clone());
                        }
                    }
                }
            }
            if names.is_empty() {
                continue;
            }
            for file in files {
                let root = self.groups.find(&file);
                scoped
                    .entry(root)
                    .or_default()
                    .extend(names.iter().cloned());
            }
        }
        scoped
    }

    fn convert_env_decls(&mut self, scoped: &BTreeMap<String, BTreeSet<String>>) {
        let own_dirs: HashMap<String, usize> = self
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| (instance.dir.clone(), index))
            .collect();
        let none = BTreeSet::new();
        let files: Vec<String> = self.files.keys().cloned().collect();
        for file in files {
            let contexts = own_dirs.get(dir_of(&file)).map_or_default(|index| {
                legacy::parse_contexts(self.instances[*index].json.get("contexts"))
            });
            let root = self.groups.find(&file);
            let names = scoped.get(&root).unwrap_or(&none);
            let (infra, regexes) = own_dirs
                .get(dir_of(&file))
                .map_or_default(|index| infrastructure_plans(&self.instances[*index].json));
            let splits = own_dirs.get(dir_of(&file)).map_or_default(|index| {
                let json = &self.instances[*index].json;
                json.get("env")
                    .and_then(|env| LegacyEnv::parse(env).ok())
                    .map_or_default(|legacy| {
                        legacy.splits(&legacy::parse_contexts(json.get("contexts")))
                    })
            });
            let state = &self.files[&file];
            let schema = state.findings.schema_alias.clone();
            let render = render::Render {
                splits: &splits,
                schema: schema.as_deref(),
                scoped: names,
                contexts: &contexts,
                infra: &infra,
            };
            let mut edits = Vec::new();
            let mut problems = Vec::new();
            let mut notes = Vec::new();
            for decl in &state.findings.env_decls {
                match render::vars_block(decl, &render) {
                    Ok(rendered) => {
                        let mut text = rendered.text;
                        for context in &rendered.contexts {
                            let Some((regex, exists)) = regexes.get(context) else {
                                continue;
                            };
                            if !exists
                                && self
                                    .emitted_contexts
                                    .insert((file.clone(), context.clone()))
                            {
                                let _ = write!(
                                    text,
                                    "\n{}contexts: {context}: {}.#When & {{infrastructure: \"{regex}\"}}",
                                    decl.indent,
                                    schema.as_deref().unwrap_or("schema"),
                                );
                            }
                        }
                        edits.push(Edit {
                            start: decl.start,
                            end: decl.end,
                            text,
                        });
                        notes.extend(rendered.notes);
                    }
                    Err(found) => problems.extend(found),
                }
            }
            if self.env_ref_files.contains(&file) {
                for reference in &state.findings.env_refs {
                    match &reference.name {
                        Some(name) if !names.contains(name) => edits.push(Edit {
                            start: reference.start,
                            end: reference.end,
                            text: format!("vars.{name}"),
                        }),
                        Some(name) => edits.push(Edit {
                            start: reference.start,
                            end: reference.end,
                            text: format!("vars.{name}.default"),
                        }),
                        None => problems.push(Problem {
                            line: reference.line,
                            message: "this uses the whole `env` struct; there is no project-level `env` of delivered values any more, so name the variables with `vars.NAME`".to_string(),
                        }),
                    }
                }
            }
            for context in &state.findings.context_decls {
                edits.push(Edit {
                    start: context.start,
                    end: context.end,
                    text: String::new(),
                });
            }
            let state = self.files.get_mut(&file);
            if let Some(state) = state {
                state.edits.extend(edits);
            }
            if !problems.is_empty() {
                self.problems
                    .entry(file.clone())
                    .or_default()
                    .extend(problems);
            }
            if !notes.is_empty() {
                self.notes.entry(file).or_default().extend(notes);
            }
        }
    }

    /// Every variable of an instance's old `env` must be written in one of
    /// its files, or the rewrite would drop it.
    fn check_coverage(&mut self) {
        for index in 0..self.instances.len() {
            let instance = &self.instances[index];
            let Some(env) = instance.json.get("env") else {
                continue;
            };
            let legacy = match LegacyEnv::parse(env) {
                Ok(legacy) => legacy,
                Err(message) => {
                    let file = instance.files.first().cloned().unwrap_or_default();
                    self.problems
                        .entry(file)
                        .or_default()
                        .push(Problem { line: 0, message });
                    continue;
                }
            };
            let mut seen: BTreeSet<(legacy::Arm, String)> = BTreeSet::new();
            let mut whole: BTreeSet<String> = BTreeSet::new();
            for file in &instance.files {
                for decl in &self.files[file].findings.env_decls {
                    for leaf in &decl.leaves {
                        match leaf {
                            source::Leaf::Variable { arm, name, .. } => {
                                seen.insert((arm.clone(), name.clone()));
                            }
                            source::Leaf::WholeContext { context, .. } => {
                                whole.insert(context.clone());
                            }
                        }
                    }
                }
            }
            let missing: Vec<String> = legacy
                .entries
                .iter()
                .filter(|entry| {
                    !seen.contains(&(entry.arm.clone(), entry.name.clone()))
                        && !matches!(&entry.arm, legacy::Arm::Context { name, environment: None } if whole.contains(name))
                })
                .map(|entry| format!("{} ({:?})", entry.name, entry.arm))
                .collect();
            if !missing.is_empty() {
                let file = instance
                    .files
                    .iter()
                    .find(|f| !self.files[*f].findings.env_decls.is_empty())
                    .or_else(|| instance.files.first())
                    .cloned()
                    .unwrap_or_default();
                self.problems.entry(file).or_default().push(Problem {
                    line: 0,
                    message: format!(
                        "`env` of the project in `{}` has variables that no `env:` declaration in its files writes out (they come from a reference, a comprehension or another package): {}",
                        instance.dir,
                        missing.join(", ")
                    ),
                });
            }
        }
    }

    /// A task written inline in a pipeline is a copy that the pulls on the
    /// project's own tasks do not reach. When the old `env` delivered a
    /// variable to it, say where, and leave the files alone.
    fn check_inline_pipeline_tasks(&mut self) {
        let mut module: Option<Vec<(String, usize)>> = None;
        for index in 0..self.instances.len() {
            let instance = &self.instances[index];
            let Some(env) = instance.json.get("env") else {
                continue;
            };
            let Ok(legacy) = LegacyEnv::parse(env) else {
                continue;
            };
            let contexts = parse_contexts(instance.json.get("contexts"));
            let inline = legacy::inline_pipeline_tasks(&instance.json);
            let infos: Vec<legacy::TaskInfo> =
                inline.iter().map(|task| task.info.clone()).collect();
            let scope = Scope {
                env: &legacy,
                contexts: &contexts,
                tasks: &infos,
            };
            let mut reports: Vec<String> = Vec::new();
            for task in &inline {
                let consumer = legacy::Consumer {
                    kind: legacy::ConsumerKind::Task,
                    name: task.info.name.clone(),
                };
                let selection = legacy::Selection {
                    environment: task.environment.as_deref(),
                    ..legacy::Selection::default()
                };
                let missing: Vec<String> = scope
                    .resolve(&consumer, &selection)
                    .into_keys()
                    .filter(|name| !task.info.env.contains_key(name))
                    .collect();
                if !missing.is_empty() {
                    reports.push(format!(
                        "in `{}`: `{}` still needs {}. {INLINE_TASK_ADVICE}",
                        instance.dir,
                        task.info.name,
                        missing.join(", ")
                    ));
                }
            }
            if reports.is_empty() {
                continue;
            }
            let (file, line) = self.pipelines_declaration(index, &mut module);
            for message in reports {
                self.unfinished
                    .entry(file.clone())
                    .or_default()
                    .push(Problem { line, message });
            }
        }
    }

    /// After the migration an inline pipeline task has no old `env` to be
    /// compared with. It is still a copy of a task of the project, and it
    /// must pull what that task pulls.
    fn check_inline_twins(&mut self) {
        let mut module: Option<Vec<(String, usize)>> = None;
        for index in 0..self.instances.len() {
            let instance = &self.instances[index];
            if !instance.is_project() || instance.json.get("env").is_some() {
                continue;
            }
            let tasks = legacy::leaf_tasks(instance.json.get("tasks"));
            let mut reports: Vec<String> = Vec::new();
            for inline in legacy::inline_pipeline_tasks(&instance.json) {
                let Some(twin) = tasks.iter().find(|task| {
                    task.command.is_some()
                        && task.command == inline.info.command
                        && task.args == inline.info.args
                }) else {
                    continue;
                };
                let missing: Vec<&String> = twin
                    .env
                    .keys()
                    .filter(|name| !inline.info.env.contains_key(*name))
                    .collect();
                if !missing.is_empty() {
                    reports.push(format!(
                        "in `{}`: `{}` still needs {}, which its twin `tasks.{}` pulls. {INLINE_TASK_ADVICE}",
                        instance.dir,
                        inline.info.name,
                        missing
                            .iter()
                            .map(|name| name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        twin.name
                    ));
                }
            }
            if reports.is_empty() {
                continue;
            }
            let (file, line) = self.pipelines_declaration(index, &mut module);
            for message in reports {
                self.unfinished
                    .entry(file.clone())
                    .or_default()
                    .push(Problem { line, message });
            }
        }
    }

    /// Where the inline tasks of an instance are written: the first file of
    /// the instance, else of the module, whose `pipelines` declaration has an
    /// entry of `tasks` that is not a quoted name. A definition imported from
    /// another package is found in the module even when it is not one of the
    /// instance's files, but a directory that is another project's own is
    /// not searched.
    fn pipelines_declaration(
        &self,
        index: usize,
        module: &mut Option<Vec<(String, usize)>>,
    ) -> (String, usize) {
        let instance = &self.instances[index];
        for file in &instance.files {
            if let Some(line) = source::inline_pipeline_task_line(self.files[file].source.text()) {
                return (file.clone(), line);
            }
        }
        let other_projects: BTreeSet<&str> = self
            .instances
            .iter()
            .filter(|other| other.dir != instance.dir && other.is_project())
            .map(|other| other.dir.as_str())
            .collect();
        let found = module.get_or_insert_with(|| self.module_inline_pipeline_lines());
        for (file, line) in found.iter() {
            if !other_projects.contains(dir_of(file)) {
                return (file.clone(), *line);
            }
        }
        (instance.files.first().cloned().unwrap_or_default(), 0)
    }

    /// Every `.cue` file of the module with an inline pipeline task, and the
    /// line, in path order.
    fn module_inline_pipeline_lines(&self) -> Vec<(String, usize)> {
        let mut found = Vec::new();
        let walker = walkdir::WalkDir::new(self.module_root)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| {
                entry.depth() == 0
                    || ![
                        ".git",
                        "node_modules",
                        "target",
                        "cue.mod",
                        ".direnv",
                        "result",
                    ]
                    .contains(&entry.file_name().to_string_lossy().as_ref())
            });
        for entry in walker.filter_map(std::result::Result::ok) {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "cue") {
                continue;
            }
            let Ok(relative) = path.strip_prefix(self.module_root) else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            if let Some(line) = source::inline_pipeline_task_line(&text) {
                found.push((relative.to_string_lossy().replace('\\', "/"), line));
            }
        }
        found
    }

    fn add_pulls(&mut self) {
        let mut emitted: HashMap<(String, legacy::Consumer), BTreeSet<String>> = HashMap::new();
        for index in 0..self.instances.len() {
            let instance = &self.instances[index];
            if !instance.is_project() || instance.json.get("env").is_none() {
                continue;
            }
            let ancestors: Vec<String> = self
                .instances
                .iter()
                .filter(|other| {
                    other.dir != instance.dir && is_ancestor_dir(&other.dir, &instance.dir)
                })
                .map(|other| other.dir.clone())
                .collect();
            let plan = pulls::plan(instance, &ancestors, &mut emitted);
            let Some(anchor_file) = pulls::anchor_file(instance, &self.files) else {
                self.problems
                    .entry(instance.files.first().cloned().unwrap_or_default())
                    .or_default()
                    .push(Problem {
                        line: 0,
                        message: format!(
                            "no file in `{}` declares the project, so there is nowhere to write its pulls",
                            instance.dir
                        ),
                    });
                continue;
            };
            let state = &self.files[&anchor_file];
            let environments = pulls::undeclared_environments(instance, &self.files);
            let Some(anchor) = state.findings.anchor.clone() else {
                continue;
            };
            let text = pulls::insertion(&plan, &environments, &anchor);
            for note in plan.notes {
                self.notes
                    .entry(anchor_file.clone())
                    .or_default()
                    .push(note);
            }
            if text.is_empty() {
                continue;
            }
            self.touched.insert(instance.dir.clone());
            if let Some(state) = self.files.get_mut(&anchor_file) {
                state.edits.push(Edit {
                    start: anchor.offset,
                    end: anchor.offset,
                    text,
                });
            }
        }
    }

    /// Apply or show the edits.
    fn finish(mut self, dry_run: DryRun, schema: Option<&Path>) -> Result<MigrateEnvOutcome> {
        let mut report = String::new();
        let mut incomplete = false;
        let mut new_texts: BTreeMap<String, String> = BTreeMap::new();
        let files: Vec<String> = self.files.keys().cloned().collect();
        let mut blocked_groups: BTreeSet<String> = BTreeSet::new();
        for file in self.problems.keys().cloned().collect::<Vec<_>>() {
            blocked_groups.insert(self.groups.find(&file));
        }
        for file in &files {
            let state = &self.files[file];
            if state.edits.is_empty() {
                continue;
            }
            let group = self.groups.find(file);
            if blocked_groups.contains(&group) {
                continue;
            }
            match apply_edits(state.source.text(), &state.edits) {
                Ok(text) => {
                    let (text, removed) = source::prune_unused_lets(state.source.text(), text);
                    if !removed.is_empty() {
                        self.notes.entry(file.clone()).or_default().push(Problem {
                            line: 0,
                            message: format!(
                                "removed `let {}`: nothing refers to it any more, and CUE rejects an unused `let`",
                                removed.join("`, `let ")
                            ),
                        });
                    }
                    new_texts.insert(file.clone(), text);
                }
                Err(message) => {
                    self.problems
                        .entry(file.clone())
                        .or_default()
                        .push(Problem { line: 0, message });
                    blocked_groups.insert(group);
                }
            }
        }
        // A group with a failed file writes nothing.
        new_texts.retain(|file, _| {
            let group = self.groups.find(file);
            !blocked_groups.contains(&group)
        });

        // The dependency on cuenv moves to the 1.0 module path with the rest.
        let module_file = "cue.mod/module.cue";
        let mut module_text = None;
        if let Ok(old) = std::fs::read_to_string(self.module_root.join(module_file)) {
            match module::update(&old) {
                Ok(Some(new)) => module_text = Some((old, new)),
                Ok(None) => {}
                Err(message) => {
                    self.problems
                        .entry(module_file.to_string())
                        .or_default()
                        .push(Problem { line: 0, message });
                    blocked_groups.insert(self.groups.find(module_file));
                }
            }
        }

        let held = !blocked_groups.is_empty();
        let verification = if new_texts.is_empty() {
            verify::Verification::default()
        } else if held {
            verify::Verification {
                failures: Vec::new(),
                checked: "not verified: some files could not be migrated, and the rest cannot be checked while they still use the old form".to_string(),
            }
        } else {
            verify::check(&verify::Check {
                module_root: self.module_root,
                package: self.package,
                instances: &self.instances,
                new_texts: &new_texts,
                schema,
            })
        };
        for (file, message) in &verification.failures {
            self.problems
                .entry(file.clone())
                .or_default()
                .push(Problem {
                    line: 0,
                    message: message.clone(),
                });
            let group = self.groups.find(file);
            blocked_groups.insert(group);
        }
        new_texts.retain(|file, _| {
            let group = self.groups.find(file);
            !blocked_groups.contains(&group)
        });

        for (file, text) in &new_texts {
            let old = self.files[file].source.text();
            let _ = writeln!(report, "{file}");
            let diff = similar::TextDiff::from_lines(old, text);
            let _ = write!(
                report,
                "{}",
                diff.unified_diff().context_radius(2).header(file, file)
            );
            if dry_run == DryRun::No && !held {
                std::fs::write(self.module_root.join(file), text).map_err(|error| {
                    Error::configuration(format!("cannot write {file}: {error}"))
                })?;
            }
        }

        let mut module_written = 0;
        if let Some((old, new)) = module_text.filter(|_| !held) {
            module_written = 1;
            let _ = writeln!(report, "{module_file}");
            let diff = similar::TextDiff::from_lines(&old, &new);
            let _ = write!(
                report,
                "{}",
                diff.unified_diff()
                    .context_radius(2)
                    .header(module_file, module_file)
            );
            if dry_run == DryRun::No {
                std::fs::write(self.module_root.join(module_file), new).map_err(|error| {
                    Error::configuration(format!("cannot write {module_file}: {error}"))
                })?;
            }
        }

        for (file, notes) in &self.notes {
            for note in notes {
                let at = if note.line == 0 {
                    String::new()
                } else {
                    format!(":{}", note.line)
                };
                // What a project loses silently is a warning.
                let kind = if note.message.starts_with("exec:") {
                    "warning"
                } else {
                    "note"
                };
                let _ = writeln!(report, "{kind}: {file}{at}: {}", note.message);
            }
        }
        for (file, problems) in &self.unfinished {
            incomplete = true;
            for problem in problems {
                let at = if problem.line == 0 {
                    String::new()
                } else {
                    format!(":{}", problem.line)
                };
                let _ = writeln!(report, "INCOMPLETE: {file}{at}: {}", problem.message);
            }
        }
        let unfinished = incomplete;
        for (file, problems) in &self.problems {
            incomplete = true;
            for problem in problems {
                let at = if problem.line == 0 {
                    String::new()
                } else {
                    format!(":{}", problem.line)
                };
                let _ = writeln!(report, "NOT MIGRATED: {file}{at}: {}", problem.message);
            }
        }
        let verb = if dry_run == DryRun::Yes || held {
            "would rewrite"
        } else {
            "rewrote"
        };
        if held && dry_run == DryRun::No {
            let _ = writeln!(
                report,
                "nothing was written: fix the files marked NOT MIGRATED, then run the command again"
            );
        }
        let _ = writeln!(
            report,
            "{verb} {} file(s){}",
            new_texts.len() + module_written,
            if self.problems.is_empty() && unfinished {
                "; some inline pipeline tasks are still INCOMPLETE, see above"
            } else if incomplete {
                "; some files could not be migrated, see above"
            } else {
                ""
            }
        );
        if !verification.checked.is_empty() {
            let _ = write!(report, "{}", verification.checked);
            if unfinished {
                let _ = write!(
                    report,
                    ", except the inline pipeline tasks reported INCOMPLETE"
                );
            }
            let _ = writeln!(report);
        }
        Ok(MigrateEnvOutcome { report, incomplete })
    }
}

/// The plan for each limited variable, and each context's `#When` regex with
/// whether the project already defines it.
type InfrastructurePlans = (
    BTreeMap<String, render::InfraPlan>,
    BTreeMap<String, (String, bool)>,
);

/// What to do with each variable that the old `env` limited to some
/// infrastructure actions, and the `#When` regex of each context it uses,
/// with whether the project already defines that context.
fn infrastructure_plans(project: &serde_json::Value) -> InfrastructurePlans {
    let mut plans = BTreeMap::new();
    let mut regexes = BTreeMap::new();
    let Some(env) = project.get("env") else {
        return (plans, regexes);
    };
    let Ok(legacy) = LegacyEnv::parse(env) else {
        return (plans, regexes);
    };
    let defined = project
        .get("contexts")
        .and_then(serde_json::Value::as_object);
    for name in legacy.names() {
        match legacy.infrastructure_limit(&name) {
            legacy::InfrastructureLimit::Open => {}
            legacy::InfrastructureLimit::Unsupported(message) => {
                plans.insert(name, render::InfraPlan::Unsupported(message));
            }
            legacy::InfrastructureLimit::Only(actions) => {
                let regex = actions.join("|");
                let existing = defined.and_then(|contexts| {
                    contexts.iter().find_map(|(context, body)| {
                        let fields = body.as_object()?;
                        (fields.len() == 1
                            && fields
                                .get("infrastructure")
                                .and_then(serde_json::Value::as_str)
                                == Some(regex.as_str()))
                        .then(|| context.clone())
                    })
                });
                let (context, exists) = match existing {
                    Some(context) => (context, true),
                    None => (
                        format!("infra_{}", actions.join("_").replace('-', "_")),
                        false,
                    ),
                };
                regexes.insert(context.clone(), (regex, exists));
                plans.insert(name, render::InfraPlan::Context(context));
            }
        }
    }
    (plans, regexes)
}

/// Apply edits, which must not overlap.
fn apply_edits(text: &str, edits: &[Edit]) -> std::result::Result<String, String> {
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by_key(|edit| (edit.start, edit.end));
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for edit in sorted {
        if edit.start < at {
            return Err("two rewrites overlap".to_string());
        }
        out.push_str(&text[at..edit.start]);
        out.push_str(&edit.text);
        at = edit.end;
    }
    out.push_str(&text[at..]);
    Ok(out)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
