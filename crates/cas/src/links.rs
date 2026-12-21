//! Which symbolic links a stored tree may hold.
//!
//! A package manager's output is full of links: pnpm and Bun's isolated
//! linker wire `node_modules/<pkg>` to a store entry and each store entry to
//! its dependencies with relative links. A tree that holds them has to be
//! restorable from a cache that other machines write to, so a link is only
//! accepted when it is harmless to create:
//!
//! - the target is relative, never absolute, and never empty;
//! - resolved lexically from where the link sits, it does not climb above the
//!   number of ancestors the policy allows.
//!
//! The check is lexical on purpose. Resolving against the file system would
//! make the verdict depend on what happens to exist, and a restore must give
//! the same answer on every machine.
//!
//! A link is never followed while a tree is written: every name in a
//! directory is unique and links are created last, so no later entry can be
//! written through one. See `crate::merkle`.

use crate::error::{Error, Result};
use std::path::{Component, Path};

/// How far a link inside a tree may point out of it.
///
/// A policy counts the ancestors of the tree's root directory that a link may
/// climb to. [`LinkPolicy::contained`] allows none. An output at
/// `packages/p/node_modules` of a workspace holds a link to `../../lib`, which
/// reaches `packages/lib`, so that output needs a policy that reaches two
/// levels above the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkPolicy {
    ceiling: usize,
}

/// A link as it sits in a tree, for [`LinkPolicy::check`].
#[derive(Debug, Clone, Copy)]
pub struct LinkSite<'link> {
    /// Directories between the tree's root and the directory holding the link.
    pub depth: usize,
    /// The link's own name.
    pub name: &'link str,
    /// The link's target, as written.
    pub target: &'link str,
}

impl LinkPolicy {
    /// Links may point only inside the tree.
    #[must_use]
    pub const fn contained() -> Self {
        Self { ceiling: 0 }
    }

    /// Links may climb up to `levels` ancestors above the tree's root.
    #[must_use]
    pub const fn within_ancestors(levels: usize) -> Self {
        Self { ceiling: levels }
    }

    /// The number of ancestors above the root that a link may reach.
    #[must_use]
    pub const fn ceiling(self) -> usize {
        self.ceiling
    }

    /// Accept or refuse one link.
    ///
    /// # Errors
    ///
    /// Returns an error naming the link when its target is empty, absolute,
    /// holds a NUL byte, or climbs above the policy's ceiling.
    pub fn check(self, site: LinkSite<'_>) -> Result<()> {
        let LinkSite {
            depth,
            name,
            target,
        } = site;
        if target.is_empty() {
            return Err(refuse(name, target, "its target is empty"));
        }
        if target.contains('\0') {
            return Err(refuse(name, target, "its target holds a NUL byte"));
        }
        let floor = -isize::try_from(self.ceiling).unwrap_or(isize::MAX);
        let mut position = isize::try_from(depth).unwrap_or(isize::MAX);
        for component in Path::new(target).components() {
            match component {
                Component::Normal(_) => position = position.saturating_add(1),
                Component::ParentDir => {
                    position = position.saturating_sub(1);
                    if position < floor {
                        return Err(refuse(
                            name,
                            target,
                            "it climbs out of the place the tree may reach",
                        ));
                    }
                }
                Component::CurDir => {}
                Component::RootDir | Component::Prefix(_) => {
                    return Err(refuse(name, target, "its target is absolute"));
                }
            }
        }
        Ok(())
    }
}

fn refuse(name: &str, target: &str, why: &str) -> Error {
    Error::configuration(format!(
        "refusing symbolic link {name:?} -> {target:?}: {why}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(policy: LinkPolicy, depth: usize, target: &str) -> Result<()> {
        policy.check(LinkSite {
            depth,
            name: "link",
            target,
        })
    }

    #[test]
    fn a_link_inside_the_tree_is_accepted() {
        let policy = LinkPolicy::contained();
        assert!(check(policy, 0, "sibling").is_ok());
        assert!(check(policy, 2, "../../top/file").is_ok());
        assert!(check(policy, 1, "../a/./b").is_ok());
    }

    #[test]
    fn a_link_that_climbs_out_is_refused_unless_the_policy_reaches_that_far() {
        assert!(check(LinkPolicy::contained(), 0, "../x").is_err());
        assert!(check(LinkPolicy::contained(), 1, "../../x").is_err());
        assert!(check(LinkPolicy::within_ancestors(2), 0, "../../x").is_ok());
        assert!(check(LinkPolicy::within_ancestors(2), 0, "../../../x").is_err());
    }

    #[test]
    fn a_link_may_not_come_back_in_after_leaving() {
        // Lexically `a/../..` is one level above where it started, whatever
        // `a` is, so it is judged by that and not by what a walk would find.
        assert!(check(LinkPolicy::contained(), 0, "a/../..").is_err());
        assert!(check(LinkPolicy::contained(), 0, "a/../b").is_ok());
    }

    #[test]
    fn absolute_empty_and_nul_targets_are_refused() {
        let policy = LinkPolicy::within_ancestors(8);
        assert!(check(policy, 0, "/etc/passwd").is_err());
        assert!(check(policy, 0, "").is_err());
        assert!(check(policy, 0, "a\0b").is_err());
    }
}
