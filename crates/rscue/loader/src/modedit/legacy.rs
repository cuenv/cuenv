use std::ffi::OsString;
use std::path::Path;

use crate::modfile::{
    CueModFileParser, LanguageConfig, ModFileError, ModFileParser, ModValue, ModuleFile,
    go_number_type, parse_legacy_cue,
};
use crate::module::go_quote;

/// Upgrades a legacy module file to the module schema introduced in CUE v0.9.
/// A file that already parses with the non-strict schema is returned as-is.
///
/// # Errors
///
/// Returns an error if fix legacy fails.
pub fn fix_legacy(path: &Path, source: &str) -> Result<ModuleFile, ModFileError> {
    let parser = CueModFileParser;
    if let Ok(file) = parser.parse_non_strict(path, source) {
        return Ok(file);
    }

    let mut fields = parse_legacy_cue(path, source)?;
    let mut file = ModuleFile {
        language: Some(LanguageConfig {
            version: "v0.9.0".into(),
        }),
        ..ModuleFile::default()
    };
    match fields.remove("module") {
        Some(ModValue::Str(module)) if !module.is_empty() => file.set_module(&module),
        Some(ModValue::Str(_)) | None => file.set_module("test.example"),
        Some(other) => {
            return Err(format!("module field has unexpected type {}", go_type(&other)).into());
        }
    }
    if !fields.is_empty() {
        file.custom.insert("legacy".into(), fields);
    }

    let formatted = file
        .format_checked()
        .map_err(|error| format!("cannot format fixed file: {}", error.summary()))?;
    let mut fixed_path = OsString::from("fixed-");
    fixed_path.push(path.as_os_str());
    parser
        .parse_non_strict(Path::new(&fixed_path), &formatted)
        .map_err(|error| {
            format!(
                "cannot parse resulting module file {}: {}",
                go_quote(&formatted, '"'),
                error.summary()
            )
            .into()
        })
}

fn go_type(value: &ModValue) -> &'static str {
    match value {
        ModValue::Struct(_) => "map[string]interface {}",
        ModValue::List(_) => "[]interface {}",
        ModValue::Str(_) => "string",
        ModValue::Bytes(_) => "[]uint8",
        ModValue::Number(number) => go_number_type(number),
        ModValue::Bool(_) => "bool",
        ModValue::Null | ModValue::Other => "<nil>",
    }
}
