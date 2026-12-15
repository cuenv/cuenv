//! CUE `"encoding/base64"` standard library package.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use rscue_core::num::CueInt;
use rscue_core::value::{BottomKind, MaterializedValue, ValidatorError, ValueView};

use crate::helpers::{require_bytes_or_str, require_i64, require_null, require_str};
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the `"encoding/base64"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("encoding/base64")
        .with_fn("EncodedLen", 2..=2, encoded_len)
        .with_fn("DecodedLen", 2..=2, decoded_len)
        .with_fn("Encode", 2..=2, encode)
        .with_fn("Decode", 2..=2, decode)
}

fn encoded_len(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    require_null(args[0], "encoding/base64.EncodedLen encoding")?;
    let n = require_i64(args[1], "encoding/base64.EncodedLen n")?;
    if n < 0 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "negative length in base64.EncodedLen",
        ));
    }
    let len = (i128::from(n) + 2) / 3 * 4;
    Ok(MaterializedValue::Int(Some(CueInt::Small(len))))
}

fn decoded_len(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    require_null(args[0], "encoding/base64.DecodedLen encoding")?;
    let x = require_i64(args[1], "encoding/base64.DecodedLen x")?;
    if x < 0 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "negative length in base64.DecodedLen",
        ));
    }
    let len = i128::from(x) / 4 * 3;
    Ok(MaterializedValue::Int(Some(CueInt::Small(len))))
}

fn encode(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    require_null(args[0], "encoding/base64.Encode encoding")?;
    let src = require_bytes_or_str(args[1], "encoding/base64.Encode src")?;
    Ok(MaterializedValue::string(BASE64_STD.encode(src)))
}

fn decode(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    require_null(args[0], "encoding/base64.Decode encoding")?;
    let s = require_str(args[1], "encoding/base64.Decode s")?;
    let bytes = BASE64_STD
        .decode(s.as_bytes())
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, format!("base64.Decode: {e}")))?;
    Ok(MaterializedValue::bytes(bytes))
}
