//! Shared lexical primitives for stdlib and streaming exporters.

mod json;
mod yaml;

pub use json::{JsonEscaping, write_json_escaped};
pub use yaml::{IsKey, YamlScalarStyle, write_yaml_quoted, yaml_needs_quotes};

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

fn hex_byte(byte: u8) -> [u8; 2] {
    [
        HEX_LOWER[(byte >> 4) as usize],
        HEX_LOWER[(byte & 0x0f) as usize],
    ]
}
