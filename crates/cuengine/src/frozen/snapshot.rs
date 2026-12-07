//! Immutable CUE snapshots and specialization.

use crate::bridge::BridgeEnvelope;
use crate::error::FrozenWorkerFailure;
use crate::{CueEngineError, Result};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fmt;
use std::os::raw::c_char;
use std::path::PathBuf;
use std::sync::Arc;

/// One unambiguous CUE value selector. A field named `"0"` is not list index 0.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ValueSelector {
    /// An ordinary struct field, including quoted and punctuation-bearing names.
    Field(String),
    /// A concrete list index.
    Index(usize),
}

/// A sequence of ordinary field or list selectors; empty selects the root.
pub type ValuePath = Vec<ValueSelector>;

/// The exact package instance to freeze, including its transitive imports.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FreezeOptions {
    /// Module root used to resolve imports.
    pub module_root: PathBuf,
    /// Directory containing the selected package.
    pub directory: PathBuf,
    /// Explicit package name; wildcard and recursive selection are unsupported.
    pub package: String,
}

/// Lenient inspection of a frozen instance; this does not validate provider input.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenEvaluationOptions {
    /// Struct field paths to export, preserving their nesting. No list indices.
    pub export_paths: Vec<ValuePath>,
    /// Subtrees in which to inspect native reference provenance.
    pub reference_paths: Vec<ValuePath>,
    /// Values only known at runtime, including what is below them. Bare primitive
    /// declarations nothing else refines count as well.
    pub source_paths: Option<Vec<ValuePath>>,
}

/// Strict validation of selected frozen subtrees before consuming inspection data.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenValidationOptions {
    /// Subtrees that must exist and be final and concrete except the exemptions.
    pub concrete_paths: Vec<ValuePath>,
    /// Exact structs containing only bare string, number or boolean declarations.
    pub abstract_paths: Vec<ValuePath>,
    /// Exact direct reference leaves, verified against the same frozen instance.
    pub deferred: Vec<DeferredValue>,
    /// Runtime source declarations, with the same meaning as inspection options.
    pub source_paths: Option<Vec<ValuePath>>,
}

/// A native reference discovered before runtime values are supplied.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenReference {
    /// Consumer path, including typed list indices.
    pub path: ValuePath,
    /// Terminal source path after resolving aliases.
    pub target: ValuePath,
    /// Bare source declaration (`string`, `number`, `bool`), or empty otherwise.
    pub primitive_type: String,
    /// Whether the value can be supplied once its sources are known: nothing about
    /// the structure around it depends on a source.
    pub supported: bool,
    /// Whether CUE computes the value from its sources rather than carrying one.
    #[serde(default)]
    pub computed: bool,
}

/// JSON text exactly as CUE exported it, so a number keeps every digit.
///
/// It is the text of one value, never parsed into `serde_json` structures:
/// read it with a lossless reader, or with `serde_json` when rounding does not
/// matter. Its `Debug` output never shows the text, which can hold secrets.
#[derive(Clone)]
pub struct JsonText(Box<str>);

impl JsonText {
    /// The exact JSON text.
    #[must_use]
    pub fn get(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for JsonText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JsonText(<redacted>)")
    }
}

/// Inspection result. The JSON text preserves exact numeric values.
#[derive(Clone)]
pub struct FrozenEvaluation {
    /// Projected inspection data, with incomplete values represented as null.
    pub value: JsonText,
    /// Reference provenance from the same frozen instance.
    pub references: Vec<FrozenReference>,
    /// What each requested source declares itself to be, referenced or not.
    pub declarations: Vec<FrozenDeclaration>,
}

/// An inspection result without its value text.
#[derive(Deserialize)]
struct EvaluationRest {
    references: Vec<FrozenReference>,
    declarations: Vec<FrozenDeclaration>,
}

/// What a source declares itself to be.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenDeclaration {
    /// The source.
    pub path: ValuePath,
    /// Its bare primitive type, empty when it is anything else.
    pub primitive_type: String,
}

impl fmt::Debug for FrozenEvaluation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FrozenEvaluation")
            .field("reference_count", &self.references.len())
            .finish_non_exhaustive()
    }
}

