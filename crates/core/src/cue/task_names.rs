//! Sequence task `_name` injection for `schema.#Task` items inside lists.
//!
//! Named tasks and group children derive `_name` in CUE via label aliases, while
//! list elements inside `schema.#TaskSequence` need engine-side injection so
//! computed output references (`stdout`, `stderr`, `exitCode`) carry their
//! sequence-qualified name (e.g. `release-check[0]`, `release-check[2].verify`).

use super::export::lookup_path;
use super::paths::PathSelector;
use rscue_core::{IdxRange, Interner, LabelKind, PkgId, Span, ValueKind, ValueView};
use rscue_evaluator::EvaluatedValue;
use rscue_hir::{
    HirArena, HirDecl, HirExpr, HirExprId, HirField, HirFieldConjunct, HirStruct, HirStructId,
    UniverseSymbol,
};
use rscue_parser::FieldConstraint;
use std::collections::BTreeMap;

/// The CUE import path of cuenv's schema package defining `_name`.
pub const SCHEMA_PACKAGE_PATH: &str = "github.com/cuenv/cuenv/schema";

/// A discovered task node inside a sequence that needs its `_name` filled.
#[derive(Debug, Clone)]
pub struct SequenceTaskFill {
    /// Selector path below the root instance (starts with `task_field`).
    pub path: Vec<PathSelector>,
    /// Fully-qualified task name to inject into `_name`.
    pub task_name: String,
    /// List lengths along each `Index` selector so the overlay list has matching arity.
    pub list_lengths: Vec<usize>,
}

/// Discover every task-shaped node below `task_field` that resides inside a sequence.
#[must_use]
pub fn discover_sequence_task_fills(
    root: &EvaluatedValue,
    task_field: &str,
) -> Vec<SequenceTaskFill> {
    if task_field.is_empty() {
        return Vec::new();
    }
    let start_path = [PathSelector::Field(task_field.to_owned())];
    let Some(tasks_val) = lookup_path(root, &start_path) else {
        return Vec::new();
    };
    let mut state = DiscoveryState {
        fills: Vec::new(),
        path: start_path.to_vec(),
        list_lengths: Vec::new(),
    };
    state.walk(tasks_val, "");
    state.fills
}

struct DiscoveryState {
    fills: Vec<SequenceTaskFill>,
    path: Vec<PathSelector>,
    list_lengths: Vec<usize>,
}

impl DiscoveryState {
    fn walk(&mut self, node: &dyn ValueView, prefix: &str) {
        let Some(node) = unwrap_default(node) else {
            return;
        };
        match node.kind() {
            ValueKind::Struct => {
                if is_task_shaped(node) {
                    if prefix.contains('[') {
                        self.fills.push(SequenceTaskFill {
                            path: self.path.clone(),
                            task_name: prefix.to_owned(),
                            list_lengths: self.list_lengths.clone(),
                        });
                    }
                    return;
                }
                let is_group = is_task_group(node);
                let len = node.struct_len();
                for index in 0..len {
                    let Some((info, child)) = node.struct_field(index) else {
                        continue;
                    };
                    if !info.is_exported_data() {
                        continue;
                    }
                    if is_group
                        && matches!(
                            info.label.as_str(),
                            "type" | "dependsOn" | "maxConcurrency" | "description"
                        )
                    {
                        continue;
                    }
                    let child_prefix = if prefix.is_empty() {
                        info.label.clone()
                    } else {
                        format!("{prefix}.{}", info.label)
                    };
                    self.path.push(PathSelector::Field(info.label.clone()));
                    self.walk(child, &child_prefix);
                    self.path.pop();
                }
            }
            ValueKind::List => {
                let len = node.list_len();
                self.list_lengths.push(len);
                for index in 0..len {
                    if let Some(elem) = node.list_elem(index) {
                        let child_prefix = format!("{prefix}[{index}]");
                        self.path.push(PathSelector::Index(index));
                        self.walk(elem, &child_prefix);
                        self.path.pop();
                    }
                }
                self.list_lengths.pop();
            }
            _ => {}
        }
    }
}

fn unwrap_default(mut value: &dyn ValueView) -> Option<&dyn ValueView> {
    let mut depth = 0usize;
    while value.kind() == ValueKind::Disjunction {
        depth += 1;
        if depth > 32 {
            return None;
        }
        value = value.default_view()?;
    }
    Some(value)
}

fn is_task_shaped(value: &dyn ValueView) -> bool {
    has_non_error_field(value, "command") || has_non_error_field(value, "script")
}

