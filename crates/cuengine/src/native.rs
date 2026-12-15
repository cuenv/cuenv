//! In-process CUE evaluation on rscue.

use std::path::Path;

use rscue_core::{InMemorySourceMap, VecDiagnosticSink};
use rscue_evaluator::{CueEvaluator, EvalOptions};
use rscue_export::{Exporter, JsonExporter};
use rscue_loader::{DefaultCueLoader, LoadOptions, PackageLoader};

/// Evaluates one directory's package and exports it as compact JSON.
pub(crate) fn export_dir(dir: &Path, package: &str) -> Result<String, String> {
    let mut source_map = InMemorySourceMap::new();
    let mut diags = VecDiagnosticSink::new();
    let target = format!(".:{package}");
    let loaded = DefaultCueLoader::default()
        .load_args(
            dir,
            &[target.as_str()],
            &LoadOptions::default(),
            &mut source_map,
            &mut diags,
        )
        .map_err(|e| e.to_string())?;
    let options = EvalOptions {
        concrete: true,
        export_data_only: true,
        ..EvalOptions::default()
    };
    let out = CueEvaluator::new()
        .eval_loaded(&loaded, source_map, &options)
        .map_err(|e| e.to_string())?;
    let bytes = JsonExporter::compact()
        .export_to_vec(&out.value)
        .map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spike_exports_ci_pipeline() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/ci-pipeline");
        let json = export_dir(&root, "examples").expect("export");
        assert!(json.contains("\"name\""), "{json}");
    }
}
