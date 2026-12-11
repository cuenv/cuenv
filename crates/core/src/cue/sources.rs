//! Module dependency inspection (`module_dependency_version`) and
//! source/import graph discovery (`instance_sources`, `instance_sources_with`).

use super::directories::is_loadable_cue_filename;
use super::engine::{
    CompiledLoadedSet, compile_loaded_packages, create_loader, evaluate_single_package_value,
    validate_package_arg, validate_path_arg,
};
use super::export::{ErrorFormatContext, export_strict_json, lookup_path};
use super::paths::{
    ParsedCuePath, absolute_path, lexical_normalize, module_base_path, module_relative,
    parse_source_field_paths,
};
use super::types::{
    AncestorInstance, ImportedInstance, InstanceSources, ModuleDependencyVersion, SourcesRequest,
};
use super::{CueEngineError, Result};
use rscue_core::{InMemorySourceMap, SourceFile, SourceMap, VecDiagnosticSink};
use rscue_evaluator::embed::embed_patterns_in_ast;
use rscue_loader::{
    CueModFileParser, FastHeaderScanner, HeaderScanner, LoadOptions, LoadResult, LoadedPackage,
    ModFileParser, PackageLoader,
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

/// Extract a module dependency version from `cue.mod/module.cue`.
///
/// # Errors
///
/// Returns an error if the inputs are invalid or `cue.mod/module.cue` cannot be parsed.
pub fn module_dependency_version(
    module_root: &Path,
    dependency_path: &str,
) -> Result<ModuleDependencyVersion> {
    validate_path_arg(module_root, "module_root")?;
    if dependency_path.is_empty() || dependency_path.contains('\0') {
        return Err(CueEngineError::configuration(
            "dependency_path must be non-empty and contain no NUL bytes",
        ));
    }

    let abs_root = absolute_path(module_root)?;
    let mod_file_path = abs_root.join("cue.mod").join("module.cue");
    if !mod_file_path.is_file() {
        return Ok(ModuleDependencyVersion { version: None });
    }

    let source = fs::read_to_string(&mod_file_path).map_err(|error| {
        CueEngineError::cue_parse(
            &mod_file_path,
            format!("failed to read cue.mod/module.cue: {error}"),
        )
    })?;
    let parsed = CueModFileParser
        .parse_mod_file(&mod_file_path, &source)
        .map_err(|error| CueEngineError::cue_parse(&mod_file_path, error.to_string()))?;

    let target_base = module_base_path(dependency_path);
    let version = parsed.deps.iter().find_map(|(dep_key, dep)| {
        let base = module_base_path(dep_key);
        if base == target_base {
            dep.v.clone()
        } else {
            None
        }
    });

    Ok(ModuleDependencyVersion { version })
}

/// Discover every `.cue` file and `@embed` input an instance depends on inside `module_root`.
///
/// # Errors
///
/// Returns an error if the inputs are invalid or the instance cannot be loaded.
pub fn instance_sources(
    module_root: &Path,
    directory: &Path,
    package_name: &str,
) -> Result<InstanceSources> {
    instance_sources_with(
        module_root,
        directory,
        SourcesRequest {
            package_name,
            fields: &[],
        },
    )
}

/// Discover the `.cue` files, `@embed` inputs, and (when `request.fields` is non-empty)
/// every transitively imported package with the concrete values of `request.fields`.
///
/// # Errors
///
/// Returns an error if the inputs or field paths are invalid or the instance cannot be loaded.
pub fn instance_sources_with(
    module_root: &Path,
    directory: &Path,
    request: SourcesRequest<'_>,
) -> Result<InstanceSources> {
    validate_path_arg(module_root, "module_root")?;
    validate_path_arg(directory, "directory")?;
    validate_package_arg(request.package_name)?;

    let parsed_fields = parse_source_field_paths(request.fields)?;
    let abs_root = absolute_path(module_root)?;
    let abs_dir = absolute_path(directory)?;

    let mut loader = create_loader(Some(abs_root.clone()), FxHashMap::default())?;
    let target = if request.package_name.is_empty() {
        abs_dir.to_string_lossy().into_owned()
    } else {
        format!("{}:{}", abs_dir.display(), request.package_name)
    };

    let mut source_map = InMemorySourceMap::new();
    let mut load_diags = VecDiagnosticSink::new();
    let load_opts = LoadOptions {
        parallel: false,
        ..LoadOptions::default()
    };

    let load_result = loader
        .load_package(
            &abs_root,
            &target,
            &load_opts,
            &mut source_map,
            &mut load_diags,
        )
        .map_err(|error| CueEngineError::cue_parse(&abs_dir, error.to_string()))?;

    let Some(root_pkg) = load_result.primary() else {
        return Err(CueEngineError::cue_parse(
            &abs_dir,
            format!("no CUE package found in {}", abs_dir.display()),
        ));
    };

    let mut file_set: BTreeSet<String> = BTreeSet::new();
    let mut embed_set: BTreeSet<String> = BTreeSet::new();

    let mut collector = FileEmbedCollector {
        module_root: &abs_root,
        source_map: &source_map,
        file_set: &mut file_set,
        embed_set: &mut embed_set,
    };
    for pkg in &load_result.packages {
        collector.collect(pkg);
    }

    let imports = if parsed_fields.is_empty() {
        Vec::new()
    } else {
        collect_imported_instances(&ImportedInstancesInput {
            module_root: &abs_root,
            loaded: &load_result,
            source_map: &source_map,
            fields: &parsed_fields,
        })
    };

    Ok(InstanceSources {
        files: file_set.into_iter().collect(),
        embeds: embed_set.into_iter().collect(),
        module: root_pkg.module_path.clone().unwrap_or_default(),
        imports,
    })
}

struct FileEmbedCollector<'col> {
    module_root: &'col Path,
    source_map: &'col InMemorySourceMap,
    file_set: &'col mut BTreeSet<String>,
    embed_set: &'col mut BTreeSet<String>,
}

