//! CUE `"encoding/hex"` standard library package.

use std::fmt::Write as _;

use rscue_core::num::CueInt;
use rscue_core::value::{BottomKind, MaterializedValue, ValidatorError, ValueView};

use crate::helpers::{require_bytes_or_str, require_i64, require_str};
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the `"encoding/hex"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("encoding/hex")
        .with_fn("EncodedLen", 1..=1, encoded_len)
        .with_fn("DecodedLen", 1..=1, decoded_len)
        .with_fn("Encode", 1..=1, encode)
        .with_fn("Decode", 1..=1, decode)
        .with_fn("Dump", 1..=1, dump)
}

fn encoded_len(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let n = require_i64(args[0], "encoding/hex.EncodedLen n")?;
    if n < 0 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "negative length in hex.EncodedLen",
        ));
    }
    Ok(MaterializedValue::Int(Some(CueInt::Small(
        i128::from(n) * 2,
    ))))
}

fn decoded_len(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_i64(args[0], "encoding/hex.DecodedLen x")?;
    if x < 0 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "negative length in hex.DecodedLen",
        ));
    }
    Ok(MaterializedValue::Int(Some(CueInt::Small(
        i128::from(x) / 2,
    ))))
}

fn encode(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let src = require_bytes_or_str(args[0], "encoding/hex.Encode src")?;
    Ok(MaterializedValue::string(hex::encode(src)))
}

fn decode(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "encoding/hex.Decode s")?;
    let bytes = hex::decode(s)
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, format!("hex.Decode: {e}")))?;
    Ok(MaterializedValue::bytes(bytes))
}

fn dump(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "encoding/hex.Dump data")?;
    let mut out = String::new();
    for (chunk_idx, chunk) in data.chunks(16).enumerate() {
        let offset = chunk_idx * 16;
        let _ = write!(out, "{offset:08x}  ");
        for i in 0..16 {
            if i == 8 {
                out.push(' ');
            }
            if let Some(&b) = chunk.get(i) {
                let _ = write!(out, "{b:02x} ");
            } else {
                out.push_str("   ");
            }
        }
        out.push_str(" |");
        for &b in chunk {
            if (0x20..=0x7e).contains(&b) {
                out.push(b as char);
            } else {
                out.push('.');
            }
        }
        out.push_str("|\n");
    }
    Ok(MaterializedValue::string(out))
}
