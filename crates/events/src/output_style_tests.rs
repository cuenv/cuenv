use super::*;

fn line(content: &str) -> OutputLine<'_> {
    OutputLine {
        stream: Stream::Stdout,
        content,
    }
}

fn held(buffers: &mut OutputBuffers, (name, style): (&str, OutputStyle), lines: &[&str]) {
    for content in lines {
        assert!(buffers.hold(name, style, line(content)));
    }
}

#[test]
fn parses_the_names_cue_uses() {
    assert_eq!("stream".parse(), Ok(OutputStyle::Stream));
    assert_eq!("buffer".parse(), Ok(OutputStyle::Buffer));
    assert_eq!("onFailure".parse(), Ok(OutputStyle::OnFailure));
    assert_eq!("on-failure".parse(), Ok(OutputStyle::OnFailure));
    assert_eq!("none".parse(), Ok(OutputStyle::None));
    assert!("loud".parse::<OutputStyle>().is_err());
    for style in [
        OutputStyle::Stream,
        OutputStyle::Buffer,
        OutputStyle::OnFailure,
        OutputStyle::None,
    ] {
        assert_eq!(style.to_string().parse(), Ok(style));
    }
}

#[test]
fn a_task_without_a_style_streams() {
    let styles = OutputStyles::new();
    assert_eq!(styles.style_for("lint"), OutputStyle::Stream);
}

#[test]
fn the_flag_beats_the_task_field() {
    let styles = OutputStyles::new();
    styles.set_task("lint", OutputStyle::OnFailure);
    styles.set_task("test", OutputStyle::Buffer);
    assert_eq!(styles.style_for("lint"), OutputStyle::OnFailure);
    assert_eq!(styles.style_for("build"), OutputStyle::Stream);

    styles.force(OutputStyle::Stream);
    assert_eq!(styles.style_for("lint"), OutputStyle::Stream);
    assert_eq!(styles.style_for("test"), OutputStyle::Stream);

    styles.force(OutputStyle::None);
    assert_eq!(styles.style_for("build"), OutputStyle::None);
}

#[test]
fn a_streaming_task_holds_nothing() {
    let mut buffers = OutputBuffers::default();
    assert!(!buffers.hold("a", OutputStyle::Stream, line("x")));
    assert!(buffers.complete("a", TaskOutcome::Passed).is_none());
    assert_eq!(buffers.drain().len(), 0);
}

#[test]
fn buffer_prints_one_block_whatever_the_outcome() {
    for outcome in [TaskOutcome::Passed, TaskOutcome::Failed] {
        let mut buffers = OutputBuffers::default();
        held(&mut buffers, ("a", OutputStyle::Buffer), &["one", "two"]);
        let block = buffers.complete("a", outcome).expect("a block");
        assert_eq!(block.name, "a");
        assert_eq!(block.omitted, 0);
        assert_eq!(
            block.lines,
            vec![
                (Stream::Stdout, "one".to_string()),
                (Stream::Stdout, "two".to_string())
            ]
        );
        assert!(buffers.complete("a", outcome).is_none());
    }
}

#[test]
fn on_failure_prints_only_when_the_task_failed() {
    let mut buffers = OutputBuffers::default();
    held(&mut buffers, ("pass", OutputStyle::OnFailure), &["quiet"]);
    held(&mut buffers, ("fail", OutputStyle::OnFailure), &["boom"]);
    assert!(buffers.complete("pass", TaskOutcome::Passed).is_none());
    let block = buffers
        .complete("fail", TaskOutcome::Failed)
        .expect("a block");
    assert_eq!(block.lines, vec![(Stream::Stdout, "boom".to_string())]);
    assert_eq!(buffers.drain().len(), 0);
}

#[test]
fn none_takes_the_line_and_keeps_nothing() {
    let mut buffers = OutputBuffers::default();
    assert!(buffers.hold(
        "a",
        OutputStyle::None,
        OutputLine {
            stream: Stream::Stderr,
            content: "hidden",
        }
    ));
    assert!(buffers.complete("a", TaskOutcome::Failed).is_none());
    assert_eq!(buffers.drain().len(), 0);
}

#[test]
fn a_run_that_ends_early_loses_no_buffered_output() {
    let mut buffers = OutputBuffers::default();
    held(
        &mut buffers,
        ("b", OutputStyle::OnFailure),
        &["unfinished b"],
    );
    held(&mut buffers, ("a", OutputStyle::Buffer), &["unfinished a"]);
    let blocks = buffers.drain();
    let names: Vec<_> = blocks.iter().map(|block| block.name.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(buffers.drain().len(), 0);
}

#[test]
fn streams_are_kept_per_line() {
    let mut buffers = OutputBuffers::default();
    buffers.hold("a", OutputStyle::Buffer, line("out"));
    buffers.hold(
        "a",
        OutputStyle::Buffer,
        OutputLine {
            stream: Stream::Stderr,
            content: "err",
        },
    );
    let block = buffers.complete("a", TaskOutcome::Passed).expect("a block");
    assert_eq!(block.lines[1], (Stream::Stderr, "err".to_string()));
}

#[test]
fn a_task_that_writes_too_much_keeps_its_last_lines() {
    let mut buffers = OutputBuffers::default();
    let text = "x".repeat(1024 * 1024);
    for _ in 0..20 {
        buffers.hold(
            "a",
            OutputStyle::Buffer,
            OutputLine {
                stream: Stream::Stdout,
                content: &text,
            },
        );
    }
    buffers.hold(
        "a",
        OutputStyle::Buffer,
        OutputLine {
            stream: Stream::Stderr,
            content: "the error",
        },
    );
    let block = buffers.complete("a", TaskOutcome::Failed).expect("a block");
    assert!(block.omitted > 0);
    assert_eq!(
        block.lines.last(),
        Some(&(Stream::Stderr, "the error".to_string()))
    );
    assert_eq!(block.omitted + block.lines.len(), 21);
}

#[test]
fn a_set_that_is_not_enabled_ignores_styles() {
    let styles = OutputStyles {
        enabled: AtomicBool::new(false),
        ..OutputStyles::new()
    };
    styles.set_task("lint", OutputStyle::None);
    styles.force(OutputStyle::None);
    assert_eq!(styles.style_for("lint"), OutputStyle::Stream);

    styles.enable();
    styles.set_task("lint", OutputStyle::None);
    assert_eq!(styles.style_for("lint"), OutputStyle::None);
}