/// A JSON string, boolean or exact number, never a CUE expression.
#[derive(Clone)]
pub struct ScalarValue(Scalar);

#[derive(Clone)]
enum Scalar {
    String(String),
    Bool(bool),
    /// A JSON number's exact text, already checked against the JSON grammar.
    Number(Box<str>),
}

/// Key of the one-entry object that stands for an exact number while options
/// are serialized. `serde_json` cannot write a number it has not rounded, so
/// [`replace_exact_numbers`] swaps the object for the digits. The key starts
/// with a control character, which user text can only produce inside a string
/// literal, where every quote is escaped: the object cannot be forged.
const EXACT_NUMBER_KEY: &str = "\u{1}exact";

impl Serialize for ScalarValue {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match &self.0 {
            Scalar::String(text) => serializer.serialize_str(text),
            Scalar::Bool(value) => serializer.serialize_bool(*value),
            Scalar::Number(text) => {
                let mut marker = serializer.serialize_map(Some(1))?;
                marker.serialize_entry(EXACT_NUMBER_KEY, &**text)?;
                marker.end()
            }
        }
    }
}

/// Replace each exact-number marker in serialized options by its digits.
fn replace_exact_numbers(serialized: String) -> String {
    const OPEN: &str = "{\"\\u0001exact\":\"";
    const CLOSE: &str = "\"}";
    if !serialized.contains(OPEN) {
        return serialized;
    }
    let mut out = String::with_capacity(serialized.len());
    let mut rest = serialized.as_str();
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else { break };
        out.push_str(&rest[..start]);
        out.push_str(&after[..end]);
        rest = &after[end + CLOSE.len()..];
    }
    out.push_str(rest);
    out
}

impl ScalarValue {
    /// Encode a string as a literal, including its quotes and escapes.
    ///
    /// # Errors
    /// Returns an error if JSON encoding fails.
    pub fn string(value: &str) -> Result<Self> {
        Ok(Self(Scalar::String(value.to_owned())))
    }

    /// Accept a pre-encoded JSON scalar without a numeric round trip.
    ///
    /// # Errors
    /// Returns an error for null, arrays or objects.
    pub fn from_json(value: &str) -> Result<Self> {
        let value = value.trim_matches(is_json_whitespace);
        match value.as_bytes().first() {
            Some(b'"') => serde_json::from_str::<String>(value)
                .map(|text| Self(Scalar::String(text)))
                .map_err(|_| safe_error("scalar", "CUE source must be a primitive scalar")),
            Some(b't') if value == "true" => Ok(Self(Scalar::Bool(true))),
            Some(b'f') if value == "false" => Ok(Self(Scalar::Bool(false))),
            Some(b'-' | b'0'..=b'9') => Self::number(value),
            _ => Err(safe_error(
                "scalar",
                "CUE source must be a primitive scalar",
            )),
        }
    }

    /// Parse a JSON number without converting through a floating-point value.
    ///
    /// # Errors
    /// Returns a value-free error unless the entire input is one JSON number.
    pub fn number(value: &str) -> Result<Self> {
        let value = value.trim_matches(is_json_whitespace);
        if !crate::json_span::is_number(value) {
            return Err(safe_error("scalar", "Invalid CUE numeric scalar"));
        }
        Ok(Self(Scalar::Number(value.into())))
    }
}

fn is_json_whitespace(character: char) -> bool {
    matches!(character, ' ' | '\n' | '\t' | '\r')
}

impl fmt::Debug for ScalarValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ScalarValue(<redacted>)")
    }
}

/// A scalar unified at one existing bare primitive source declaration.
#[derive(Clone, Debug, Serialize)]
pub struct ScalarFill {
    /// Explicit source path, never a consumer path or a CUE expression.
    pub path: ValuePath,
    /// Runtime value. Debug output deliberately excludes its contents.
    pub value: ScalarValue,
}

