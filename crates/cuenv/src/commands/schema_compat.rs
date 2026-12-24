//! CUE schema dependency compatibility warnings.

use cuenv_core::Result;
use cuenv_core::cue::discovery;
use semver::Version;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const CUENV_SCHEMA_MODULE: &str = "github.com/cuenv/cuenv";

/// Return the current CLI version.
#[must_use]
pub fn cli_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Find the CUE module root from a command path.
///
/// Missing modules return `Ok(None)` so commands that support no-module mode can
/// continue without a schema dependency check.
///
/// # Errors
///
/// Returns an error if the command path cannot be canonicalized.
pub fn module_root_for_path(path: impl AsRef<Path>) -> Result<Option<PathBuf>> {
    let path = path.as_ref();
    let target_path = path
        .canonicalize()
        .map_err(|e| cuenv_core::Error::io_with_path("canonicalize path", path.to_path_buf(), e))?;

    Ok(discovery::find_cue_module_root(&target_path))
}

/// Warn when the module's cuenv schema dependency differs from the running CLI.
///
/// Missing dependencies are accepted because the module might be this repository
/// itself, an older local checkout, or a module that vendors schema locally.
///
/// # Errors
///
/// Returns an error if the command path cannot be inspected or the dependency
/// metadata cannot be read.
pub fn warn_for_path(path: impl AsRef<Path>) -> Result<()> {
    if let Some(module_root) = module_root_for_path(path)? {
        warn_for_module(&module_root)?;
    }
    Ok(())
}

/// Warn when the module root's cuenv schema dependency differs from the CLI.
///
/// # Errors
///
/// Returns an error if the dependency metadata cannot be read or has an invalid
/// semantic version.
pub fn warn_for_module(module_root: &Path) -> Result<()> {
    let Some(schema_version) = read_schema_dependency_version(module_root)? else {
        return Ok(());
    };

    let ordering = compare_versions(&schema_version, cli_version())?;
    if ordering == Ordering::Equal {
        return Ok(());
    }

    if !first_warning_for(module_root) {
        return Ok(());
    }

    let warning = mismatch_warning(&schema_version, cli_version(), ordering);
    tracing::warn!(
        schema_version,
        cli_version = cli_version(),
        "cuenv schema dependency and CLI version differ"
    );
    cuenv_events::eprintln_redacted(&warning);
    Ok(())
}

/// True the first time `module_root` is warned about in this process: a
/// command that evaluates the module more than once, or fails and tries
/// again, still tells the user once.
fn first_warning_for(module_root: &Path) -> bool {
    match warned_modules().lock() {
        Ok(mut warned) => warned.insert(module_root.to_path_buf()),
        Err(_) => true,
    }
}

fn warned_modules() -> &'static Mutex<HashSet<PathBuf>> {
    static WARNED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    WARNED.get_or_init(Mutex::default)
}

/// True when this process has already warned about `module_root`.
#[cfg(test)]
pub(crate) fn has_warned_about(module_root: &Path) -> bool {
    warned_modules()
        .lock()
        .is_ok_and(|warned| warned.contains(module_root))
}

/// The warning for a schema dependency (`ordering` of schema against CLI)
/// that differs from the running CLI.
///
/// A CLI older than the schema is the likely root cause of whatever fails next
/// (generated provider types, lockfile digests and defaults the CLI predates),
/// so it says which version is needed and that later errors probably follow
/// from this. It stays a warning: consumers bump the schema with `cue mod get`
/// before their CLI pin moves, and the release workflow publishes the CUE
/// module before Homebrew.
fn mismatch_warning(schema_version: &str, cli_version: &str, ordering: Ordering) -> String {
    if ordering == Ordering::Greater {
        let needed = schema_version.trim().trim_start_matches('v');
        return format!(
            "Warning: this module's cuenv schema dependency is {schema_version}, but this cuenv is {cli_version}, which is older. Upgrade cuenv to {needed} or newer; errors that follow, such as a schema digest or lockfile mismatch, most likely come from the older cuenv."
        );
    }
    format!(
        "Warning: cuenv schema dependency is {schema_version}, but the CLI is {cli_version}. Use matching cuenv schema and CLI versions to avoid incompatible behavior."
    )
}

/// Warn about a schema dependency that differs from the CLI, for commands that
/// read the module's lock and imports without evaluating it. Whatever cannot
/// be read is left for the command itself to report.
pub fn warn_if_cli_is_older(module_root: &Path) {
    if let Err(error) = warn_for_module(module_root) {
        tracing::debug!(%error, "cuenv schema dependency check skipped");
    }
}

fn read_schema_dependency_version(module_root: &Path) -> Result<Option<String>> {
    cuengine::module_dependency_version(module_root, CUENV_SCHEMA_MODULE)
        .map(|metadata| metadata.version)
        .map_err(super::module_utils::convert_engine_error)
}

fn compare_versions(left: &str, right: &str) -> Result<Ordering> {
    Ok(parse_version(left)?.cmp(&parse_version(right)?))
}

fn parse_version(version: &str) -> Result<Version> {
    let normalized = version.trim().trim_start_matches('v');
    Version::parse(normalized).map_err(|e| {
        cuenv_core::Error::configuration(format!(
            "Invalid cuenv schema dependency version '{version}' in cue.mod/module.cue: {e}"
        ))
    })
}

