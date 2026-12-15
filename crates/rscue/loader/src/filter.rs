//! File-level build tag, dotfile, and test/tool filtering for CUE packages.

use std::path::Path;

use rustc_hash::FxHashSet;

use crate::error::LoaderError;
use crate::scanner::{BuildAttr, ScannedFileHeader, eval_build_expr, parse_build_expr};

/// Options controlling which `.cue` files are included in a loaded package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildOptions {
    /// Active CLI/context tags (`-t foo`, `-t env=prod`).
    /// Only entries without `=` act as boolean build tags in `@if(...)`.
    pub tags: Vec<String>,
    /// Include `*_test.cue` files in the main module.
    pub include_tests: bool,
    /// Include `*_tool.cue` files in the main module.
    pub include_tools: bool,
    /// Include all `.cue` files regardless of `@if(...)` and `@ignore()` attributes.
    pub all_cue_files: bool,
}

impl BuildOptions {
    /// Collects the active boolean build tags (omitting `key=value` injection tags).
    pub fn boolean_tag_set(&self) -> FxHashSet<&str> {
        self.tags
            .iter()
            .filter(|t| !t.contains('='))
            .map(String::as_str)
            .collect()
    }
}

/// Context passed to [`BuildFilter`] when evaluating whether a file is built.
#[derive(Clone, Debug)]
pub struct BuildFilterContext<'a> {
    /// `true` when the file belongs to the main module (or standalone files outside a module).
    /// External module dependencies ignore user build tags and exclude `_test.cue`/`_tool.cue`.
    pub in_main_module: bool,
    /// `true` when the file was passed explicitly as a file argument (allows dotfiles, `_` files, etc.).
    pub explicit_file_arg: bool,
    /// Active build options.
    pub options: &'a BuildOptions,
}

/// Reason a `.cue` file was excluded from a package build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExcludeReason {
    /// The not cue file variant.
    NotCueFile,
    /// The dotfile variant.
    Dotfile,
    /// The underscore file variant.
    UnderscoreFile,
    /// The test file variant.
    TestFile,
    /// The tool file variant.
    ToolFile,
    /// The ignore attr variant.
    IgnoreAttr,
    /// The build tag mismatch variant.
    BuildTagMismatch {
        /// The expr.
        expr: String,
    },
    /// The missing package decl variant.
    MissingPackageDecl,
    /// The package mismatch variant.
    PackageMismatch {
        /// The found.
        found: String,
        /// The expected.
        expected: String,
    },
}

/// Decision returned by [`BuildFilter`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildDecision {
    /// The include variant.
    Include,
    /// The exclude variant.
    Exclude(ExcludeReason),
}

impl BuildDecision {
    #[inline]
    #[must_use]
    /// Returns whether included holds.
    pub fn is_included(&self) -> bool {
        matches!(self, Self::Include)
    }
}

/// Trait governing filename and `@if(...)`/`@ignore()` build filtering.
pub trait BuildFilter: Send + Sync {
    /// Fast pre-read check based only on filename conventions (`.cue`, `.`, `_`, `_test.cue`, `_tool.cue`).
    fn check_filename(&self, file_path: &Path, ctx: &BuildFilterContext<'_>) -> BuildDecision;

    /// Evaluates file-level build attributes (`@if(...)`, `@ignore()`) from a scanned header.
    ///
    /// # Errors
    ///
    /// Returns an error if check header fails.
    fn check_header(
        &self,
        header: &ScannedFileHeader,
        file_path: &Path,
        ctx: &BuildFilterContext<'_>,
    ) -> Result<BuildDecision, LoaderError>;

    /// Combined filename and header filter check.
    ///
    /// # Errors
    ///
    /// Returns an error if should include fails.
    fn should_include(
        &self,
        header: &ScannedFileHeader,
        file_path: &Path,
        ctx: &BuildFilterContext<'_>,
    ) -> Result<BuildDecision, LoaderError> {
        let name_decision = self.check_filename(file_path, ctx);
        if !name_decision.is_included() {
            return Ok(name_decision);
        }
        self.check_header(header, file_path, ctx)
    }
}

impl<B: BuildFilter + ?Sized> BuildFilter for &B {
    #[inline]
    fn check_filename(&self, file_path: &Path, ctx: &BuildFilterContext<'_>) -> BuildDecision {
        (**self).check_filename(file_path, ctx)
    }

    #[inline]
    fn check_header(
        &self,
        header: &ScannedFileHeader,
        file_path: &Path,
        ctx: &BuildFilterContext<'_>,
    ) -> Result<BuildDecision, LoaderError> {
        (**self).check_header(header, file_path, ctx)
    }
}

impl<B: BuildFilter + ?Sized> BuildFilter for std::sync::Arc<B> {
    #[inline]
    fn check_filename(&self, file_path: &Path, ctx: &BuildFilterContext<'_>) -> BuildDecision {
        (**self).check_filename(file_path, ctx)
    }

