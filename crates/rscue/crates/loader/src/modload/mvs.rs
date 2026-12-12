use std::collections::BTreeMap;

use crate::module::Version;
use crate::semver;

/// The selected versions in Go's mvs.Graph.
#[derive(Default)]
pub(super) struct Graph<'a> {
    // An empty version (the main module) takes precedence over all versions.
    selected: BTreeMap<&'a str, String>,
}

impl<'a> Graph<'a> {
    /// Ports Graph.Require's version selection for a list of dependencies.
    pub(super) fn require(&mut self, versions: impl IntoIterator<Item = &'a Version>) {
        for v in versions {
            let version = v.version();
            self.selected
                .entry(v.path())
                .and_modify(|old| {
                    if version.is_empty()
                        || (!old.is_empty() && semver::compare(version, old).is_gt())
                    {
                        version.clone_into(old);
                    }
                })
                .or_insert_with(|| version.to_owned());
        }
    }
}

/// Builds the pruned graph in modrequirements.readModGraph.
///
/// Dependencies of roots affect selection. Their own dependencies are only
/// loaded when they become roots.
pub(super) fn select(
    main: &Version,
    roots: &[Version],
    requirements: &[Vec<Version>],
) -> BTreeMap<String, String> {
    let mut graph = Graph::default();
    graph.require(std::iter::once(main).chain(roots));
    for requires in requirements {
        graph.require(requires);
    }
    graph
        .selected
        .into_iter()
        .map(|(path, version)| (path.to_owned(), version))
        .collect()
}
