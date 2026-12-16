//! Compares module evaluation on rscue with the Go bridge over the examples.
//! Temporary: it goes away with the Go bridge.

use cuengine::ModuleEvalOptions;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn directories(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(root).expect("read dir").flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("env.cue").is_file() {
            found.push(path);
        }
    }
    found.sort();
    found
}

#[test]
#[ignore = "differential run against the Go bridge"]
fn native_matches_go_on_examples() {
    let repository = repository();
    let mut differences = Vec::new();
    let only = std::env::var("DIFF_ONLY").ok();
    eprintln!("{} examples under {}", directories(&repository.join("examples")).len(), repository.display());
    let whole_module = std::env::var_os("DIFF_ROOT").is_some();
    let targets = if whole_module {
        vec![repository.clone()]
    } else {
        directories(&repository.join("examples"))
    };
    for dir in targets {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        if only.as_deref().is_some_and(|only| only != name) {
            continue;
        }
        let package = std::fs::read_to_string(dir.join("env.cue"))
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("package ").map(|p| p.trim().to_owned()))
            })
            .unwrap_or_else(|| "cuenv".to_owned());
        let options = ModuleEvalOptions {
            with_meta: true,
            with_references: true,
            target_dir: (!whole_module).then(|| dir.display().to_string()),
            package_name: Some(package.clone()),
            ..Default::default()
        };
        let go = cuengine::evaluate_module(&repository, &package, Some(&options));
        let native = cuengine::evaluate_module_native(&repository, &package, Some(&options));
        match (go, native) {
            (Ok(go), Ok(native)) => {
                if go.instances != native.instances {
                    differences.push(format!("{name}: instances differ"));
                    if std::env::var_os("DIFF_VERBOSE").is_some() {
                        for (key, value) in &go.instances {
                            let other = native.instances.get(key);
                            if other != Some(value) {
                                eprintln!(
                                    "--- {name} {key}\ngo:     {}\nnative: {}",
                                    value,
                                    other.map_or("absent".to_owned(), ToString::to_string)
                                );
                            }
                        }
                    }
                }
                if go.projects != native.projects {
                    differences.push(format!("{name}: projects differ"));
                }
                let keys: BTreeSet<&String> = go.meta.keys().chain(native.meta.keys()).collect();
                let (mut field_diffs, mut definition_diffs, mut reference_diffs) = (0, 0, 0);
                for key in keys {
                    let a = go.meta.get(key);
                    let b = native.meta.get(key);
                    let field = |m: Option<&cuengine::FieldMeta>| {
                        m.map(|m| (m.directory.clone(), m.filename.clone(), m.line))
                    };
                    let definition = |m: Option<&cuengine::FieldMeta>| {
                        m.map(|m| {
                            (
                                m.definition_directory.clone(),
                                m.definition_filename.clone(),
                                m.definition_line,
                            )
                        })
                    };
                    let reference = |m: Option<&cuengine::FieldMeta>| m.and_then(|m| m.reference.clone());
                    let wanted = std::env::var("DIFF_KIND").ok();
                    let report = |kind: &str, counter: &mut usize, differs: bool, detail: String| {
                        if differs {
                            *counter += 1;
                            if std::env::var_os("DIFF_VERBOSE").is_some()
                                && wanted.as_deref().is_none_or(|wanted| wanted == kind)
                            {
                                eprintln!("{kind} {name} {key}\n{detail}");
                            }
                        }
                    };
                    report("field", &mut field_diffs, field(a) != field(b), format!("  go:     {:?}\n  native: {:?}", field(a), field(b)));
                    report("definition", &mut definition_diffs, definition(a) != definition(b), format!("  go:     {:?}\n  native: {:?}", definition(a), definition(b)));
                    report("reference", &mut reference_diffs, reference(a) != reference(b), format!("  go:     {:?}\n  native: {:?}", reference(a), reference(b)));
                }
                if field_diffs + definition_diffs + reference_diffs > 0 {
                    differences.push(format!(
                        "{name}: meta differs in {field_diffs} fields, {definition_diffs} definitions, {reference_diffs} references"
                    ));
                }
            }
            (Err(go), Err(native)) => {
                eprintln!("{name}: both fail ({} / {})", first_line(&go.to_string()), first_line(&native.to_string()));
            }
            (Ok(_), Err(native)) => differences.push(format!("{name}: native fails: {}", first_line(&native.to_string()))),
            (Err(go), Ok(_)) => differences.push(format!("{name}: go fails: {}", first_line(&go.to_string()))),
        }
    }
    for line in &differences {
        eprintln!("DIFF {line}");
    }
    assert!(differences.is_empty(), "{} differences", differences.len());
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().chars().take(160).collect()
}
