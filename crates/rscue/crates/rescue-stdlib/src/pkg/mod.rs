//! Registration of CUE universe and all standard library packages.

pub mod crypto;
pub mod encoding_base64;
pub mod encoding_csv;
pub mod encoding_hex;
pub mod encoding_json;
pub mod encoding_yaml;
pub mod html;
pub mod list;
pub mod math;
pub mod math_bits;
pub mod net;
pub mod path;
pub mod regexp;
pub mod strconv;
pub mod strings;
pub mod struct_pkg;
pub mod text_template;
pub mod time;
pub mod universe;
pub mod uuid_pkg;

use crate::traits::DefaultStdlibRegistry;

/// Registers the universe (`""`) package and all 21 standard library packages
/// into `registry`.
pub fn register_all_packages(registry: &mut DefaultStdlibRegistry) {
    registry.register_package(universe::build_package());
    registry.register_package(strings::build_package());
    registry.register_package(list::build_package());
    registry.register_package(struct_pkg::build_package());
    registry.register_package(encoding_json::build_package());
    registry.register_package(encoding_yaml::build_package());
    registry.register_package(regexp::build_package());
    registry.register_package(strconv::build_package());
    registry.register_package(math::build_package());
    registry.register_package(math_bits::build_package());
    registry.register_package(path::build_package());
    registry.register_package(net::build_package());
    registry.register_package(time::build_package());
    registry.register_package(encoding_base64::build_package());
    registry.register_package(encoding_hex::build_package());
    registry.register_package(encoding_csv::build_package());
    registry.register_package(crypto::build_sha256_package());
    registry.register_package(crypto::build_sha512_package());
    registry.register_package(crypto::build_md5_package());
    registry.register_package(uuid_pkg::build_package());
    registry.register_package(html::build_package());
    registry.register_package(text_template::build_package());
}
