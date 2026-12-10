//! Provider packages a CUE file imports.
//!
//! Generated provider types live in `cue.mod/gen/<registry>/<namespace>/<type>`
//! and a project imports them. Which providers a module needs is therefore
//! written in its import declarations, which are readable without evaluating
//! anything. That matters because evaluation fails while an imported package
//! is missing: `cuenv sync` reads the imports to tell which providers
//! `cuenv.lock` still has to pin, instead of reporting a failed evaluation.

use std::collections::BTreeSet;

use crate::registry::{DEFAULT_REGISTRY, ProviderSource};

/// Registries whose providers cuenv generates CUE packages for.
const GENERATED_REGISTRIES: [&str; 2] = [DEFAULT_REGISTRY, "registry.opentofu.org"];

/// Every provider the import declarations of the CUE file `source` name.
///
/// An import of `registry.terraform.io/hashicorp/random/resources/random_id`
/// names `registry.terraform.io/hashicorp/random`. Imports of other
/// packages, and of malformed provider addresses, are not providers.
#[must_use]
pub fn imported_providers(source: &str) -> BTreeSet<ProviderSource> {
    import_paths(source)
        .iter()
        .filter_map(|path| provider_of(path))
        .collect()
}

/// The provider whose generated package `import_path` names, if any.
#[must_use]
pub fn provider_of(import_path: &str) -> Option<ProviderSource> {
    let mut parts = import_path.split('/');
    let (hostname, namespace, type_name) = (parts.next()?, parts.next()?, parts.next()?);
    if !GENERATED_REGISTRIES.contains(&hostname) {
        return None;
    }
    let provider = ProviderSource {
        hostname: hostname.to_string(),
        namespace: namespace.to_string(),
        type_name: type_name.to_string(),
    };
    provider.validate().ok()?;
    Some(provider)
}

/// The import paths a CUE file declares, without their `:package` qualifiers.
///
/// Reads the file's head only: attributes, the package clause and the import
/// declarations, which CUE requires before any other declaration.
fn import_paths(source: &str) -> Vec<String> {
    let mut lexer = Lexer { rest: source };
    let mut paths = Vec::new();
    loop {
        match lexer.next_token() {
            Some(Token::Word("package")) => {
                lexer.next_token();
            }
            Some(Token::Word("import")) => read_import_declaration(&mut lexer, &mut paths),
            Some(Token::Punct('@')) => lexer.skip_attribute(),
            _ => return paths,
        }
    }
}

/// `import "path"`, `import name "path"` or a parenthesized list of those.
fn read_import_declaration(lexer: &mut Lexer<'_>, paths: &mut Vec<String>) {
    let grouped = lexer.eat('(');
    loop {
        match lexer.next_token() {
            Some(Token::Text(path)) => {
                paths.push(path.split(':').next().unwrap_or(path).to_string());
                if !grouped {
                    return;
                }
            }
            // An alias: `name`, `.` or `_` before the path.
            Some(Token::Word(_) | Token::Punct('.' | ',' | ';')) => {}
            Some(Token::Punct(')')) if grouped => return,
            _ => return,
        }
    }
}

enum Token<'source> {
    /// An identifier or keyword.
    Word(&'source str),
    /// A quoted string, without its quotes.
    Text(&'source str),
    Punct(char),
}

struct Lexer<'source> {
    rest: &'source str,
}

impl<'source> Lexer<'source> {
    fn skip_trivia(&mut self) {
        loop {
            self.rest = self.rest.trim_start();
            match self.rest.strip_prefix("//") {
                Some(comment) => {
                    self.rest = comment.split_once('\n').map_or("", |(_, after)| after);
                }
                None => return,
            }
        }
    }

    fn eat(&mut self, wanted: char) -> bool {
        self.skip_trivia();
        match self.rest.strip_prefix(wanted) {
            Some(after) => {
                self.rest = after;
                true
            }
            None => false,
        }
    }

