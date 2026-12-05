//! Property tests for IR validation and the IR wire format.
//!
//! The validator is the gate between the compiler and the emitters, so its
//! cycle detection is checked against an independent oracle (Kahn's
//! algorithm) over arbitrary dependency graphs, cyclic ones included.

use cuenv_ci::ir::{IntermediateRepresentation, IrValidator, Task, ValidationError};
use proptest::prelude::*;
use std::collections::{BTreeMap, HashMap, VecDeque};

fn task(id: &str, depends_on: Vec<String>) -> Task {
    let mut task = Task::synthetic_aggregation(id, Vec::new(), BTreeMap::new());
    task.command = vec!["true".to_string()];
    task.depends_on = depends_on;
    task
}

/// An IR over tasks `t0..tN` with arbitrary edges (self loops and cycles
/// allowed). Every edge points at an existing task.
fn graph() -> impl Strategy<Value = Vec<Vec<usize>>> {
    (1usize..12)
        .prop_flat_map(|count| prop::collection::vec(prop::collection::vec(0..count, 0..4), count))
}

fn build(edges: &[Vec<usize>]) -> IntermediateRepresentation {
    let mut ir = IntermediateRepresentation::new("props");
    for (index, deps) in edges.iter().enumerate() {
        let mut deps: Vec<String> = deps.iter().map(|dep| format!("t{dep}")).collect();
        deps.sort();
        deps.dedup();
        ir.tasks.push(task(&format!("t{index}"), deps));
    }
    ir
}

/// Whether the graph has a cycle, by Kahn's algorithm.
fn has_cycle(edges: &[Vec<usize>]) -> bool {
    let mut remaining: Vec<usize> = edges
        .iter()
        .map(|deps| {
            let mut deps = deps.clone();
            deps.sort_unstable();
            deps.dedup();
            deps.len()
        })
        .collect();
    let mut dependents: HashMap<usize, Vec<usize>> = HashMap::new();
    for (task, deps) in edges.iter().enumerate() {
        let mut deps = deps.clone();
        deps.sort_unstable();
        deps.dedup();
        for dep in deps {
            dependents.entry(dep).or_default().push(task);
        }
    }
    let mut ready: VecDeque<usize> = (0..edges.len()).filter(|t| remaining[*t] == 0).collect();
    let mut done = 0;
    while let Some(next) = ready.pop_front() {
        done += 1;
        for dependent in dependents.get(&next).into_iter().flatten() {
            remaining[*dependent] -= 1;
            if remaining[*dependent] == 0 {
                ready.push_back(*dependent);
            }
        }
    }
    done != edges.len()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// The validator reports a cycle exactly when the graph has one.
    #[test]
    fn cycle_detection_matches_oracle(edges in graph()) {
        let ir = build(&edges);
        let reported = IrValidator::new(&ir)
            .validate()
            .err()
            .is_some_and(|errors| {
                errors.iter().any(|error| matches!(error, ValidationError::CyclicDependency(_)))
            });
        prop_assert_eq!(reported, has_cycle(&edges));
    }

    /// A graph whose edges only point backwards always validates.
    #[test]
    fn backward_edges_always_validate(
        seeds in prop::collection::vec(prop::collection::vec(any::<prop::sample::Index>(), 0..4), 1..12),
    ) {
        let edges: Vec<Vec<usize>> = seeds
            .iter()
            .enumerate()
            .map(|(index, picks)| {
                if index == 0 { Vec::new() } else { picks.iter().map(|pick| pick.index(index)).collect() }
            })
            .collect();
        let ir = build(&edges);
        prop_assert!(IrValidator::new(&ir).validate().is_ok());
    }

    /// A dependency on a task that is not in the IR is always reported.
    #[test]
    fn missing_dependency_is_reported(edges in graph(), victim in any::<prop::sample::Index>()) {
        let mut ir = build(&edges);
        let index = victim.index(ir.tasks.len());
        ir.tasks[index].depends_on.push("absent".to_string());
        let errors = IrValidator::new(&ir).validate().err().unwrap_or_default();
        let reported = errors.iter().any(|error| {
            matches!(
                error,
                ValidationError::MissingDependency { dependency, .. } if dependency == "absent"
            )
        });
        prop_assert!(reported, "no MissingDependency in {:?}", errors);
    }

    /// The IR survives a JSON round trip unchanged.
    #[test]
    fn ir_json_roundtrip(edges in graph()) {
        let ir = build(&edges);
        let json = serde_json::to_string(&ir).map_err(|error| TestCaseError::fail(error.to_string()))?;
        let back: IntermediateRepresentation =
            serde_json::from_str(&json).map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_eq!(back, ir);
    }
}