/// One exact consumer leaf allowed to remain unknown, with its source identity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DeferredValue {
    /// Consumer leaf path. Ancestors and unrelated siblings cannot be deferred.
    pub path: ValuePath,
    /// Native source path verified against the frozen CUE reference.
    pub target: ValuePath,
}

/// A fresh specialization, always based on the original snapshot.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpecializationOptions {
    /// Known primitive sources; duplicate, nonexistent and nonprimitive paths fail.
    pub fills: Vec<ScalarFill>,
    /// Consumer subtree to validate and export.
    pub projection: ValuePath,
    /// Exact native references whose source may remain unknown for this call.
    pub deferred: Vec<DeferredValue>,
    /// Runtime declarations, including refined declarations and descendants.
    pub source_paths: Option<Vec<ValuePath>>,
}

/// Strictly validated consumer data and unresolved native source provenance.
#[derive(Clone)]
pub struct SpecializationResult {
    /// Consumer JSON. Exact deferred leaves are null even if CUE narrowed them to
    /// a literal; all other leaves are concrete and preserve their numeric text.
    pub value: JsonText,
    /// Sources still unknown in this specialization, even after literal narrowing.
    pub unresolved: Vec<DeferredValue>,
}

/// A specialization result without its value text.
#[derive(Deserialize)]
struct SpecializationRest {
    unresolved: Vec<DeferredValue>,
}

impl fmt::Debug for SpecializationResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SpecializationResult")
            .field("unresolved_count", &self.unresolved.len())
            .finish_non_exhaustive()
    }
}

/// An immutable, memory-only snapshot of a selected instance and its imports.
///
/// Clones share immutable source bytes. Concurrent calls create independent Go
/// build graphs and CUE contexts. Source files and registry dependencies are not
/// read again. Snapshots intentionally cannot be serialized or logged as source.
#[derive(Clone)]
pub struct FrozenInstance {
    pub(super) snapshot: Arc<str>,
}

impl fmt::Debug for FrozenInstance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FrozenInstance")
            .finish_non_exhaustive()
    }
}

impl FrozenInstance {
    /// Freeze one loader-selected package and all its imported source instances.
    ///
    /// Uses the configured evaluation timeout. A timeout stops waiting but does
    /// not stop CUE; the worker retains capacity until it actually returns.
    ///
    /// # Errors
    /// Returns a value-free error if loading or snapshot capture fails, or a
    /// typed worker error if capacity or the operation deadline is exhausted.
    pub fn load(options: &FreezeOptions) -> Result<Self> {
        let options = options.clone();
        crate::frozen_worker::run(move || Self::load_inner(&options))
    }

    fn load_inner(options: &FreezeOptions) -> Result<Self> {
        let options = encode_options(options)?;
        #[expect(unsafe_code, reason = "Required to call the CUE snapshot bridge")]
        // SAFETY: options is a valid C string; the bridge returns caller-owned
        // C memory which call_result frees before this method returns.
        let pointer = unsafe { cue_freeze_instance(options.as_ptr()) };
        let snapshot = call_result(pointer, "cue_freeze_instance")?;
        Ok(Self {
            snapshot: Arc::from(snapshot.as_str()),
        })
    }

    /// Inspect the original frozen instance without filling runtime sources.
    ///
    /// This is lenient inspection only. Use `specialize` before consuming values
    /// that must be concrete. Uses the configured timeout; a timeout does not
    /// cancel the underlying operation or release its worker capacity.
    ///
    /// # Errors
    /// Returns a value-free error if evaluation or reference inspection fails,
    /// or a typed worker error for exhausted capacity or deadline.
    pub fn evaluate(&self, options: &FrozenEvaluationOptions) -> Result<FrozenEvaluation> {
        let snapshot = self.clone();
        let options = options.clone();
        crate::frozen_worker::run(move || snapshot.evaluate_inner(&options))
    }

