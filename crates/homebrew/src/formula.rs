//! Homebrew formula generation.
//!
//! Generates Ruby formula files for Homebrew from release artifacts.

use cuenv_release::Target;
use std::collections::HashMap;
use std::fmt::Write;

/// Binary information for a platform.
#[derive(Debug, Clone)]
pub struct BinaryInfo {
    /// Download URL
    pub url: String,
    /// SHA256 checksum
    pub sha256: String,
}

/// Data for generating a Homebrew formula.
#[derive(Debug, Clone)]
pub struct FormulaData {
    /// Formula class name (e.g., "Cuenv")
    pub class_name: String,
    /// Description
    pub desc: String,
    /// Homepage URL
    pub homepage: String,
    /// License identifier
    pub license: String,
    /// Version
    pub version: String,
    /// Binary info per target
    pub binaries: HashMap<Target, BinaryInfo>,
}

/// What a formula's download URLs point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssetKind {
    /// A `.tar.gz` archive that holds the binary (Homebrew unpacks it).
    #[default]
    Archive,
    /// The binary itself, one file per platform, named as the URL's last
    /// segment (for example `cuenv-linux-x64`).
    Binary,
}

/// Homebrew formula generator.
pub struct FormulaGenerator;

impl FormulaGenerator {
    /// Generates a Ruby formula from the data, for archive downloads.
    #[must_use]
    pub fn generate(data: &FormulaData) -> String {
        Self::generate_for(data, AssetKind::Archive)
    }

    /// Generates a Ruby formula from the data for the given kind of download.
    #[must_use]
    pub fn generate_for(data: &FormulaData, assets: AssetKind) -> String {
        let binary_name = data.class_name.to_lowercase();
        let install = match assets {
            AssetKind::Archive => install_section(&binary_name),
            AssetKind::Binary => binary_install_section(data, &binary_name),
        };

        [
            formula_header(data),
            macos_section(data),
            linux_section(data),
            install,
            test_section(&binary_name),
            "end\n".to_string(),
        ]
        .join("")
    }
}

fn formula_header(data: &FormulaData) -> String {
    format!(
        r#"class {} < Formula
  desc "{}"
  homepage "{}"
  version "{}"
  license "{}"
"#,
        data.class_name, data.desc, data.homepage, data.version, data.license
    )
}

fn macos_section(data: &FormulaData) -> String {
    format!(
        "\n  on_macos do\n{}  end\n",
        target_block("on_arm", data.binaries.get(&Target::DarwinArm64))
    )
}

fn linux_section(data: &FormulaData) -> String {
    format!(
        "\n  on_linux do\n{}{}  end\n",
        target_block("on_arm", data.binaries.get(&Target::LinuxArm64)),
        target_block("on_intel", data.binaries.get(&Target::LinuxX64))
    )
}

fn target_block(block_name: &str, info: Option<&BinaryInfo>) -> String {
    let Some(info) = info else {
        return String::new();
    };

    format!(
        r#"    {block_name} do
      url "{}"
      sha256 "{}"
    end
"#,
        info.url, info.sha256
    )
}

fn install_section(binary_name: &str) -> String {
    format!(
        r#"
  def install
    bin.install "{binary_name}"
  end

"#
    )
}

/// Installs a single-file download: Homebrew leaves it under the URL's last
/// segment, so the install step picks the file for the running platform and
/// installs it under the formula's name.
fn binary_install_section(data: &FormulaData, binary_name: &str) -> String {
    let platforms = [
        (Target::DarwinArm64, "OS.mac? && Hardware::CPU.arm?"),
        (Target::LinuxX64, "OS.linux? && Hardware::CPU.intel?"),
        (Target::LinuxArm64, "OS.linux? && Hardware::CPU.arm?"),
    ];
    let mut branches = String::new();
    for (target, condition) in platforms {
        let Some(info) = data.binaries.get(&target) else {
            continue;
        };
        let asset = info.url.rsplit('/').next().unwrap_or(&info.url);
        let keyword = if branches.is_empty() { "if" } else { "elsif" };
        let _ = write!(branches, "    {keyword} {condition}\n      \"{asset}\"\n");
    }
    branches.push_str("    else\n      odie \"Unsupported platform\"\n    end\n");
    format!(
        "\n  def install\n    binary = {}    bin.install binary => \"{binary_name}\"\n  end\n\n",
        branches.trim_start()
    )
}