impl FileEmbedCollector<'_> {
    fn collect(&mut self, pkg: &LoadedPackage) {
        for loaded_file in &pkg.files {
            let norm_path = lexical_normalize(&loaded_file.path);
            let Some(rel_file) = module_relative(self.module_root, &norm_path) else {
                continue;
            };
            self.file_set.insert(rel_file);

            let Some(source_file) = self.source_map.get_file(loaded_file.file_id) else {
                continue;
            };
            let mut parse_diags = VecDiagnosticSink::new();
            let (ast_file, ast_arena) = rscue_parser::parse_file(
                loaded_file.file_id,
                source_file.source(),
                &mut parse_diags,
            );
            let patterns = embed_patterns_in_ast(&ast_file, &ast_arena);
            let file_dir = norm_path.parent().unwrap_or(self.module_root);
            for pattern in patterns {
                let joined = lexical_normalize(&file_dir.join(&pattern));
                if let Some(rel_embed) = module_relative(self.module_root, &joined) {
                    self.embed_set.insert(rel_embed);
                }
            }
        }
    }
}

struct ImportedInstancesInput<'input> {
    module_root: &'input Path,
    loaded: &'input LoadResult,
    source_map: &'input InMemorySourceMap,
    fields: &'input [ParsedCuePath],
}

