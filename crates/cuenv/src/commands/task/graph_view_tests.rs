use super::*;

fn view(edges: &[(&str, &str)]) -> GraphView {
    let mut view = GraphView::default();
    for (first, waits) in edges {
        view.nodes.insert((*first).to_string());
        view.nodes.insert((*waits).to_string());
        view.edges
            .insert(((*first).to_string(), (*waits).to_string()));
    }
    view
}

/// ship waits for build and test; both wait for codegen; lint stands alone.
fn project() -> GraphView {
    let mut view = view(&[
        ("codegen", "build"),
        ("codegen", "test"),
        ("build", "ship"),
        ("test", "ship"),
    ]);
    view.nodes.insert("lint".to_string());
    view
}

#[test]
fn the_tree_shows_what_a_task_needs_and_marks_a_task_it_shows_again() {
    assert_eq!(
        project().render(GraphFormat::Tree),
        "\
lint
ship
├── build
│   └── codegen
└── test
    └── codegen (*)
"
    );
}

#[test]
fn a_task_is_marked_whenever_it_is_shown_again() {
    let view = view(&[("a", "top"), ("a", "other"), ("other", "top")]);
    assert_eq!(
        view.render(GraphFormat::Tree),
        "\
top
├── a
└── other
    └── a (*)
"
    );
}

#[test]
fn affected_tasks_are_marked() {
    let view = project().with_marked(["build".to_string(), "not drawn".to_string()]);
    assert_eq!(
        view.render(GraphFormat::Tree),
        "\
lint
ship
├── build [affected]
│   └── codegen
└── test
    └── codegen (*)
"
    );
}

#[test]
fn dot_is_sorted_and_marks_affected_tasks() {
    let view = project().with_marked(["build".to_string()]);
    assert_eq!(
        view.render(GraphFormat::Dot),
        "\
digraph tasks {
  rankdir=LR;
  node [shape=box];
  \"build\" [style=filled, fillcolor=\"#fde68a\"];
  \"codegen\";
  \"lint\";
  \"ship\";
  \"test\";
  \"build\" -> \"ship\";
  \"codegen\" -> \"build\";
  \"codegen\" -> \"test\";
  \"test\" -> \"ship\";
}
"
    );
}

#[test]
fn mermaid_is_sorted_and_marks_affected_tasks() {
    let view = project().with_marked(["build".to_string()]);
    assert_eq!(
        view.render(GraphFormat::Mermaid),
        "\
flowchart LR
  n0[\"build\"]
  n1[\"codegen\"]
  n2[\"lint\"]
  n3[\"ship\"]
  n4[\"test\"]
  n0 --> n3
  n1 --> n0
  n1 --> n4
  n4 --> n3
  classDef affected fill:#fde68a,stroke:#b45309;
  class n0 affected;
"
    );
}

#[test]
fn drawing_twice_gives_the_same_bytes() {
    let one = project();
    let two = project();
    for format in [GraphFormat::Tree, GraphFormat::Dot, GraphFormat::Mermaid] {
        assert_eq!(one.render(format), two.render(format));
    }
}

#[test]
fn a_task_of_another_project_is_drawn_as_project_and_task() {
    let view = view(&[("#api:build", "web")]);
    assert_eq!(
        view.render(GraphFormat::Tree),
        "\
web
└── api:build
"
    );
    assert!(
        view.render(GraphFormat::Dot)
            .contains("\"api:build\" -> \"web\";")
    );
}

#[test]
fn names_are_escaped_in_dot_and_mermaid() {
    let view = view(&[("a\"b", "c")]);
    assert!(
        view.render(GraphFormat::Dot)
            .contains("\"a\\\"b\" -> \"c\";")
    );
    assert!(view.render(GraphFormat::Mermaid).contains("[\"a#quot;b\"]"));
}

#[test]
fn dependents_start_at_the_task_and_go_down_to_what_waits_for_it() {
    let view = project().dependents_of("codegen").unwrap();
    assert_eq!(
        view.render(GraphFormat::Tree),
        "\
codegen
├── build
│   └── ship
└── test
    └── ship (*)
"
    );
    assert!(!view.names().any(|name| name == "lint"));
}

#[test]
fn dependents_of_a_group_start_at_its_members() {
    let view = view(&[
        ("checks.lint", "ship"),
        ("checks.fmt", "ship"),
        ("other", "x"),
    ])
    .dependents_of("checks")
    .unwrap();
    assert_eq!(
        view.render(GraphFormat::Tree),
        "\
checks.fmt
└── ship
checks.lint
└── ship (*)
"
    );
}

#[test]
fn dependents_of_an_unknown_task_is_an_error() {
    let error = project().dependents_of("nope").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("'nope' is not in the task graph")
    );
}

#[test]
fn an_empty_graph_says_so_in_the_tree_and_draws_nothing_else() {
    let empty = GraphView::default();
    assert_eq!(empty.render(GraphFormat::Tree), "(no tasks)\n");
    assert_eq!(empty.render(GraphFormat::Mermaid), "flowchart LR\n");
}