fn test_section(binary_name: &str) -> String {
    // Ruby string interpolation: #{bin} - we need literal #{ in the output.
    format!(
        "  test do\n    assert_match version.to_s, shell_output(\"#{{bin}}/{binary_name} --version\")\n  end\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_formula() {
        let mut binaries = HashMap::new();
        binaries.insert(
            Target::DarwinArm64,
            BinaryInfo {
                url: "https://example.com/darwin-arm64.tar.gz".to_string(),
                sha256: "abc123".to_string(),
            },
        );
        binaries.insert(
            Target::LinuxX64,
            BinaryInfo {
                url: "https://example.com/linux-x64.tar.gz".to_string(),
                sha256: "def456".to_string(),
            },
        );

        let data = FormulaData {
            class_name: "Cuenv".to_string(),
            desc: "Test description".to_string(),
            homepage: "https://github.com/cuenv/cuenv".to_string(),
            license: "AGPL-3.0-or-later".to_string(),
            version: "0.16.0".to_string(),
            binaries,
        };

        let formula = FormulaGenerator::generate(&data);

        assert!(formula.contains("class Cuenv < Formula"));
        assert!(formula.contains("version \"0.16.0\""));
        assert!(formula.contains("on_macos do"));
        assert!(formula.contains("on_linux do"));
        assert!(formula.contains("sha256 \"abc123\""));
    }

    #[test]
    fn test_binary_info_clone() {
        let info = BinaryInfo {
            url: "https://example.com/binary.tar.gz".to_string(),
            sha256: "abc123def456".to_string(),
        };
        let cloned = info.clone();
        assert_eq!(info.url, cloned.url);
        assert_eq!(info.sha256, cloned.sha256);
    }

    #[test]
    fn test_binary_info_debug() {
        let info = BinaryInfo {
            url: "https://example.com/binary.tar.gz".to_string(),
            sha256: "abc123".to_string(),
        };
        let debug_str = format!("{info:?}");
        assert!(debug_str.contains("BinaryInfo"));
        assert!(debug_str.contains("https://example.com"));
        assert!(debug_str.contains("abc123"));
    }

    #[test]
    fn test_formula_data_clone() {
        let data = FormulaData {
            class_name: "Test".to_string(),
            desc: "Test desc".to_string(),
            homepage: "https://test.com".to_string(),
            license: "MIT".to_string(),
            version: "1.0.0".to_string(),
            binaries: HashMap::new(),
        };
        let cloned = data.clone();
        assert_eq!(data.class_name, cloned.class_name);
        assert_eq!(data.version, cloned.version);
    }

    #[test]
    fn test_formula_data_debug() {
        let data = FormulaData {
            class_name: "Myapp".to_string(),
            desc: "My app".to_string(),
            homepage: "https://myapp.com".to_string(),
            license: "Apache-2.0".to_string(),
            version: "2.1.0".to_string(),
            binaries: HashMap::new(),
        };
        let debug_str = format!("{data:?}");
        assert!(debug_str.contains("FormulaData"));
        assert!(debug_str.contains("Myapp"));
    }

    #[test]
    fn test_generate_formula_linux_arm64() {
        let mut binaries = HashMap::new();
        binaries.insert(
            Target::LinuxArm64,
            BinaryInfo {
                url: "https://example.com/linux-arm64.tar.gz".to_string(),
                sha256: "arm64hash".to_string(),
            },
        );

        let data = FormulaData {
            class_name: "Test".to_string(),
            desc: "Test".to_string(),
            homepage: "https://test.com".to_string(),
            license: "MIT".to_string(),
            version: "1.0.0".to_string(),
            binaries,
        };

        let formula = FormulaGenerator::generate(&data);
        assert!(formula.contains("on_arm do"));
        assert!(formula.contains("arm64hash"));
    }

    #[test]
    fn test_generate_formula_all_platforms() {
        let mut binaries = HashMap::new();
        binaries.insert(
            Target::DarwinArm64,
            BinaryInfo {
                url: "https://example.com/darwin-arm64.tar.gz".to_string(),
                sha256: "darwin_arm_hash".to_string(),
            },
        );
        binaries.insert(
            Target::LinuxArm64,
            BinaryInfo {
                url: "https://example.com/linux-arm64.tar.gz".to_string(),
                sha256: "linux_arm_hash".to_string(),
            },
        );
        binaries.insert(
            Target::LinuxX64,
            BinaryInfo {
                url: "https://example.com/linux-x64.tar.gz".to_string(),
                sha256: "linux_x64_hash".to_string(),
            },
        );

        let data = FormulaData {
            class_name: "Multiplatform".to_string(),
            desc: "Multi-platform app".to_string(),
            homepage: "https://example.com".to_string(),
            license: "BSD-3-Clause".to_string(),
            version: "3.2.1".to_string(),
            binaries,
        };

        let formula = FormulaGenerator::generate(&data);
        assert!(formula.contains("darwin_arm_hash"));
        assert!(formula.contains("linux_arm_hash"));
        assert!(formula.contains("linux_x64_hash"));
        assert!(formula.contains("on_intel do"));
    }

    #[test]
    fn test_generate_formula_install_section() {
        let data = FormulaData {
            class_name: "Myapp".to_string(),
            desc: "desc".to_string(),
            homepage: "https://x.com".to_string(),
            license: "MIT".to_string(),
            version: "1.0.0".to_string(),
            binaries: HashMap::new(),
        };

        let formula = FormulaGenerator::generate(&data);
        assert!(formula.contains("def install"));
        assert!(formula.contains("bin.install \"myapp\""));
    }

    #[test]
    fn test_generate_formula_test_section() {
        let data = FormulaData {
            class_name: "Cuenv".to_string(),
            desc: "desc".to_string(),
            homepage: "https://x.com".to_string(),
            license: "MIT".to_string(),
            version: "1.0.0".to_string(),
            binaries: HashMap::new(),
        };

        let formula = FormulaGenerator::generate(&data);
        assert!(formula.contains("test do"));
        assert!(formula.contains("assert_match version.to_s"));
        assert!(formula.contains("cuenv --version"));
    }

    #[test]
    fn test_generate_formula_empty_binaries() {
        let data = FormulaData {
            class_name: "Empty".to_string(),
            desc: "No binaries".to_string(),
            homepage: "https://empty.com".to_string(),
            license: "GPL-3.0".to_string(),
            version: "0.0.1".to_string(),
            binaries: HashMap::new(),
        };

        let formula = FormulaGenerator::generate(&data);
        // Should still generate valid structure even with no binaries
        assert!(formula.contains("class Empty < Formula"));
        assert!(formula.contains("on_macos do"));
        assert!(formula.contains("on_linux do"));
        assert!(formula.ends_with("end\n"));
    }

    #[test]
    fn test_formula_special_characters_in_desc() {
        let data = FormulaData {
            class_name: "Test".to_string(),
            desc: "App with special chars: &, <, >, quotes".to_string(),
            homepage: "https://test.com".to_string(),
            license: "MIT".to_string(),
            version: "1.0.0".to_string(),
            binaries: HashMap::new(),
        };

        let formula = FormulaGenerator::generate(&data);
        assert!(formula.contains("App with special chars"));
    }

    #[test]
    fn test_binary_assets_install_section() {
        let mut binaries = HashMap::new();
        for (target, asset, sha) in [
            (Target::DarwinArm64, "cuenv-darwin-arm64", "d1"),
            (Target::LinuxX64, "cuenv-linux-x64", "l1"),
            (Target::LinuxArm64, "cuenv-linux-arm64", "l2"),
        ] {
            binaries.insert(
                target,
                BinaryInfo {
                    url: format!("https://github.com/cuenv/cuenv/releases/download/0.82.0/{asset}"),
                    sha256: sha.to_string(),
                },
            );
        }
        let data = FormulaData {
            class_name: "Cuenv".to_string(),
            desc: "Typed environments".to_string(),
            homepage: "https://github.com/cuenv/cuenv".to_string(),
            license: "AGPL-3.0-or-later".to_string(),
            version: "0.82.0".to_string(),
            binaries,
        };

        let formula = FormulaGenerator::generate_for(&data, AssetKind::Binary);

        let expected_install = r#"
  def install
    binary = if OS.mac? && Hardware::CPU.arm?
      "cuenv-darwin-arm64"
    elsif OS.linux? && Hardware::CPU.intel?
      "cuenv-linux-x64"
    elsif OS.linux? && Hardware::CPU.arm?
      "cuenv-linux-arm64"
    else
      odie "Unsupported platform"
    end
    bin.install binary => "cuenv"
  end
"#;
        assert!(
            formula.contains(expected_install),
            "install section differs:\n{formula}"
        );
        assert!(formula.contains(
            "url \"https://github.com/cuenv/cuenv/releases/download/0.82.0/cuenv-linux-x64\""
        ));
        assert!(!formula.contains("bin.install \"cuenv\""));
    }

    #[test]
    fn test_binary_assets_skip_missing_targets() {
        let mut binaries = HashMap::new();
        binaries.insert(
            Target::LinuxX64,
            BinaryInfo {
                url: "https://example.com/app-linux-x64".to_string(),
                sha256: "x".to_string(),
            },
        );
        let data = FormulaData {
            class_name: "App".to_string(),
            desc: "d".to_string(),
            homepage: "https://example.com".to_string(),
            license: "MIT".to_string(),
            version: "1.0.0".to_string(),
            binaries,
        };

        let formula = FormulaGenerator::generate_for(&data, AssetKind::Binary);
        assert!(formula.contains(
            "binary = if OS.linux? && Hardware::CPU.intel?\n      \"app-linux-x64\"\n    else"
        ));
        assert!(!formula.contains("darwin"));
    }
}