fn collect_imported_instances(input: &ImportedInstancesInput<'_>) -> Vec<ImportedInstance> {
    let Some(&root_idx) = input.loaded.roots.first() else {
        return Vec::new();
    };

    // Compile all loaded packages once so each imported package can be evaluated cleanly
    // in isolation without re-parsing files.
    let compiled = compile_loaded_packages(input.loaded, input.source_map, input.module_root).ok();

    // BFS from root over `resolved_import_map` to preserve first-importer (`imported_by`)
    // and caller-written `import_path`.
    let mut visited_pkgs: FxHashSet<usize> = FxHashSet::default();
    visited_pkgs.insert(root_idx);
    let mut queue: VecDeque<(usize, String, String)> = VecDeque::new();
    ImportEnqueuer {
        loaded: input.loaded,
        importer_path: "",
        visited: &mut visited_pkgs,
        queue: &mut queue,
    }
    .enqueue_from(root_idx);

    let root_module = input
        .loaded
        .primary()
        .and_then(|root_pkg| root_pkg.module_path.as_deref())
        .unwrap_or_default();

    let mut records: Vec<ImportedInstance> = Vec::new();
    while let Some((pkg_idx, raw_import_path, imported_by)) = queue.pop_front() {
        let pkg = &input.loaded.packages[pkg_idx];
        let directory = module_relative(input.module_root, &lexical_normalize(&pkg.dir))
            .unwrap_or_else(|| pkg.dir.to_string_lossy().replace('\\', "/"));
        let is_vendored_in_cue_mod = directory.starts_with("cue.mod/pkg/")
            || directory.starts_with("cue.mod/usr/")
            || directory.starts_with("cue.mod/gen/");
        let module = match pkg.module_path.as_deref() {
            Some(pkg_mod) if !is_vendored_in_cue_mod || pkg_mod != root_module => {
                pkg_mod.to_owned()
            }
            _ if is_vendored_in_cue_mod => raw_import_path
                .split(':')
                .next()
                .unwrap_or_default()
                .to_owned(),
            _ => String::new(),
        };

        let extracted_fields = compiled.as_ref().map_or_else(BTreeMap::new, |set| {
            read_package_fields(
                &PackageFieldQuery {
                    compiled: set,
                    pkg_idx,
                    source_map: input.source_map,
                    module_root: input.module_root,
                },
                input.fields,
            )
        });

        let ancestors = collect_ancestors(input.module_root, pkg, input.fields);

        records.push(ImportedInstance {
            import_path: raw_import_path.clone(),
            imported_by,
            directory,
            package: pkg.package_name.clone().unwrap_or_default(),
            module,
            fields: extracted_fields,
            ancestors,
        });

        ImportEnqueuer {
            loaded: input.loaded,
            importer_path: &raw_import_path,
            visited: &mut visited_pkgs,
            queue: &mut queue,
        }
        .enqueue_from(pkg_idx);
    }

    records.sort_by(|left, right| left.import_path.cmp(&right.import_path));
    records
}

struct ImportEnqueuer<'enq> {
    loaded: &'enq LoadResult,
    importer_path: &'enq str,
    visited: &'enq mut FxHashSet<usize>,
    queue: &'enq mut VecDeque<(usize, String, String)>,
}

impl ImportEnqueuer<'_> {
    fn enqueue_from(&mut self, from_idx: usize) {
        let pkg = &self.loaded.packages[from_idx];
        for (raw_path, canonical_key) in &pkg.resolved_import_map {
            let Some(&dep_idx) = self.loaded.by_key.get(canonical_key) else {
                continue;
            };
            if self.visited.insert(dep_idx) {
                self.queue
                    .push_back((dep_idx, raw_path.clone(), self.importer_path.to_owned()));
            }
        }
    }
}

struct PackageFieldQuery<'query> {
    compiled: &'query CompiledLoadedSet,
    pkg_idx: usize,
    source_map: &'query InMemorySourceMap,
    module_root: &'query Path,
}

fn read_package_fields(
    query: &PackageFieldQuery<'_>,
    fields: &[ParsedCuePath],
) -> BTreeMap<String, serde_json::Value> {
    let mut hir = query.compiled.hir.clone();
    let eval_value =
        evaluate_single_package_value(&mut hir, &query.compiled.packages, query.pkg_idx);
    extract_concrete_fields(
        &eval_value,
        fields,
        &ErrorFormatContext {
            source_map: query.source_map,
            module_root: query.module_root,
            eval_info: None,
        },
    )
}