    fn evaluate_inner(&self, options: &FrozenEvaluationOptions) -> Result<FrozenEvaluation> {
        let snapshot = encode_snapshot(&self.snapshot)?;
        let options = encode_options(options)?;
        #[expect(
            unsafe_code,
            reason = "Required to call the frozen CUE evaluation bridge"
        )]
        // SAFETY: both inputs remain alive throughout the synchronous call, and
        // call_result takes ownership of and frees the returned C allocation.
        let pointer = unsafe { cue_evaluate_frozen(snapshot.as_ptr(), options.as_ptr()) };
        let (rest, value) =
            decode_result_with_value::<EvaluationRest>(pointer, "cue_evaluate_frozen")?;
        Ok(FrozenEvaluation {
            value,
            references: rest.references,
            declarations: rest.declarations,
        })
    }

    /// Strictly validate selected subtrees from the same immutable snapshot.
    ///
    /// Required fields and list lengths remain mandatory. Exemptions permit only
    /// verified direct references and namespaces of bare primitive declarations.
    /// Uses the configured timeout; a timeout does not cancel the underlying
    /// operation or release its worker capacity.
    ///
    /// # Errors
    /// Returns a value-free error for invalid exemptions, missing required fields,
    /// ordinary incomplete values, or failed CUE constraints. Exhausted capacity
    /// or deadline returns a typed worker error.
    pub fn validate(&self, options: &FrozenValidationOptions) -> Result<()> {
        let snapshot = self.clone();
        let options = options.clone();
        crate::frozen_worker::run(move || snapshot.validate_inner(&options))
    }

    fn validate_inner(&self, options: &FrozenValidationOptions) -> Result<()> {
        let snapshot = encode_snapshot(&self.snapshot)?;
        let options = encode_options(options)?;
        #[expect(
            unsafe_code,
            reason = "Required to call the frozen CUE validation bridge"
        )]
        // SAFETY: both inputs remain alive throughout the synchronous call, and
        // call_result takes ownership of and frees the returned C allocation.
        let pointer = unsafe { cue_validate_frozen(snapshot.as_ptr(), options.as_ptr()) };
        let validated: bool = decode_result(pointer, "cue_validate_frozen")?;
        if validated {
            Ok(())
        } else {
            Err(safe_error(
                "cue_validate_frozen",
                "CUE validation was unsuccessful",
            ))
        }
    }

    /// Unify runtime scalars into fresh source declarations and validate a consumer.
    ///
    /// Every call starts from the original frozen sources. No previous fill is
    /// retained. Exact deferred references are checked against that same snapshot.
    /// Calls are synchronous and not cancellable. Admission shares the same
    /// worker capacity as loading, inspection and validation; callers may apply
    /// their own deadline without creating a second internal worker.
    ///
    /// # Errors
    /// Returns a value-free error for invalid fills, unsupported references,
    /// missing required values, or failed CUE constraints. Shared capacity that
    /// stays exhausted until the evaluation timeout returns a typed worker error
    /// without starting evaluation.
    pub fn specialize(&self, options: &SpecializationOptions) -> Result<SpecializationResult> {
        let _permit = crate::frozen_worker::admit()?;
        let snapshot = encode_snapshot(&self.snapshot)?;
        let options = encode_options(options)?;
        #[expect(
            unsafe_code,
            reason = "Required to call the frozen CUE specialization bridge"
        )]
        // SAFETY: both inputs remain alive throughout the synchronous call, and
        // call_result takes ownership of and frees the returned C allocation.
        let pointer = unsafe { cue_specialize_frozen(snapshot.as_ptr(), options.as_ptr()) };
        decode_specialization(pointer, "cue_specialize_frozen")
    }
}

fn safe_error(function: &'static str, message: &'static str) -> CueEngineError {
    CueEngineError::ffi(function, message.to_owned())
}

pub(super) fn encode_options(options: &impl Serialize) -> Result<CString> {
    let encoded = serde_json::to_string(options)
        .map_err(|_| safe_error("frozen", "CUE options could not be encoded"))?;
    CString::new(replace_exact_numbers(encoded))
        .map_err(|_| safe_error("frozen", "Invalid CUE options encoding"))
}

pub(super) fn encode_snapshot(snapshot: &str) -> Result<CString> {
    CString::new(snapshot).map_err(|_| safe_error("frozen", "Invalid CUE snapshot encoding"))
}

