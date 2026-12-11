//! CUE `"encoding/csv"` standard library package.

use rescue_core::value::{
    BottomKind, MaterializedList, MaterializedValue, ValidatorError, ValueKind, ValueView,
};

use crate::helpers::{
    check_not_bottom, require_bytes_or_str, require_closed_list, unwrap_default,
};
use crate::json_fmt::marshal_json;
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the `"encoding/csv"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("encoding/csv")
        .with_fn("Encode", 1, 1, encode)
        .with_fn("Decode", 1, 1, decode)
}

fn encode(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let rows = require_closed_list(args[0], "encoding/csv.Encode")?;
    let mut wtr = csv::Writer::from_writer(Vec::new());
    for (r_idx, row_view) in rows.into_iter().enumerate() {
        let cols = require_closed_list(row_view, &format!("encoding/csv.Encode[{r_idx}]"))?;
        let mut record = Vec::with_capacity(cols.len());
        for col_view in cols {
            let col = unwrap_default(col_view);
            check_not_bottom(col)?;
            if col.kind() == ValueKind::String {
                let s = col.as_str().ok_or_else(|| {
                    ValidatorError::incomplete("non-concrete string in csv.Encode")
                })?;
                record.push(s.to_string());
            } else {
                record.push(marshal_json(col)?);
            }
        }
        wtr.write_record(&record).map_err(|e| {
            ValidatorError::new(BottomKind::EvalError, format!("csv.Encode: {e}"))
        })?;
    }
    let buf = wtr.into_inner().map_err(|e| {
        ValidatorError::new(BottomKind::EvalError, format!("csv.Encode flush: {e}"))
    })?;
    let text = String::from_utf8(buf).map_err(|e| {
        ValidatorError::new(BottomKind::EvalError, format!("csv.Encode UTF-8: {e}"))
    })?;
    Ok(MaterializedValue::string(text))
}

fn decode(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "encoding/csv.Decode")?;
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .from_reader(data);
    let mut rows = Vec::new();
    for result in rdr.records() {
        let record = result.map_err(|e| {
            ValidatorError::new(BottomKind::EvalError, format!("csv.Decode: {e}"))
        })?;
        let cols: Vec<MaterializedValue> = record
            .iter()
            .map(MaterializedValue::string)
            .collect();
        rows.push(MaterializedValue::List(MaterializedList::closed(cols)));
    }
    Ok(MaterializedValue::List(MaterializedList::closed(rows)))
}