fn extract_concrete_fields(
    root: &rscue_evaluator::EvaluatedValue,
    fields: &[ParsedCuePath],
    ctx: &ErrorFormatContext<'_>,
) -> BTreeMap<String, serde_json::Value> {
    let mut out = BTreeMap::new();
    for path in fields {
        let Some(value) = lookup_path(root, &path.selectors) else {
            continue;
        };
        let Ok(json_text) = export_strict_json(value, ctx) else {
            continue;
        };
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&json_text) {
            out.insert(path.text.clone(), parsed);
        }
    }
    out
}

fn collect_ancestors(
    module_root: &Path,
    pkg: &LoadedPackage,
    fields: &[ParsedCuePath],
) -> Vec<AncestorInstance> {
    let Some(package_name) = pkg.package_name.as_deref() else {
        return Vec::new();
    };
    if package_name.is_empty() {
        return Vec::new();
    }

    let bound_root = pkg
        .module_root
        .as_deref()
        .map_or_else(|| lexical_normalize(module_root), lexical_normalize);
    let pkg_dir = lexical_normalize(&pkg.dir);
    if pkg_dir == bound_root || !pkg_dir.starts_with(&bound_root) {
        return Vec::new();
    }

    let mut ancestors = Vec::new();
    let mut current = pkg_dir.parent().map(Path::to_path_buf);
    while let Some(dir) = current {
        if !dir.starts_with(&bound_root) {
            break;
        }
        if directory_has_package(&dir, package_name) {
            let evaluator = AncestorFieldEvaluator {
                bound_root: &bound_root,
                package_name,
                fields,
            };
            let extracted = evaluator.evaluate(&dir);
            let rel_dir = module_relative(module_root, &dir)
                .unwrap_or_else(|| dir.to_string_lossy().replace('\\', "/"));
            ancestors.push(AncestorInstance {
                directory: rel_dir,
                fields: extracted,
            });
        }
        if dir == bound_root {
            break;
        }
        current = dir.parent().map(Path::to_path_buf);
    }

    ancestors
}

fn directory_has_package(dir: &Path, package_name: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry_result in entries {
        let Ok(entry) = entry_result else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !is_loadable_cue_filename(&name_str) {
            continue;
        }
        let path = entry.path();
        let Ok(source) = fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(header) = FastHeaderScanner.scan_header(&path, &source)
            && header.package.as_deref() == Some(package_name)
        {
            return true;
        }
    }
    false
}

struct AncestorFieldEvaluator<'eval> {
    bound_root: &'eval Path,
    package_name: &'eval str,
    fields: &'eval [ParsedCuePath],
}

impl AncestorFieldEvaluator<'_> {
    fn evaluate(&self, dir: &Path) -> BTreeMap<String, serde_json::Value> {
        let Ok(mut loader) =
            create_loader(Some(self.bound_root.to_path_buf()), FxHashMap::default())
        else {
            return BTreeMap::new();
        };
        let target = format!("{}:{}", dir.display(), self.package_name);
        let mut source_map = InMemorySourceMap::new();
        let mut load_diags = VecDiagnosticSink::new();
        let load_opts = LoadOptions {
            parallel: false,
            ..LoadOptions::default()
        };
        let Ok(load_result) = loader.load_package(
            self.bound_root,
            &target,
            &load_opts,
            &mut source_map,
            &mut load_diags,
        ) else {
            return BTreeMap::new();
        };
        let Some(&root_idx) = load_result.roots.first() else {
            return BTreeMap::new();
        };
        let Ok(mut compiled) = compile_loaded_packages(&load_result, &source_map, self.bound_root)
        else {
            return BTreeMap::new();
        };
        let eval_value =
            evaluate_single_package_value(&mut compiled.hir, &compiled.packages, root_idx);
        extract_concrete_fields(
            &eval_value,
            self.fields,
            &ErrorFormatContext {
                source_map: &source_map,
                module_root: self.bound_root,
                eval_info: None,
            },
        )
    }
}