/// The text of the `ok` member of a bridge response, after the whole response
/// has been read as JSON and its protocol version and error checked.
fn call_result(pointer: *mut c_char, function: &'static str) -> Result<String> {
    let owned = crate::bridge::bridge_owned_c_string(pointer);
    let response = crate::bridge::extract_ffi_string(&owned, function)
        .map_err(|_| safe_error(function, "CUE bridge returned an invalid response"))?;
    let envelope: BridgeEnvelope = serde_json::from_str(&response)
        .map_err(|_| safe_error(function, "CUE bridge returned an invalid response"))?;
    if envelope.version != crate::bridge::BRIDGE_PROTOCOL_VERSION {
        return Err(safe_error(function, "Unsupported CUE bridge protocol"));
    }
    if let Some(error) = envelope.error {
        return Err(bridge_failure(function, &error.code));
    }
    if envelope.ok.is_none() {
        return Err(safe_error(
            function,
            "CUE bridge returned an empty response",
        ));
    }
    crate::json_span::member(&response, "ok")
        .map(str::to_owned)
        .ok_or_else(|| safe_error(function, "CUE bridge returned an invalid response"))
}

/// Only a build or load failure is about the configuration. The bridge's message
/// stays behind, as it can contain values.
fn bridge_failure(function: &'static str, code: &str) -> CueEngineError {
    let reason = match code {
        crate::bridge::ERROR_CODE_LOAD_INSTANCE | crate::bridge::ERROR_CODE_BUILD_VALUE => {
            return safe_error(function, "CUE operation failed validation");
        }
        crate::bridge::ERROR_CODE_ANALYSIS => FrozenWorkerFailure::Analysis,
        _ => FrozenWorkerFailure::Bridge,
    };
    CueEngineError::FrozenWorker { reason }
}

pub(super) fn decode_result<T: for<'de> Deserialize<'de>>(
    pointer: *mut c_char,
    function: &'static str,
) -> Result<T> {
    let payload = call_result(pointer, function)?;
    serde_json::from_str(&payload)
        .map_err(|_| safe_error(function, "CUE bridge returned an invalid payload"))
}

/// Decode a payload whose `value` member is kept as exact text and whose other
/// members are `T`.
fn decode_result_with_value<T: for<'de> Deserialize<'de>>(
    pointer: *mut c_char,
    function: &'static str,
) -> Result<(T, JsonText)> {
    let payload = call_result(pointer, function)?;
    let invalid = || safe_error(function, "CUE bridge returned an invalid payload");
    let rest = serde_json::from_str(&payload).map_err(|_| invalid())?;
    let value = crate::json_span::member(&payload, "value").ok_or_else(invalid)?;
    Ok((rest, JsonText(value.into())))
}

/// Decode a specialization result, keeping its consumer JSON as exact text.
pub(super) fn decode_specialization(
    pointer: *mut c_char,
    function: &'static str,
) -> Result<SpecializationResult> {
    let (rest, value) = decode_result_with_value::<SpecializationRest>(pointer, function)?;
    Ok(SpecializationResult {
        value,
        unresolved: rest.unresolved,
    })
}

#[cfg(not(docsrs))]
#[link(name = "cue_bridge")]
#[expect(
    unsafe_code,
    reason = "Required for generic CUE snapshot FFI declarations"
)]
unsafe extern "C" {
    fn cue_freeze_instance(options: *const c_char) -> *mut c_char;
    fn cue_evaluate_frozen(snapshot: *const c_char, options: *const c_char) -> *mut c_char;
    fn cue_validate_frozen(snapshot: *const c_char, options: *const c_char) -> *mut c_char;
    fn cue_specialize_frozen(snapshot: *const c_char, options: *const c_char) -> *mut c_char;
}

#[cfg(docsrs)]
unsafe fn cue_freeze_instance(_: *const c_char) -> *mut c_char {
    panic!("FFI not available in documentation builds")
}

#[cfg(docsrs)]
unsafe fn cue_evaluate_frozen(_: *const c_char, _: *const c_char) -> *mut c_char {
    panic!("FFI not available in documentation builds")
}

