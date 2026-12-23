//! Cleanup tasks in the walker: when they run, and what an interrupt does.

use super::{
    Walk, WalkCallbacks, WalkOutcome, WalkPolicy, WalkSummary, passthrough_prepare, walk_with_stop,
};
use crate::interrupt::Stop;
use cuenv_core::tasks::{Task, TaskDependency};
use cuenv_task_graph::{GraphNode, TaskGraph};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
struct Outcome {
    success: bool,
}

impl WalkOutcome for Outcome {
    fn is_success(&self) -> bool {
        self.success
    }
}

/// What a fake task does when it runs.
#[derive(Clone, Copy)]
enum Behaviour {
    Passes,
    Fails,
    /// Runs for this long, then passes.
    Takes(Duration),
}

type Log = Arc<Mutex<Vec<String>>>;

fn task(depends_on: &[&str], cleanup: &[&str]) -> Task {
    Task {
        depends_on: depends_on
            .iter()
            .map(|name| TaskDependency::from_name(*name))
            .collect(),
        cleanup: cleanup
            .iter()
            .map(|name| TaskDependency::from_name(*name))
            .collect(),
        ..Task::default()
    }
}

fn graph(tasks: &[(&str, Task)]) -> TaskGraph<Task> {
    let mut graph = TaskGraph::new();
    for (name, task) in tasks {
        graph.add_task(name, task.clone()).unwrap();
    }
    graph.add_dependency_edges().unwrap();
    graph
}

struct Walked {
    log: Vec<String>,
    summary: Result<WalkSummary<Outcome>, cuenv_core::Error>,
}

impl Walked {
    fn summary(&self) -> &WalkSummary<Outcome> {
        self.summary.as_ref().expect("the walk returns a summary")
    }

    fn ran(&self, name: &str) -> bool {
        self.log.iter().any(|entry| entry == &format!("end {name}"))
    }

    fn position(&self, entry: &str) -> usize {
        self.log
            .iter()
            .position(|logged| logged == entry)
            .unwrap_or_else(|| panic!("{entry} is not in {:?}", self.log))
    }
}

async fn walk(
    graph: &TaskGraph<Task>,
    policy: WalkPolicy,
    behaviours: &[(&str, Behaviour)],
) -> Walked {
    run(Walk { graph, stop: None }, policy, behaviours).await
}

async fn run(walk: Walk<'_, Task>, policy: WalkPolicy, behaviours: &[(&str, Behaviour)]) -> Walked {
    let log: Log = Arc::default();
    let behaviours: Arc<HashMap<String, Behaviour>> = Arc::new(
        behaviours
            .iter()
            .map(|(name, behaviour)| ((*name).to_string(), *behaviour))
            .collect(),
    );
    let summary = walk_with_stop(
        walk,
        policy,
        WalkCallbacks {
            prepare_node: passthrough_prepare::<_, Outcome, cuenv_core::Error>,
            run_node: {
                let log = Arc::clone(&log);
                move |node: GraphNode<Task>| {
                    let log = Arc::clone(&log);
                    let behaviours = Arc::clone(&behaviours);
                    async move {
                        let behaviour = behaviours
                            .get(&node.name)
                            .copied()
                            .unwrap_or(Behaviour::Passes);
                        log.lock().unwrap().push(format!("start {}", node.name));
                        if let Behaviour::Takes(time) = behaviour {
                            tokio::time::sleep(time).await;
                        }
                        log.lock().unwrap().push(format!("end {}", node.name));
                        Ok::<_, cuenv_core::Error>(Outcome {
                            success: !matches!(behaviour, Behaviour::Fails),
                        })
                    }
                }
            },
            from_join_error: |error: tokio::task::JoinError| {
                cuenv_core::Error::execution(error.to_string())
            },
        },
    )
    .await;
    let log = log.lock().unwrap().clone();
    Walked { log, summary }
}

fn fail_fast() -> WalkPolicy {
    WalkPolicy::fail_fast()
}

