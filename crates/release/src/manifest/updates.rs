use super::CargoManifest;
use crate::error::{Error, Result};
use crate::version::Version;
use std::collections::HashMap;
use std::fs;
use toml_edit::{Item, Value};

impl CargoManifest {
    /// Update the workspace version in the root Cargo.toml.
    ///
    /// This updates `[workspace.package].version`.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, parsed, or written.
    pub fn update_workspace_version(&self, new_version: &Version) -> Result<()> {
        let path = self.root_manifest_path();
        let content = fs::read_to_string(&path).map_err(|e| {
            Error::manifest(
                format!("Failed to read root Cargo.toml: {e}"),
                Some(path.clone()),
            )
        })?;

        let mut doc = content.parse::<toml_edit::DocumentMut>().map_err(|e| {
            Error::manifest(
                format!("Failed to parse root Cargo.toml: {e}"),
                Some(path.clone()),
            )
        })?;

        if let Some(workspace) = doc.get_mut("workspace")
            && let Some(package) = workspace.get_mut("package")
            && let Item::Table(pkg_table) = package
        {
            pkg_table["version"] = toml_edit::value(new_version.to_string());
        } else {
            return Err(Error::manifest(
                "Root manifest is missing [workspace.package] table".to_string(),
                Some(path),
            ));
        }

        fs::write(&path, doc.to_string()).map_err(|e| {
            Error::manifest(format!("Failed to write root Cargo.toml: {e}"), Some(path))
        })?;

        Ok(())
    }

    /// Update workspace dependency versions in the root Cargo.toml.
    ///
    /// This updates versions in `[workspace.dependencies]` for internal crates.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, parsed, or written.
    pub fn update_workspace_dependency_versions(
        &self,
        packages: &HashMap<String, Version>,
    ) -> Result<()> {
        let path = self.root_manifest_path();
        let content = fs::read_to_string(&path).map_err(|e| {
            Error::manifest(
                format!("Failed to read root Cargo.toml: {e}"),
                Some(path.clone()),
            )
        })?;

        let mut doc = content.parse::<toml_edit::DocumentMut>().map_err(|e| {
            Error::manifest(
                format!("Failed to parse root Cargo.toml: {e}"),
                Some(path.clone()),
            )
        })?;

        if let Some(workspace) = doc.get_mut("workspace")
            && let Some(deps) = workspace.get_mut("dependencies")
            && let Item::Table(deps_table) = deps
        {
            for (pkg_name, version) in packages {
                if let Some(dep) = deps_table.get_mut(pkg_name) {
                    update_dependency_version(dep, version);
                }
            }
        }

        fs::write(&path, doc.to_string()).map_err(|e| {
            Error::manifest(format!("Failed to write root Cargo.toml: {e}"), Some(path))
        })?;

        Ok(())
    }
}

fn update_dependency_version(dep: &mut Item, version: &Version) {
    match dep {
        Item::Value(Value::InlineTable(table)) => {
            table.insert("version", new_version_value(version));
        }
        Item::Table(table) => {
            table["version"] = toml_edit::value(version.to_string());
        }
        _ => {}
    }
}

/// Create a new TOML value for a version string.
pub(super) fn new_version_value(version: &Version) -> Value {
    Value::from(version.to_string())
}
/// Sets the version of the given crates in a `Cargo.lock`.
///
/// Only entries without a `source` are touched: those are the workspace's own
/// crates, resolved by path. Entries for registry crates are left alone even
/// when they share a name. Returns how many entries changed. The file is
/// rewritten only when something changed, and its formatting is kept.
///
/// # Errors
///
/// Returns an error if the file cannot be read, parsed, or written.
pub fn update_lockfile_versions(
    lock: &std::path::Path,
    crates: &std::collections::HashSet<String, impl std::hash::BuildHasher>,
    new_version: &Version,
) -> Result<usize> {
    let content = fs::read_to_string(lock).map_err(|e| {
        Error::manifest(
            format!("Failed to read {}: {e}", lock.display()),
            Some(lock.to_path_buf()),
        )
    })?;
    let mut doc = content.parse::<toml_edit::DocumentMut>().map_err(|e| {
        Error::manifest(
            format!("Failed to parse {}: {e}", lock.display()),
            Some(lock.to_path_buf()),
        )
    })?;

    let version = new_version.to_string();
    let mut changed = 0;
    if let Some(packages) = doc
        .get_mut("package")
        .and_then(Item::as_array_of_tables_mut)
    {
        for package in packages.iter_mut() {
            let is_workspace_crate = package.get("source").is_none()
                && package
                    .get("name")
                    .and_then(Item::as_str)
                    .is_some_and(|name| crates.contains(name));
            let stale = package
                .get("version")
                .and_then(Item::as_str)
                .is_some_and(|current| current != version);
            if is_workspace_crate && stale {
                package["version"] = toml_edit::value(version.as_str());
                changed += 1;
            }
        }
    }

    if changed > 0 {
        fs::write(lock, doc.to_string()).map_err(|e| {
            Error::manifest(
                format!("Failed to write {}: {e}", lock.display()),
                Some(lock.to_path_buf()),
            )
        })?;
    }
    Ok(changed)
}

#[cfg(test)]
mod lockfile_tests {
    use super::*;
    use std::collections::HashSet;
    use tempfile::TempDir;

    const LOCK: &str = "# This file is automatically @generated by Cargo.\nversion = 4\n\n\
[[package]]\nname = \"foo\"\nversion = \"1.2.3\"\ndependencies = [\n \"serde\",\n]\n\n\
[[package]]\nname = \"serde\"\nversion = \"1.2.3\"\n\
source = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

    #[test]
    fn updates_only_workspace_crates_and_keeps_formatting() {
        let temp = TempDir::new().unwrap();
        let lock = temp.path().join("Cargo.lock");
        fs::write(&lock, LOCK).unwrap();
        let crates: HashSet<String> = ["foo", "serde"].iter().map(ToString::to_string).collect();

        let changed = update_lockfile_versions(&lock, &crates, &Version::new(1, 3, 0)).unwrap();

        assert_eq!(changed, 1);
        let written = fs::read_to_string(&lock).unwrap();
        // `serde` has a registry source, so its version stays.
        assert_eq!(
            written,
            LOCK.replacen("version = \"1.2.3\"", "version = \"1.3.0\"", 1)
        );
    }

    #[test]
    fn leaves_a_current_lockfile_untouched() {
        let temp = TempDir::new().unwrap();
        let lock = temp.path().join("Cargo.lock");
        fs::write(&lock, LOCK).unwrap();
        let crates: HashSet<String> = ["foo"].iter().map(ToString::to_string).collect();

        let changed = update_lockfile_versions(&lock, &crates, &Version::new(1, 2, 3)).unwrap();

        assert_eq!(changed, 0);
        assert_eq!(fs::read_to_string(&lock).unwrap(), LOCK);
    }
}
