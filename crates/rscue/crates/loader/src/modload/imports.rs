//! Header-only import collection for Go's modimports and modpkgload.

use std::collections::BTreeSet;
use std::fs::{self, DirEntry};
use std::path::Path;

use super::{TidyError, read_error};
use crate::module::{go_quote, parse_import_path};
use crate::scanner::{BuildAttr, FastHeaderScanner, TidyHeader, eval_build_expr, parse_build_expr};

/// Ports modimports.AllImports over modimports.AllModuleFiles, with tidy's
/// withoutIgnoredFiles filter.
pub(super) fn all_imports(root: &Path) -> Result<Vec<String>, TidyError> {
    let mut imports = BTreeSet::new();
    walk_module(root, Path::new(""), &mut imports)?;
    Ok(imports.into_iter().collect())
}

/// Ports modimports.yieldAllModFiles with the default WalkOptions.
fn walk_module(root: &Path, dir: &Path, imports: &mut BTreeSet<String>) -> Result<(), TidyError> {
    let entries = read_dir(root, dir)?;
    if !dir.as_os_str().is_empty() && entries.iter().any(|entry| entry.file_name() == "cue.mod") {
        return Ok(());
    }
    let mut children = Vec::new();
    for entry in entries {
        let name = entry.file_name();
        let text = name.to_string_lossy();
        if is_hidden(&text) || text == "cue.mod" {
            continue;
        }
        let path = dir.join(&name);
        if is_dir(&entry, &path)? {
            children.push(path);
        } else if text.ends_with(".cue") {
            let header = read_header(root, &path)?;
            if should_include(&path, &header, false) {
                add_imports(&path, header, imports)?;
            }
        }
    }
    for child in children {
        walk_module(root, &child, imports)?;
    }
    Ok(())
}

pub(super) struct PackageImports {
    pub(super) imports: Option<Vec<String>>,
    pub(super) excluded: usize,
}

/// Ports modimports.PackageFiles and its import filtering in modpkgload.load.
pub(super) fn package_imports(
    root: &Path,
    dir: &Path,
    qualifier: &str,
    external: bool,
) -> Result<PackageImports, TidyError> {
    let in_cue_mod = dir.iter().any(|part| part == "cue.mod");
    let mut imports = BTreeSet::new();
    let mut packages = BTreeSet::new();
    let mut found = false;
    let mut excluded = 0;
    for (depth, dir) in dir.ancestors().enumerate() {
        let entries = read_dir(root, dir)?;
        let in_module_root = entries.iter().any(|entry| entry.file_name() == "cue.mod");
        for entry in entries {
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if is_hidden(&text) || !text.ends_with(".cue") {
                continue;
            }
            let path = dir.join(&name);
            if is_dir(&entry, &path)? {
                continue;
            }
            let header = read_header(root, &path)?;
            let package = header.header.package.as_deref().unwrap_or("");
            if depth == 0 {
                if qualifier != "*" && package != qualifier {
                    continue;
                }
                if !package.is_empty() {
                    packages.insert(package.to_owned());
                }
            } else if !packages.contains(package) {
                continue;
            }
            if should_include(&path, &header, external) {
                found = true;
                add_imports(&path, header, &mut imports)?;
            } else {
                excluded += 1;
            }
        }
        if packages.is_empty() || in_cue_mod || in_module_root {
            break;
        }
    }
    Ok(PackageImports {
        imports: found.then(|| imports.into_iter().collect()),
        excluded,
    })
}

/// Ports the build-attribute filter in modload.loader.shouldIncludePkgFile.
fn should_include(path: &Path, header: &TidyHeader, external: bool) -> bool {
    if matches!(header.header.build_attr, Some(BuildAttr::Ignore { .. })) {
        return false;
    }
    if !external {
        return true;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if header.duplicate_if || name.ends_with("_tool.cue") || name.ends_with("_test.cue") {
        return false;
    }
    if let Some(BuildAttr::If { expr_src, .. }) = &header.header.build_attr {
        let expression = expr_src
            .lines()
            .map(|line| line.split_once("//").map_or(line, |(before, _)| before))
            .collect::<Vec<_>>()
            .join("\n");
        return parse_build_expr(path, &expression)
            .is_ok_and(|expr| eval_build_expr(&expr, &|_| false));
    }
    true
}

/// Ports canonical path collection in modimports.AllImports.
fn add_imports(
    path: &Path,
    header: TidyHeader,
    imports: &mut BTreeSet<String>,
) -> Result<(), TidyError> {
    if let Some(token) = header.invalid_import {
        return Err(format!(
            "invalid import path {} in {}",
            go_quote(&token, '"'),
            path.display()
        )
        .into());
    }
    imports.extend(
        header
            .header
            .imports
            .iter()
            .map(|import| parse_import_path(&import.raw_path).canonical().to_string()),
    );
    Ok(())
}

fn read_dir(root: &Path, dir: &Path) -> Result<Vec<DirEntry>, TidyError> {
    let relative = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let error = |err| read_error(&relative.to_string_lossy(), &err);
    let mut entries = fs::read_dir(root.join(relative))
        .map_err(error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(error)?;
    entries.sort_unstable_by_key(DirEntry::file_name);
    Ok(entries)
}

fn read_header(root: &Path, path: &Path) -> Result<TidyHeader, TidyError> {
    let bytes =
        fs::read(root.join(path)).map_err(|err| read_error(&path.to_string_lossy(), &err))?;
    let header = FastHeaderScanner.scan_tidy_header(path, &String::from_utf8_lossy(&bytes));
    if header.unexpected_nul {
        return Err("readByte: unexpected NUL in input".to_owned().into());
    }
    Ok(header)
}

fn is_dir(entry: &DirEntry, path: &Path) -> Result<bool, TidyError> {
    entry
        .file_type()
        .map(|kind| kind.is_dir())
        .map_err(|err| read_error(&path.to_string_lossy(), &err).into())
}

/// Ports modimports.isHidden.
fn is_hidden(name: &str) -> bool {
    name.starts_with(['.', '_'])
}