fn continue_on_error() -> WalkPolicy {
    WalkPolicy {
        max_parallel: 0,
        continue_on_error: true,
    }
}

#[tokio::test]
async fn a_cleanup_runs_after_the_task_that_names_it_passes() {
    let graph = graph(&[
        ("up", task(&[], &[])),
        ("test", task(&["up"], &["down"])),
        ("down", task(&[], &[])),
    ]);

    let walked = walk(&graph, fail_fast(), &[]).await;

    assert_eq!(
        walked.log,
        [
            "start up",
            "end up",
            "start test",
            "end test",
            "start down",
            "end down"
        ]
    );
    assert_eq!(walked.summary().failed, 0);
}

#[tokio::test]
async fn a_cleanup_runs_after_the_task_that_names_it_fails_under_fail_fast() {
    let graph = graph(&[
        ("up", task(&[], &[])),
        ("test", task(&["up"], &["down"])),
        ("down", task(&[], &[])),
        ("after", task(&["test"], &[])),
    ]);

    let walked = walk(&graph, fail_fast(), &[("test", Behaviour::Fails)]).await;

    assert!(walked.ran("down"), "{:?}", walked.log);
    assert!(!walked.ran("after"));
    assert!(walked.position("end test") < walked.position("start down"));
    // The failure that came first is the first one reported.
    let outcomes = &walked.summary().outcomes;
    assert_eq!(outcomes.first().map(|(name, _)| name.as_str()), Some("up"));
    assert_eq!(walked.summary().failed, 1);
}

#[tokio::test]
async fn a_task_skipped_for_a_failed_sibling_dependency_still_tears_down_what_ran() {
    // `test` needs `up` and `broken`; `broken` fails, so `test` is skipped,
    // but `up` ran and its cleanup is due.
    let graph = graph(&[
        ("up", task(&[], &[])),
        ("broken", task(&[], &[])),
        ("test", task(&["up", "broken"], &["down"])),
        ("down", task(&[], &[])),
    ]);

    for policy in [fail_fast(), continue_on_error()] {
        let walked = walk(&graph, policy, &[("broken", Behaviour::Fails)]).await;

        assert!(!walked.ran("test"), "{:?}", walked.log);
        assert!(walked.ran("down"), "{:?}", walked.log);
    }
}

#[tokio::test]
async fn a_cleanup_runs_exactly_when_something_it_follows_started() {
    // With one task at a time and fail-fast, whichever of `bad` and `mid`
    // comes first decides: if `bad` does, it fails before `mid` is reached
    // and nothing that `test` follows ever started.
    let graph = graph(&[
        ("bad", task(&[], &[])),
        ("mid", task(&[], &[])),
        ("test", task(&["mid"], &["down"])),
        ("down", task(&[], &[])),
    ]);
    let policy = WalkPolicy {
        max_parallel: 1,
        continue_on_error: false,
    };

    let walked = walk(&graph, policy, &[("bad", Behaviour::Fails)]).await;

    assert!(walked.ran("bad"));
    assert!(!walked.ran("test"));
    assert_eq!(walked.ran("down"), walked.ran("mid"), "{:?}", walked.log);
}

#[tokio::test]
async fn a_shared_cleanup_runs_once_after_the_last_task_that_names_it() {
    let graph = graph(&[
        ("first", task(&[], &["down"])),
        ("second", task(&["first"], &["down"])),
        ("down", task(&[], &[])),
    ]);

    let walked = walk(&graph, fail_fast(), &[]).await;

    let downs = walked
        .log
        .iter()
        .filter(|entry| *entry == "start down")
        .count();
    assert_eq!(downs, 1, "{:?}", walked.log);
    assert!(walked.position("end second") < walked.position("start down"));
}

#[tokio::test]
async fn tasks_that_depend_on_a_user_start_after_its_cleanup() {
    let graph = graph(&[
        ("user", task(&[], &["down"])),
        ("later", task(&["user"], &[])),
        ("down", task(&[], &[])),
    ]);

    let walked = walk(&graph, fail_fast(), &[]).await;

    assert!(
        walked.position("end down") < walked.position("start later"),
        "{:?}",
        walked.log
    );
}

