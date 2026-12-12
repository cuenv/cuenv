//! OCI token scopes (Go `ociauth.Scope`): sets of `type:resource:action` grants.

use std::collections::{BTreeMap, BTreeSet};

const PULL: u8 = 1;
const PUSH: u8 = 2;

/// A set of resource scopes, or the unlimited scope.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scope {
    /// The text this scope was parsed from, which `to_string` keeps verbatim, as Go does.
    original: Option<String>,
    unlimited: bool,
    /// Repository name → known action bits. `""` stands for `registry:catalog:*`.
    repositories: BTreeMap<String, u8>,
    /// Scopes with unknown types or actions, as `(type, resource, action)`.
    others: BTreeSet<(String, String, String)>,
}

impl PartialEq for Scope {
    fn eq(&self, other: &Self) -> bool {
        self.unlimited == other.unlimited
            && self.repositories == other.repositories
            && self.others == other.others
    }
}

impl Scope {
    pub(crate) fn unlimited() -> Self {
        Self {
            unlimited: true,
            ..Self::default()
        }
    }

    pub(crate) fn repository_pull(repository: &str) -> Self {
        let mut scope = Self::default();
        scope.repositories.insert(repository.to_owned(), PULL);
        scope
    }

    pub(crate) fn repository_pull_push(repository: &str) -> Self {
        let mut scope = Self::default();
        scope.repositories.insert(repository.to_owned(), PULL | PUSH);
        scope
    }

    /// Parses a space-separated scope list such as `repository:foo/bar:pull,push`.
    pub(crate) fn parse(text: &str) -> Self {
        let mut scope = Self::default();
        for field in text.split_whitespace() {
            let parts: Vec<&str> = field.split(':').collect();
            let [kind, resource, actions] = parts[..] else {
                scope
                    .others
                    .insert((field.to_owned(), String::new(), String::new()));
                continue;
            };
            for action in actions.split(',') {
                scope.insert(kind, resource, action);
            }
        }
        scope.original = Some(text.to_owned());
        scope
    }

    fn insert(&mut self, kind: &str, resource: &str, action: &str) {
        let known = match (kind, resource, action) {
            ("registry", "catalog", "*") => Some(("", PULL)),
            ("repository", _, "pull") => Some((resource, PULL)),
            ("repository", _, "push") => Some((resource, PUSH)),
            _ => None,
        };
        match known {
            Some((repository, bit)) => {
                *self.repositories.entry(repository.to_owned()).or_default() |= bit;
            }
            None => {
                self.others
                    .insert((kind.to_owned(), resource.to_owned(), action.to_owned()));
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.unlimited && self.repositories.is_empty() && self.others.is_empty()
    }

    pub(crate) fn union(&self, other: &Self) -> Self {
        if self.unlimited || other.unlimited {
            return Self::unlimited();
        }
        if other.is_empty() || self == other {
            return self.clone();
        }
        let mut union = Self {
            original: None,
            unlimited: false,
            repositories: self.repositories.clone(),
            others: self.others.union(&other.others).cloned().collect(),
        };
        for (repository, bits) in &other.repositories {
            *union.repositories.entry(repository.clone()).or_default() |= bits;
        }
        if &union == self { self.clone() } else { union }
    }

    pub(crate) fn contains(&self, other: &Self) -> bool {
        if self.unlimited {
            return true;
        }
        if other.unlimited {
            return false;
        }
        other.repositories.iter().all(|(repository, bits)| {
            self.repositories
                .get(repository)
                .is_some_and(|have| have & bits == *bits)
        }) && other.others.is_subset(&self.others)
    }
}

impl std::fmt::Display for Scope {
    /// The original text if parsed, else the canonical form: resource scopes sorted, with the
    /// actions on one repository joined by `,`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.unlimited {
            return f.write_str("*");
        }
        if let Some(original) = &self.original {
            return f.write_str(original);
        }
        let mut scopes: Vec<(&str, &str, &str)> = self
            .others
            .iter()
            .map(|(k, r, a)| (k.as_str(), r.as_str(), a.as_str()))
            .collect();
        for (repository, bits) in &self.repositories {
            if repository.is_empty() {
                scopes.push(("registry", "catalog", "*"));
                continue;
            }
            for (bit, action) in [(PULL, "pull"), (PUSH, "push")] {
                if bits & bit != 0 {
                    scopes.push(("repository", repository, action));
                }
            }
        }
        scopes.sort_unstable();
        let mut previous: Option<(&str, &str)> = None;
        for (i, &(kind, resource, action)) in scopes.iter().enumerate() {
            if kind == "repository" && previous == Some((kind, resource)) {
                write!(f, ",{action}")?;
                continue;
            }
            if i > 0 {
                f.write_str(" ")?;
            }
            f.write_str(kind)?;
            if !resource.is_empty() || !action.is_empty() {
                write!(f, ":{resource}:{action}")?;
            }
            previous = Some((kind, resource));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_parse_union_contain_and_print_like_go() {
        let a = Scope::parse("repository:foo:pull");
        let b = Scope::parse("repository:foo:push repository:bar:pull registry:catalog:* x");
        let union = a.union(&b);
        assert_eq!(
            union.to_string(),
            "registry:catalog:* repository:bar:pull repository:foo:pull,push x"
        );
        assert!(union.contains(&a) && union.contains(&b));
        assert!(!a.contains(&b));
        // Union with an equal or empty scope keeps the original text.
        assert_eq!(
            a.union(&Scope::repository_pull("foo")).to_string(),
            "repository:foo:pull"
        );
        assert!(Scope::unlimited().contains(&b));
        assert!(!b.contains(&Scope::unlimited()));
    }
}