fn is_task_group(value: &dyn ValueView) -> bool {
    let Some(field) = find_exported_field(value, "type") else {
        return false;
    };
    unwrap_default(field).and_then(ValueView::as_str) == Some("group")
}

fn has_non_error_field(value: &dyn ValueView, name: &str) -> bool {
    let Some(field) = find_exported_field(value, name) else {
        return false;
    };
    let Some(resolved) = unwrap_default(field) else {
        return false;
    };
    resolved.kind() != ValueKind::Bottom
}

fn find_exported_field<'val>(
    value: &'val dyn ValueView,
    name: &str,
) -> Option<&'val dyn ValueView> {
    let len = value.struct_len();
    for index in 0..len {
        if let Some((info, child)) = value.struct_field(index)
            && info.is_exported_data()
            && info.label == name
        {
            return Some(child);
        }
    }
    None
}

/// Tree node used to construct a single synthetic HIR overlay struct for one or more fills.
enum OverlayNode {
    Struct(BTreeMap<String, Self>),
    List {
        len: usize,
        items: BTreeMap<usize, Self>,
    },
    TaskName(String),
}

/// Build a synthetic [`HirStructId`] that sets `_name` (scoped to `schema_pkg_id`)
/// at the exact path of every fill in `fills`.
#[must_use]
pub fn build_fills_overlay(
    fills: &[SequenceTaskFill],
    schema_pkg_id: PkgId,
    hir: &mut HirArena,
) -> HirStructId {
    let mut root = OverlayNode::Struct(BTreeMap::new());
    for fill in fills {
        let inserter = FillInserter {
            task_name: &fill.task_name,
        };
        inserter.insert(&mut root, &fill.path, &fill.list_lengths);
    }
    let builder = OverlayHirBuilder { schema_pkg_id };
    match root {
        OverlayNode::Struct(map) => builder.build_struct(&map, hir),
        OverlayNode::List { .. } | OverlayNode::TaskName(_) => {
            OverlayHirBuilder::build_empty_struct(hir)
        }
    }
}

struct FillInserter<'name> {
    task_name: &'name str,
}

impl FillInserter<'_> {
    fn insert(&self, node: &mut OverlayNode, path: &[PathSelector], list_lengths: &[usize]) {
        let Some((head, tail)) = path.split_first() else {
            *node = OverlayNode::TaskName(self.task_name.to_owned());
            return;
        };
        match head {
            PathSelector::Field(label) => {
                if !matches!(node, OverlayNode::Struct(_)) {
                    *node = OverlayNode::Struct(BTreeMap::new());
                }
                if let OverlayNode::Struct(map) = node {
                    let child = map.entry(label.clone()).or_insert_with(|| {
                        if tail.is_empty() {
                            OverlayNode::TaskName(self.task_name.to_owned())
                        } else {
                            OverlayNode::Struct(BTreeMap::new())
                        }
                    });
                    self.insert(child, tail, list_lengths);
                }
            }
            PathSelector::Index(idx) => {
                let (len, rest_lengths) = list_lengths
                    .split_first()
                    .map_or((idx + 1, &[][..]), |(l, r)| (*l, r));
                if !matches!(node, OverlayNode::List { .. }) {
                    *node = OverlayNode::List {
                        len,
                        items: BTreeMap::new(),
                    };
                }
                if let OverlayNode::List { items, .. } = node {
                    let child = items.entry(*idx).or_insert_with(|| {
                        if tail.is_empty() {
                            OverlayNode::TaskName(self.task_name.to_owned())
                        } else {
                            OverlayNode::Struct(BTreeMap::new())
                        }
                    });
                    self.insert(child, tail, rest_lengths);
                }
            }
        }
    }
}

struct OverlayHirBuilder {
    schema_pkg_id: PkgId,
}

impl OverlayHirBuilder {
    fn build_empty_struct(hir: &mut HirArena) -> HirStructId {
        hir.alloc_struct(HirStruct {
            fields: IdxRange::empty(),
            dynamic_fields: IdxRange::empty(),
            patterns: IdxRange::empty(),
            ellipses: IdxRange::empty(),
            lets: IdxRange::empty(),
            aliases: IdxRange::empty(),
            embeddings: IdxRange::empty(),
            comprehensions: IdxRange::empty(),
            attrs: IdxRange::empty(),
            decls: IdxRange::empty(),
            closed_hash: false,
            has_ellipsis: false,
            span: Span::dummy(),
        })
    }