    #[inline]
    fn check_header(
        &self,
        header: &ScannedFileHeader,
        file_path: &Path,
        ctx: &BuildFilterContext<'_>,
    ) -> Result<BuildDecision, LoaderError> {
        (**self).check_header(header, file_path, ctx)
    }
}

/// Standard CUE [`BuildFilter`] implementation matching official Go `cue/load` rules.
#[derive(Copy, Clone, Debug, Default)]
pub struct DefaultBuildFilter;

impl BuildFilter for DefaultBuildFilter {
    fn check_filename(&self, file_path: &Path, ctx: &BuildFilterContext<'_>) -> BuildDecision {
        let Some(name) = file_path.file_name().map(std::ffi::OsStr::as_encoded_bytes) else {
            return BuildDecision::Exclude(ExcludeReason::NotCueFile);
        };
        if !name.ends_with(b".cue") {
            return BuildDecision::Exclude(ExcludeReason::NotCueFile);
        }
        if ctx.explicit_file_arg {
            return BuildDecision::Include;
        }
        if name.starts_with(b".") {
            return BuildDecision::Exclude(ExcludeReason::Dotfile);
        }
        if name.ends_with(b"_test.cue") {
            if ctx.in_main_module && ctx.options.include_tests {
                return BuildDecision::Include;
            }
            return BuildDecision::Exclude(ExcludeReason::TestFile);
        }
        if name.ends_with(b"_tool.cue") {
            if ctx.in_main_module && ctx.options.include_tools {
                return BuildDecision::Include;
            }
            return BuildDecision::Exclude(ExcludeReason::ToolFile);
        }
        if name.starts_with(b"_") {
            return BuildDecision::Exclude(ExcludeReason::UnderscoreFile);
        }
        BuildDecision::Include
    }

    fn check_header(
        &self,
        header: &ScannedFileHeader,
        file_path: &Path,
        ctx: &BuildFilterContext<'_>,
    ) -> Result<BuildDecision, LoaderError> {
        if ctx.options.all_cue_files {
            return Ok(BuildDecision::Include);
        }
        let Some(attr) = &header.build_attr else {
            return Ok(BuildDecision::Include);
        };
        match attr {
            BuildAttr::Ignore { .. } => Ok(BuildDecision::Exclude(ExcludeReason::IgnoreAttr)),
            BuildAttr::If { expr_src, .. } => {
                let expr = parse_build_expr(file_path, expr_src)?;
                let active = if ctx.in_main_module {
                    let tags = ctx.options.boolean_tag_set();
                    eval_build_expr(&expr, &|tag| tags.contains(tag))
                } else {
                    eval_build_expr(&expr, &|_| false)
                };
                if active {
                    Ok(BuildDecision::Include)
                } else {
                    Ok(BuildDecision::Exclude(ExcludeReason::BuildTagMismatch {
                        expr: expr_src.clone(),
                    }))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{FastHeaderScanner, HeaderScanner};

    #[test]
    fn filename_and_build_tag_filtering() {
        let filter = DefaultBuildFilter;
        let opts = BuildOptions {
            tags: vec!["prod".to_owned(), "env=staging".to_owned()],
            include_tests: false,
            include_tools: false,
            all_cue_files: false,
        };
        let dir_ctx = BuildFilterContext {
            in_main_module: true,
            explicit_file_arg: false,
            options: &opts,
        };
        assert_eq!(
            filter.check_filename(Path::new(".rules.cue"), &dir_ctx),
            BuildDecision::Exclude(ExcludeReason::Dotfile)
        );
        assert_eq!(
            filter.check_filename(Path::new("foo_test.cue"), &dir_ctx),
            BuildDecision::Exclude(ExcludeReason::TestFile)
        );
        assert_eq!(
            filter.check_filename(Path::new("_internal.cue"), &dir_ctx),
            BuildDecision::Exclude(ExcludeReason::UnderscoreFile)
        );

        let file_ctx = BuildFilterContext {
            in_main_module: true,
            explicit_file_arg: true,
            options: &opts,
        };
        assert_eq!(
            filter.check_filename(Path::new(".rules.cue"), &file_ctx),
            BuildDecision::Include
        );

        let h_match = FastHeaderScanner
            .scan_header(Path::new("a.cue"), "@if(prod && !env)\npackage app\n")
            .unwrap();
        assert_eq!(
            filter
                .should_include(&h_match, Path::new("a.cue"), &dir_ctx)
                .unwrap(),
            BuildDecision::Include
        );

        let h_miss = FastHeaderScanner
            .scan_header(Path::new("b.cue"), "@if(env)\npackage app\n")
            .unwrap();
        assert!(matches!(
            filter
                .should_include(&h_miss, Path::new("b.cue"), &dir_ctx)
                .unwrap(),
            BuildDecision::Exclude(ExcludeReason::BuildTagMismatch { .. })
        ));
    }
}
