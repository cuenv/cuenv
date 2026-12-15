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

use std::sync::Arc;

use crate::traits::{DefaultStdlibRegistry, StdlibPackage};

macro_rules! register_lazy {
    ($registry:expr, $path:expr, $builder:path) => {
        $registry.register_lazy_package($path, || Arc::new($builder()) as Arc<dyn StdlibPackage>);
    };
}

/// Registers the universe (`""`) package and all 21 standard library packages
/// into `registry`.
pub fn register_all_packages(registry: &mut DefaultStdlibRegistry) {
    register_lazy!(registry, "", universe::build_package);
    register_lazy!(registry, "strings", strings::build_package);
    register_lazy!(registry, "list", list::build_package);
    register_lazy!(registry, "struct", struct_pkg::build_package);
    register_lazy!(registry, "encoding/json", encoding_json::build_package);
    register_lazy!(registry, "encoding/yaml", encoding_yaml::build_package);
    register_lazy!(registry, "regexp", regexp::build_package);
    register_lazy!(registry, "strconv", strconv::build_package);
    register_lazy!(registry, "math", math::build_package);
    register_lazy!(registry, "math/bits", math_bits::build_package);
    register_lazy!(registry, "path", path::build_package);
    register_lazy!(registry, "net", net::build_package);
    register_lazy!(registry, "time", time::build_package);
    register_lazy!(registry, "encoding/base64", encoding_base64::build_package);
    register_lazy!(registry, "encoding/hex", encoding_hex::build_package);
    register_lazy!(registry, "encoding/csv", encoding_csv::build_package);
    register_lazy!(registry, "crypto/sha256", crypto::build_sha256_package);
    register_lazy!(registry, "crypto/sha512", crypto::build_sha512_package);
    register_lazy!(registry, "crypto/md5", crypto::build_md5_package);
    register_lazy!(registry, "uuid", uuid_pkg::build_package);
    register_lazy!(registry, "html", html::build_package);
    register_lazy!(registry, "text/template", text_template::build_package);
}
