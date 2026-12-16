//! CUE `"crypto/sha256"`, `"crypto/sha512"`, and `"crypto/md5"` standard library packages.

use md5::{Digest as _, Md5};
use rscue_core::value::{MaterializedValue, ValidatorError, ValueView};
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};

use crate::helpers::require_bytes_or_str;
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the `"crypto/sha256"` standard library package.
pub fn build_sha256_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("crypto/sha256")
        .with_const("Size", MaterializedValue::int(32))
        .with_const("Size224", MaterializedValue::int(28))
        .with_const("BlockSize", MaterializedValue::int(64))
        .with_fn("Sum256", 1..=1, sum256)
        .with_fn("Sum224", 1..=1, sum224)
        .with_fn("Sha256", 1..=1, sum256)
}

/// Builds the `"crypto/sha512"` standard library package.
pub fn build_sha512_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("crypto/sha512")
        .with_const("Size", MaterializedValue::int(64))
        .with_const("Size224", MaterializedValue::int(28))
        .with_const("Size256", MaterializedValue::int(32))
        .with_const("Size384", MaterializedValue::int(48))
        .with_const("BlockSize", MaterializedValue::int(128))
        .with_fn("Sum512", 1..=1, sum512)
        .with_fn("Sum384", 1..=1, sum384)
        .with_fn("Sum512_224", 1..=1, sum512_224)
        .with_fn("Sum512_256", 1..=1, sum512_256)
        .with_fn("Sha512", 1..=1, sum512)
        .with_fn("Sha384", 1..=1, sum384)
        .with_fn("Sha512_224", 1..=1, sum512_224)
        .with_fn("Sha512_256", 1..=1, sum512_256)
}

/// Builds the `"crypto/md5"` standard library package.
pub fn build_md5_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("crypto/md5")
        .with_const("Size", MaterializedValue::int(16))
        .with_const("BlockSize", MaterializedValue::int(64))
        .with_fn("Sum", 1..=1, sum_md5)
        .with_fn("Md5", 1..=1, sum_md5)
}

fn sum256(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "crypto/sha256.Sum256")?;
    let digest = Sha256::digest(data);
    Ok(MaterializedValue::bytes(digest.to_vec()))
}

fn sum224(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "crypto/sha256.Sum224")?;
    let digest = Sha224::digest(data);
    Ok(MaterializedValue::bytes(digest.to_vec()))
}

fn sum512(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "crypto/sha512.Sum512")?;
    let digest = Sha512::digest(data);
    Ok(MaterializedValue::bytes(digest.to_vec()))
}

fn sum384(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "crypto/sha512.Sum384")?;
    let digest = Sha384::digest(data);
    Ok(MaterializedValue::bytes(digest.to_vec()))
}

fn sum512_224(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "crypto/sha512.Sum512_224")?;
    let digest = Sha512_224::digest(data);
    Ok(MaterializedValue::bytes(digest.to_vec()))
}

fn sum512_256(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "crypto/sha512.Sum512_256")?;
    let digest = Sha512_256::digest(data);
    Ok(MaterializedValue::bytes(digest.to_vec()))
}

fn sum_md5(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let data = require_bytes_or_str(args[0], "crypto/md5.Sum")?;
    let digest = Md5::digest(data);
    Ok(MaterializedValue::bytes(digest.to_vec()))
}