#[tokio::test]
async fn a_failing_cleanup_fails_the_run_without_hiding_the_first_failure_or_tainting() {
    let graph = graph(&[
        ("user", task(&[], &["down"])),
        ("later", task(&["user"], &[])),
        ("down", task(&[], &[])),
    ]);

    let walked = walk(&graph, continue_on_error(), &[("down", Behaviour::Fails)]).await;

    let summary = walked.summary();
    assert_eq!(summary.failed, 1);
    // The cleanup failed, and the task after it still ran.
    assert!(walked.ran("later"), "{:?}", walked.log);
    assert!(
        summary
            .outcomes
            .iter()
            .any(|(name, outcome)| name == "down" && !outcome.success)
    );
}

#[tokio::test]
async fn a_hard_error_still_runs_the_due_cleanups_and_is_returned() {
    let graph = graph(&[("user", task(&[], &["down"])), ("down", task(&[], &[]))]);
    let log: Log = Arc::default();

    let result = walk_with_stop(
        Walk {
            graph: &graph,
            stop: None,
        },
        fail_fast(),
        WalkCallbacks {
            prepare_node: passthrough_prepare::<_, Outcome, cuenv_core::Error>,
            run_node: {
                let log = Arc::clone(&log);
                move |node: GraphNode<Task>| {
                    let log = Arc::clone(&log);
                    async move {
                        log.lock().unwrap().push(node.name.clone());
                        if node.name == "user" {
                            Err(cuenv_core::Error::execution("could not start"))
                        } else {
                            Ok(Outcome { success: true })
                        }
                    }
                }
            },
            from_join_error: |error: tokio::task::JoinError| {
                cuenv_core::Error::execution(error.to_string())
            },
        },
    )
    .await;

    assert!(result.is_err());
    assert_eq!(*log.lock().unwrap(), ["user", "down"]);
}

#[tokio::test]
async fn the_first_interrupt_stops_the_tasks_and_runs_the_cleanup() {
    let graph = graph(&[
        ("long", task(&[], &["down"])),
        ("never", task(&["long"], &[])),
        ("down", task(&[], &[])),
    ]);
    let stop = Stop::detached();
    let stopper = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        stop.request();
    };

    let behaviours = [("long", Behaviour::Takes(Duration::from_secs(60)))];
    let (walked, ()) = tokio::join!(
        run(
            Walk {
                graph: &graph,
                stop: Some(&stop)
            },
            fail_fast(),
            &behaviours
        ),
        stopper
    );

    assert!(walked.summary().interrupted);
    assert!(
        !walked.ran("long"),
        "the long task was stopped: {:?}",
        walked.log
    );
    assert!(!walked.ran("never"));
    assert!(walked.ran("down"), "{:?}", walked.log);
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_cuts_a_slow_cleanup_short_after_five_seconds() {
    let graph = graph(&[("user", task(&[], &["down"])), ("down", task(&[], &[]))]);
    let stop = Stop::detached();
    stop.request();

    let walked = run(
        Walk {
            graph: &graph,
            stop: Some(&stop),
        },
        fail_fast(),
        &[("down", Behaviour::Takes(Duration::from_secs(600)))],
    )
    .await;

    let summary = walked.summary();
    assert!(summary.interrupted);
    assert_eq!(summary.cut_short, ["down"]);
    assert!(!walked.ran("down"));
}

#[tokio::test]
async fn a_walk_without_cleanups_is_unchanged() {
    let graph = graph(&[("a", task(&[], &[])), ("b", task(&["a"], &[]))]);

    let walked = walk(&graph, fail_fast(), &[]).await;

    assert_eq!(walked.log, ["start a", "end a", "start b", "end b"]);
    assert!(!walked.summary().interrupted);
}