/// A schema version one major above the running CLI, whatever it is.
#[cfg(test)]
pub(crate) fn schema_version_above_cli() -> String {
    let cli = parse_version(cli_version()).expect("the CLI version is semantic");
    format!("v{}.0.0", cli.major + 1)
}

/// A module whose schema dependency is `version`, declared under its own major.
#[cfg(test)]
pub(crate) fn module_with_schema(version: &str) -> tempfile::TempDir {
    let major = parse_version(version).expect("a semantic version").major;
    let root = tempfile::tempdir().expect("a temporary directory");
    std::fs::create_dir_all(root.path().join("cue.mod")).expect("cue.mod");
    std::fs::write(
            root.path().join("cue.mod/module.cue"),
            format!(
                "module: \"example.test/mod\"\nlanguage: version: \"v0.18.0\"\ndeps: \"{CUENV_SCHEMA_MODULE}@v{major}\": v: \"{version}\"\n"
            ),
        )
        .expect("module.cue");
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_version_accepts_optional_v_prefix() {
        assert_eq!(
            parse_version("v1.2.3").expect("version"),
            parse_version("1.2.3").expect("version")
        );
    }

    #[test]
    fn compare_versions_orders_semver() {
        assert_eq!(
            compare_versions("v1.2.3", "1.2.3").expect("versions"),
            Ordering::Equal
        );
        assert_eq!(
            compare_versions("1.2.2", "1.2.3").expect("versions"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("v1.3.0", "1.2.3").expect("versions"),
            Ordering::Greater
        );
    }

    #[test]
    fn a_module_is_warned_about_once() {
        let module = Path::new("/modules/warned-once");
        assert!(first_warning_for(module));
        assert!(!first_warning_for(module));
        assert!(first_warning_for(Path::new("/modules/another")));
    }

    #[test]
    fn mismatch_warning_names_schema_and_cli_versions() {
        let warning = mismatch_warning("v1.2.2", "1.2.3", Ordering::Less);
        assert!(warning.contains("schema dependency is v1.2.2"));
        assert!(warning.contains("CLI is 1.2.3"));
    }

    #[test]
    fn an_older_cli_is_told_which_version_it_needs() {
        let warning = mismatch_warning("v0.87.0", "0.83.0", Ordering::Greater);
        assert!(
            warning.contains("this cuenv is 0.83.0, which is older"),
            "{warning}"
        );
        assert!(
            warning.contains("Upgrade cuenv to 0.87.0 or newer"),
            "{warning}"
        );
        assert!(
            warning.contains("most likely come from the older cuenv"),
            "{warning}"
        );
    }

    #[test]
    fn a_module_that_needs_a_newer_cuenv_is_read_as_older_cli() {
        let newer = schema_version_above_cli();
        let root = module_with_schema(&newer);

        let version = read_schema_dependency_version(root.path()).expect("metadata");

        assert_eq!(version.as_deref(), Some(newer.as_str()));
        assert_eq!(
            compare_versions(&newer, cli_version()).expect("versions"),
            Ordering::Greater
        );
    }

    /// The comparison holds on every side of a major boundary, so the same
    /// tests keep their meaning when the CLI itself reaches 1.0.0.
    #[test]
    fn versions_order_across_the_one_point_zero_boundary() {
        for (schema, cli, expected) in [
            ("v0.99.0", "0.94.0", Ordering::Greater),
            ("v0.94.0", "1.0.0-rc.1", Ordering::Less),
            ("v1.0.0-rc.1", "1.0.0-rc.1", Ordering::Equal),
            ("v1.0.0-rc.1", "1.0.0", Ordering::Less),
            ("v1.0.0", "1.0.0", Ordering::Equal),
            ("v1.1.0", "1.0.0", Ordering::Greater),
            ("v0.94.0", "1.0.0", Ordering::Less),
        ] {
            assert_eq!(
                compare_versions(schema, cli).expect("versions"),
                expected,
                "schema {schema} against CLI {cli}"
            );
        }
    }

    fn two_majors(default: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("a temporary directory");
        std::fs::create_dir_all(root.path().join("cue.mod")).expect("cue.mod");
        let module = format!(
            "module: \"example.test/mod\"\nlanguage: version: \"v0.18.0\"\ndeps: {{\n\t\"{CUENV_SCHEMA_MODULE}@v0\": {{\n\t\tv: \"v0.94.0\"\n\t}}\n\t\"{CUENV_SCHEMA_MODULE}@v1\": {{\n\t\tv: \"v1.2.0\"\n{default}\t}}\n}}\n"
        );
        std::fs::write(root.path().join("cue.mod/module.cue"), module).expect("module.cue");
        root
    }

    /// With both majors declared, the one an unqualified import selects is
    /// the one compared with the CLI: the `default`, in either key order.
    #[test]
    fn the_default_major_is_the_one_compared() {
        let root = two_majors("\t\tdefault: true\n");
        assert_eq!(
            read_schema_dependency_version(root.path())
                .expect("metadata")
                .as_deref(),
            Some("v1.2.0")
        );
    }

    /// Two majors and no default are ambiguous. Evaluation reports that, so
    /// the warning does not guess one of them.
    #[test]
    fn ambiguous_majors_name_no_version() {
        let root = two_majors("");
        assert_eq!(
            read_schema_dependency_version(root.path()).expect("metadata"),
            None
        );
    }
}
