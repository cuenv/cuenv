//! The module path a module declares is read by the module file parser: the
//! tenant that infrastructure state is keyed by must not depend on how the file
//! is laid out.

use cuengine::module_declaration;
use std::fs;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn module_with(text: &str) -> std::io::Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    fs::create_dir_all(root.path().join("cue.mod"))?;
    fs::write(root.path().join("cue.mod/module.cue"), text)?;
    Ok(root)
}

const LANGUAGE: &str = "language: version: \"v0.18.0\"\n";

#[test]
fn a_custom_entry_with_a_module_field_never_changes_the_declaration() -> TestResult {
    let metadata = "custom: {\n\tother: {\n\t\tmodule: \"github.com/other/thing@v0\"\n\t}\n}\n";
    let declared = "module: \"github.com/acme/app@v1\"\n";
    for text in [
        format!("{LANGUAGE}{declared}{metadata}"),
        format!("{LANGUAGE}{metadata}{declared}"),
        format!("{metadata}{LANGUAGE}{declared}"),
        format!("// a comment\n{declared}{LANGUAGE}{metadata}"),
        format!("{LANGUAGE}module:\"github.com/acme/app@v1\" // trailing\n{metadata}"),
    ] {
        let root = module_with(&text)?;
        let declaration = module_declaration(root.path())?;
        assert_eq!(declaration.path, "github.com/acme/app@v1", "{text:?}");
        assert_eq!(declaration.base, "github.com/acme/app", "{text:?}");
    }
    Ok(())
}

#[test]
fn a_module_without_a_major_suffix_is_declared_as_written() -> TestResult {
    let root = module_with(&format!("{LANGUAGE}module: \"github.com/acme/app\"\n"))?;
    let declaration = module_declaration(root.path())?;
    assert_eq!(declaration.path, "github.com/acme/app");
    assert_eq!(declaration.base, "github.com/acme/app");
    Ok(())
}

#[test]
fn no_declaration_is_an_error_not_another_field() -> TestResult {
    let root = module_with(&format!(
        "{LANGUAGE}custom: other: module: \"github.com/other/thing@v0\"\n"
    ))?;
    assert!(module_declaration(root.path()).is_err());
    assert!(module_declaration(std::path::Path::new("")).is_err());
    Ok(())
}
