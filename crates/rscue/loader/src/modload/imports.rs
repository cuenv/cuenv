//! Header-only import collection for Go's modimports and modpkgload.

use std::collections::BTreeSet;
use std::path::Path;

use rscue_core::{DirEntry, FileSystem};

use super::{TidyError, read_error};
use crate::module::{go_quote, parse_import_path};
use crate::scanner::{BuildAttr, FastHeaderScanner, TidyHeader, eval_build_expr, parse_build_expr};

/// Ports modimports.AllImports over modimports.AllModuleFiles, with tidy's
/// withoutIgnoredFiles filter.
pub(super) fn all_imports(fs: &impl FileSystem, root: &Path) -> Result<Vec<String>, TidyError> {
    let mut imports = BTreeSet::new();
    walk_module(WalkModuleArgs {
        fs,
        root,
        dir: Path::new(""),
        imports: &mut imports,
    })?;
    Ok(imports.into_iter().collect())
}

struct WalkModuleArgs<'a0, 'a1, 'a2, 'a3, Impl0: FileSystem> {
    fs: &'a0 Impl0,
    root: &'a1 Path,
    dir: &'a2 Path,
    imports: &'a3 mut BTreeSet<String>,
}

/// Ports modimports.yieldAllModFiles with the default WalkOptions.
fn walk_module(
    WalkModuleArgs {
        fs,
        root,
        dir,
        imports,
    }: WalkModuleArgs<'_, '_, '_, '_, impl FileSystem>,
) -> Result<(), TidyError> {
    let entries = read_dir(fs, root, dir)?;
    if !dir.as_os_str().is_empty() && entries.iter().any(|entry| entry.file_name == "cue.mod") {
        return Ok(());
    }
    let mut children = Vec::new();
    for entry in entries {
        let text = &entry.file_name;
        if is_hidden(text) || text == "cue.mod" {
            continue;
        }
        let path = dir.join(entry.path.file_name().unwrap_or_default());
        if entry.is_dir {
            children.push(path);
        } else if std::path::Path::new(text)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
        {
            let header = read_header(fs, root, &path)?;
            if should_include(&path, &header, External::No) {
                add_imports(&path, header, imports)?;
            }
        }
    }
    for child in children {
        walk_module(WalkModuleArgs {
            fs,
            root,
            dir: &child,
            imports,
        })?;
    }
    Ok(())
}

pub(super) struct PackageImports {
    pub(super) imports: Option<Vec<String>>,
    pub(super) excluded: usize,
}

/// Arguments for [`package_imports`].
pub(super) struct PackageImportsArgs<'a0, 'a1, 'a2, 'a3, Impl0: FileSystem> {
    /// The `fs` argument.
    pub(super) fs: &'a0 Impl0,
    /// The `root` argument.
    pub(super) root: &'a1 Path,
    /// The `dir` argument.
    pub(super) dir: &'a2 Path,
    /// The `qualifier` argument.
    pub(super) qualifier: &'a3 str,
    /// The `external` argument.
    pub(super) external: bool,
}

/// Ports modimports.PackageFiles and its import filtering in modpkgload.load.
pub(super) fn package_imports(
    PackageImportsArgs {
        fs,
        root,
        dir,
        qualifier,
        external,
    }: PackageImportsArgs<'_, '_, '_, '_, impl FileSystem>,
) -> Result<PackageImports, TidyError> {
    let in_cue_mod = dir.iter().any(|part| part == "cue.mod");
    let mut imports = BTreeSet::new();
    let mut packages = BTreeSet::new();
    let mut found = false;
    let mut excluded = 0;
    for (depth, dir) in dir.ancestors().enumerate() {
        let entries = read_dir(fs, root, dir)?;
        let in_module_root = entries.iter().any(|entry| entry.file_name == "cue.mod");
        for entry in entries {
            let text = &entry.file_name;
            if is_hidden(text)
                || !std::path::Path::new(text)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
            {
                continue;
            }
            let path = dir.join(entry.path.file_name().unwrap_or_default());
            if entry.is_dir {
                continue;
            }
            let header = read_header(fs, root, &path)?;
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
            if should_include(
                &path,
                &header,
                if external {
                    External::Yes
                } else {
                    External::No
                },
            ) {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum External {
    Yes,
    No,
}

/// Ports the build-attribute filter in modload.loader.shouldIncludePkgFile.
fn should_include(path: &Path, header: &TidyHeader, external: External) -> bool {
    let external = matches!(external, External::Yes);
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

fn read_dir(fs: &impl FileSystem, root: &Path, dir: &Path) -> Result<Vec<DirEntry>, TidyError> {
    let relative = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let mut entries = fs
        .read_dir(&root.join(relative))
        .map_err(|error| read_error(&relative.to_string_lossy(), error))?;
    entries.sort_unstable_by(|left, right| left.path.file_name().cmp(&right.path.file_name()));
    Ok(entries)
}

fn read_header(fs: &impl FileSystem, root: &Path, path: &Path) -> Result<TidyHeader, TidyError> {
    let source = fs
        .read_source(&root.join(path))
        .map_err(|error| read_error(&path.to_string_lossy(), error))?;
    let header = FastHeaderScanner.scan_tidy_header(path, &source);
    if header.unexpected_nul {
        return Err("readByte: unexpected NUL in input".to_owned().into());
    }
    Ok(header)
}

/// Ports modimports.isHidden.
fn is_hidden(name: &str) -> bool {
    name.starts_with(['.', '_'])
}