    fn next_token(&mut self) -> Option<Token<'source>> {
        self.skip_trivia();
        let first = self.rest.chars().next()?;
        if first == '"' || first == '\'' {
            let body = &self.rest[1..];
            let end = body.find(first)?;
            self.rest = &body[end + 1..];
            return Some(Token::Text(&body[..end]));
        }
        if first.is_alphanumeric() || matches!(first, '_' | '#' | '$') {
            let end = self
                .rest
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '#' | '$')))
                .unwrap_or(self.rest.len());
            let (word, after) = self.rest.split_at(end);
            self.rest = after;
            return Some(Token::Word(word));
        }
        self.rest = &self.rest[first.len_utf8()..];
        Some(Token::Punct(first))
    }

    /// Skip an attribute's name and its balanced parentheses, after its `@`.
    fn skip_attribute(&mut self) {
        self.next_token();
        if !self.eat('(') {
            return;
        }
        let mut depth = 1_u32;
        while depth > 0 {
            match self.next_token() {
                Some(Token::Punct('(')) => depth += 1,
                Some(Token::Punct(')')) => depth -= 1,
                Some(_) => {}
                None => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn providers(source: &str) -> Vec<String> {
        imported_providers(source)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn resource_and_data_source_imports_name_their_provider() {
        let source = r#"
package cuenv

import (
	random "registry.terraform.io/hashicorp/random"
	"registry.terraform.io/hashicorp/random/resources/random_id"
	ds "registry.opentofu.org/acme/example/data/example_lookup:lookup" // trailing
	"github.com/cuenv/cuenv/schema"
)

schema.#Project
"#;
        assert_eq!(
            providers(source),
            [
                "registry.opentofu.org/acme/example",
                "registry.terraform.io/hashicorp/random"
            ]
        );
    }

    #[test]
    fn single_line_imports_and_attributes_are_read() {
        let source = "@extern(embed)\npackage x\nimport \"registry.terraform.io/a/b\"\nimport c \"registry.terraform.io/c/d/resources/e\"\nfoo: 1\nimport \"registry.terraform.io/not/read\"\n";
        assert_eq!(
            providers(source),
            ["registry.terraform.io/a/b", "registry.terraform.io/c/d"]
        );
    }

    #[test]
    fn comments_and_other_registries_are_not_providers() {
        let source = "package x\n// import \"registry.terraform.io/a/b\"\nimport (\n\t\"example.com/a/b\"\n\t\"registry.terraform.io/short\"\n\t\"registry.terraform.io/UPPER/case\"\n)\n";
        assert_eq!(providers(source), Vec::<String>::new());
    }

    #[test]
    fn files_without_imports_and_truncated_files_do_not_panic() {
        for source in [
            "",
            "package x\n",
            "package x\nimport (\n\"registry.terraform.io/a/b",
            "import",
            "@",
            "@x((",
        ] {
            let _ = imported_providers(source);
        }
    }

    fn name() -> impl Strategy<Value = String> {
        "[a-z0-9][a-z0-9-]{0,8}"
    }

    proptest! {
        /// Whatever layout the imports take, each provider is read back once.
        #[test]
        fn imports_round_trip(
            names in proptest::collection::vec((name(), name(), 0_u8..3, 0_u8..3), 0..6),
            grouped in any::<bool>(),
            comment in "[ a-z]{0,12}",
        ) {
            let mut lines = Vec::new();
            let mut expected = BTreeSet::new();
            for (namespace, type_name, depth, alias) in &names {
                let base = format!("registry.terraform.io/{namespace}/{type_name}");
                let path = match depth {
                    0 => base.clone(),
                    1 => format!("{base}/resources/r"),
                    _ => format!("{base}/data/d:q"),
                };
                let aliased = if *alias == 0 { String::new() } else { "name ".to_string() };
                lines.push(format!("{aliased}\"{path}\""));
                expected.insert(base);
            }
            let body = if grouped {
                format!("import (\n\t{}\n)\n", lines.join("\n\t"))
            } else {
                lines.iter().fold(String::new(), |body, line| body + "import " + line + "\n")
            };
            let source = format!("// {comment}\npackage p\n\n{body}\nfield: 1\n");
            let found: BTreeSet<String> =
                imported_providers(&source).iter().map(ToString::to_string).collect();
            prop_assert_eq!(found, expected);
        }

        /// Arbitrary text never panics the scanner.
        #[test]
        fn arbitrary_text_is_tolerated(source in "\\PC{0,200}") {
            let _ = imported_providers(&source);
        }
    }
}