#[cfg(docsrs)]
unsafe fn cue_validate_frozen(_: *const c_char, _: *const c_char) -> *mut c_char {
    panic!("FFI not available in documentation builds")
}

#[cfg(docsrs)]
unsafe fn cue_specialize_frozen(_: *const c_char, _: *const c_char) -> *mut c_char {
    panic!("FFI not available in documentation builds")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options_with(fills: Vec<ScalarFill>) -> SpecializationOptions {
        SpecializationOptions {
            fills,
            ..SpecializationOptions::default()
        }
    }

    fn fill(name: &str, value: ScalarValue) -> ScalarFill {
        ScalarFill {
            path: vec![ValueSelector::Field(name.to_owned())],
            value,
        }
    }

    fn encoded(options: &SpecializationOptions) -> String {
        encode_options(options)
            .expect("options encode")
            .into_string()
            .expect("options are UTF-8")
    }

    #[test]
    fn exact_numbers_are_written_with_every_digit() {
        let text = "9007199254740993.1234567890123456789";
        let options = options_with(vec![
            fill("n", ScalarValue::number(text).expect("a number")),
            fill("s", ScalarValue::string("x").expect("a string")),
            fill("b", ScalarValue::from_json(" true ").expect("a bool")),
        ]);
        let written = encoded(&options);
        assert!(written.contains(&format!(r#""value":{text}"#)), "{written}");
        let read: serde_json::Value = serde_json::from_str(&written).expect("valid JSON");
        assert_eq!(read["fills"][1]["value"], "x");
        assert_eq!(read["fills"][2]["value"], true);
    }

    /// User text that looks like the stand-in for an exact number is data.
    #[test]
    fn text_shaped_like_the_number_marker_is_left_alone() {
        let lookalikes = ["{\"\u{1}exact\":\"1\"}", "\u{1}exact", "{", "x{", "\"}"];
        for lookalike in lookalikes {
            let options = options_with(vec![
                ScalarFill {
                    path: vec![ValueSelector::Field(lookalike.to_owned())],
                    value: ScalarValue::string(lookalike).expect("a string"),
                },
                fill("n", ScalarValue::number("12.5").expect("a number")),
            ]);
            let written = encoded(&options);
            let read: serde_json::Value = serde_json::from_str(&written).expect("valid JSON");
            assert_eq!(read["fills"][0]["value"], lookalike, "{lookalike:?}");
            assert_eq!(
                read["fills"][0]["path"][0]["field"], lookalike,
                "{lookalike:?}"
            );
            assert_eq!(read["fills"][1]["value"], 12.5);
        }
    }

    #[test]
    fn scalars_must_be_primitive_json() {
        for invalid in [
            "null", "[]", "{}", "NaN", "1 + 2", "1 true", "", "tru", "\"open",
        ] {
            assert!(ScalarValue::from_json(invalid).is_err(), "{invalid:?}");
        }
        for valid in ["\"s\"", "true", "false", "0", "-1.5e3"] {
            assert!(ScalarValue::from_json(valid).is_ok(), "{valid:?}");
        }
    }

    #[test]
    fn only_build_and_load_failures_are_about_the_configuration() {
        for code in [
            crate::bridge::ERROR_CODE_BUILD_VALUE,
            crate::bridge::ERROR_CODE_LOAD_INSTANCE,
        ] {
            assert!(matches!(
                bridge_failure("test", code),
                CueEngineError::Ffi { .. }
            ));
        }
        assert!(matches!(
            bridge_failure("test", crate::bridge::ERROR_CODE_ANALYSIS),
            CueEngineError::FrozenWorker {
                reason: FrozenWorkerFailure::Analysis
            }
        ));
        for code in [
            crate::bridge::ERROR_CODE_PANIC_RECOVER,
            crate::bridge::ERROR_CODE_INVALID_INPUT,
            "UNKNOWN",
        ] {
            assert!(matches!(
                bridge_failure("test", code),
                CueEngineError::FrozenWorker {
                    reason: FrozenWorkerFailure::Bridge
                }
            ));
        }
    }
}