    fn build_expr(&self, node: &OverlayNode, hir: &mut HirArena) -> HirExprId {
        let span = Span::dummy();
        match node {
            OverlayNode::Struct(map) => {
                let struct_id = self.build_struct(map, hir);
                hir.alloc_expr(HirExpr::Struct { struct_id, span })
            }
            OverlayNode::List { len, items } => {
                let mut elem_ids = Vec::with_capacity(*len);
                for index in 0..*len {
                    if let Some(item) = items.get(&index) {
                        elem_ids.push(self.build_expr(item, hir));
                    } else {
                        elem_ids.push(hir.alloc_expr(HirExpr::Ref {
                            reference: rscue_hir::ResolvedRef::Universe(UniverseSymbol::Top),
                            span,
                        }));
                    }
                }
                let elems = hir.alloc_expr_list(elem_ids);
                hir.alloc_expr(HirExpr::List {
                    elems,
                    ellipsis: None,
                    closed_hash: false,
                    span,
                })
            }
            OverlayNode::TaskName(name) => {
                let str_id = hir.intern_str(name);
                let val_expr = hir.alloc_expr(HirExpr::String {
                    value: str_id,
                    span,
                });
                let label = hir.interner_mut().intern_label(
                    "_name",
                    LabelKind::Hidden,
                    Some(self.schema_pkg_id),
                );
                let conjuncts = hir.alloc_field_conjuncts([HirFieldConjunct {
                    value: val_expr,
                    constraint: FieldConstraint::None,
                    attrs: IdxRange::empty(),
                    module: None,
                    span,
                }]);
                let conjunct_id = conjuncts.iter().next();
                let field_id = hir.alloc_field(HirField {
                    label,
                    binds_in_scope: false,
                    constraint: FieldConstraint::None,
                    conjuncts,
                    attrs: IdxRange::empty(),
                    span,
                });
                let fields = hir.alloc_field_list([field_id]);
                let decls = if let Some(cid) = conjunct_id {
                    let decl = hir.alloc_decl(HirDecl::Field {
                        field: field_id,
                        conjunct: cid,
                    });
                    hir.alloc_decl_list([decl])
                } else {
                    IdxRange::empty()
                };
                let struct_id = hir.alloc_struct(HirStruct {
                    fields,
                    dynamic_fields: IdxRange::empty(),
                    patterns: IdxRange::empty(),
                    ellipses: IdxRange::empty(),
                    lets: IdxRange::empty(),
                    aliases: IdxRange::empty(),
                    embeddings: IdxRange::empty(),
                    comprehensions: IdxRange::empty(),
                    attrs: IdxRange::empty(),
                    decls,
                    closed_hash: false,
                    has_ellipsis: false,
                    span,
                });
                hir.alloc_expr(HirExpr::Struct { struct_id, span })
            }
        }
    }

    fn build_struct(&self, map: &BTreeMap<String, OverlayNode>, hir: &mut HirArena) -> HirStructId {
        let span = Span::dummy();
        let mut field_ids = Vec::with_capacity(map.len());
        let mut decl_ids = Vec::with_capacity(map.len());
        for (key, child) in map {
            let child_expr = self.build_expr(child, hir);
            let label = hir
                .interner_mut()
                .intern_label(key, LabelKind::Regular, None);
            let conjuncts = hir.alloc_field_conjuncts([HirFieldConjunct {
                value: child_expr,
                constraint: FieldConstraint::None,
                attrs: IdxRange::empty(),
                module: None,
                span,
            }]);
            let conjunct_id = conjuncts.iter().next();
            let field_id = hir.alloc_field(HirField {
                label,
                binds_in_scope: false,
                constraint: FieldConstraint::None,
                conjuncts,
                attrs: IdxRange::empty(),
                span,
            });
            field_ids.push(field_id);
            if let Some(cid) = conjunct_id {
                decl_ids.push(hir.alloc_decl(HirDecl::Field {
                    field: field_id,
                    conjunct: cid,
                }));
            }
        }
        let fields = hir.alloc_field_list(field_ids);
        let decls = hir.alloc_decl_list(decl_ids);
        hir.alloc_struct(HirStruct {
            fields,
            dynamic_fields: IdxRange::empty(),
            patterns: IdxRange::empty(),
            ellipses: IdxRange::empty(),
            lets: IdxRange::empty(),
            aliases: IdxRange::empty(),
            embeddings: IdxRange::empty(),
            comprehensions: IdxRange::empty(),
            attrs: IdxRange::empty(),
            decls,
            closed_hash: false,
            has_ellipsis: false,
            span,
        })
    }
}
