//! JSON export of an evaluated instance: whole, or limited to named paths.

use std::collections::BTreeMap;

use rscue_core::ValueView;
use rscue_export::{ExportError, Exporter, JsonExporter, JsonOptions, Lenient};

use super::paths::{CuePath, Lookup, lookup};

/// The export every instance gets: compact JSON where a value that is not
/// concrete yet (an undefined reference, a missing required field) is `null`.
fn lenient_exporter() -> JsonExporter {
    JsonExporter::new(JsonOptions::compact().with_lenient(Lenient::Yes))
}

/// Exports `value` as compact JSON, writing `null` for what is not concrete.
pub(crate) fn export_lenient(value: &dyn ValueView) -> Result<String, ExportError> {
    let bytes = lenient_exporter().export_to_vec(value)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// A projection of an instance: the exported text of each requested path,
/// nested as in the instance.
#[derive(Default)]
enum Node {
    #[default]
    Empty,
    Leaf(String),
    Branch(BTreeMap<String, Node>),
}

/// Exports only the listed paths of `value`, nested as they are in `value`:
/// exporting `a.b` and `c` yields `{"a":{"b":…},"c":…}`. A path that does not
/// exist is left out. Nothing outside the listed paths is exported.
pub(crate) fn export_projected(
    value: &dyn ValueView,
    paths: &[CuePath],
) -> Result<String, ExportError> {
    // Shorter paths first, so a path exported whole is not replaced by the
    // partial object of a longer path below it.
    let mut ordered: Vec<&CuePath> = paths.iter().collect();
    ordered.sort_by_key(|path| path.selectors().len());
    let mut root = Node::Branch(BTreeMap::new());
    for path in ordered {
        let Lookup::Found(field) = lookup(value, path) else {
            continue;
        };
        let text = export_lenient(field)?;
        insert(&mut root, &path.field_labels(), text);
    }
    let mut output = String::new();
    write_node(&root, &mut output);
    Ok(output)
}

/// Stores `text` under `labels`, creating intermediate objects. A value
/// already stored at or above `labels` is kept.
fn insert(node: &mut Node, labels: &[&str], text: String) {
    let Node::Branch(children) = node else {
        return;
    };
    let Some((label, rest)) = labels.split_first() else {
        return;
    };
    if rest.is_empty() {
        children
            .entry((*label).to_owned())
            .or_insert(Node::Leaf(text));
        return;
    }
    let child = children
        .entry((*label).to_owned())
        .or_insert_with(|| Node::Branch(BTreeMap::new()));
    insert(child, rest, text);
}

fn write_node(node: &Node, output: &mut String) {
    match node {
        Node::Empty => output.push_str("null"),
        Node::Leaf(text) => output.push_str(text),
        Node::Branch(children) => {
            output.push('{');
            for (index, (label, child)) in children.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_label(label, output);
                output.push(':');
                write_node(child, output);
            }
            output.push('}');
        }
    }
}

fn write_label(label: &str, output: &mut String) {
    // `serde_json` escapes exactly as JSON requires; a string cannot fail.
    match serde_json::to_string(label) {
        Ok(quoted) => output.push_str(&quoted),
        Err(_) => output.push_str("\"\""),
    }
}
