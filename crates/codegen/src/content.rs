//! Generated file content: JSON formatting and linting.

use cuenv_core::Result;
use cuenv_manifest::manifest::ProjectFile;

/// Render the content that will be written for `file`.
///
/// JSON content is re-indented according to the file's format; every other
/// language is written as-is and left to the project's configured formatters.
pub fn format_content(file: &ProjectFile) -> Result<String> {
    if file.language != "json" {
        return Ok(file.content.clone());
    }

    let value: serde_json::Value = serde_json::from_str(&file.content)
        .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;
    let indent_bytes = if file.format.indent == "tab" {
        b"\t".to_vec()
    } else {
        vec![b' '; file.format.indent_size.unwrap_or(2)]
    };
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(&indent_bytes);
    let mut serializer = serde_json::Serializer::with_formatter(&mut buf, formatter);
    serde::Serialize::serialize(&value, &mut serializer)
        .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;
    String::from_utf8(buf).map_err(|e| cuenv_core::Error::configuration(e.to_string()))
}

/// Validate generated content when the file opts into linting.
///
/// Linting is best-effort: JSON content is checked for valid syntax, and any
/// other language is accepted as a no-op until a validator exists for it. The
/// schema permits `lint.enabled` on every file type, so an unsupported language
/// must not be a hard failure.
pub fn validate_lint(file_path: &str, file: &ProjectFile) -> Result<()> {
    let Some(lint) = file.lint.as_ref() else {
        return Ok(());
    };
    if !lint.enabled {
        return Ok(());
    }

    match file.language.as_str() {
        "json" => serde_json::from_str::<serde_json::Value>(&file.content)
            .map(|_| ())
            .map_err(|e| {
                cuenv_core::Error::configuration(format!("Lint failed for {file_path}: {e}"))
            }),
        other => {
            tracing::debug!(
                file = file_path,
                language = other,
                "Lint enabled but no validator for this language; skipping"
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_manifest::manifest::{FileMode, FormatConfig, LintConfig};

    fn project_file(content: &str, language: &str) -> ProjectFile {
        ProjectFile {
            content: content.to_string(),
            language: language.to_string(),
            mode: FileMode::Managed,
            format: FormatConfig::default(),
            gitignore: false,
            lint: None,
        }
    }

    #[test]
    fn json_is_indented_with_the_configured_size() {
        let mut file = project_file(r#"{"name":"test"}"#, "json");
        file.format.indent_size = Some(4);

        let content = format_content(&file).expect("format json");

        assert!(content.contains("\n    \"name\""));
    }

    #[test]
    fn json_defaults_to_two_space_indent() {
        let file = project_file(r#"{"name":"test"}"#, "json");

        let content = format_content(&file).expect("format json");

        assert!(content.contains("\n  \"name\""));
    }

    #[test]
    fn other_languages_are_written_as_is() {
        let file = project_file("a:   1", "yaml");

        assert_eq!(format_content(&file).expect("format yaml"), "a:   1");
    }

    #[test]
    fn enabled_json_lint_rejects_invalid_json_content() {
        let mut file = project_file("{ invalid json }", "json");
        file.lint = Some(LintConfig { enabled: true });

        let err = validate_lint("bad.json", &file).expect_err("lint should fail");

        assert!(err.to_string().contains("Lint failed for bad.json"));
    }

    #[test]
    fn enabled_lint_on_unsupported_language_is_a_noop() {
        let mut file = project_file("not really yaml", "yaml");
        file.lint = Some(LintConfig { enabled: true });

        validate_lint("config.yaml", &file).expect("unsupported lint should be a no-op");
    }
}
