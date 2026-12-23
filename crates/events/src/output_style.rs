//! How the CLI renderer prints each task's output.
//!
//! A style is a rendering decision. Events are the same under every style, so
//! the JSON renderer, `--events-fd` and `--events-socket` never see one.
//!
//! The command line wins over a task's own `outputStyle`, which wins over
//! [`OutputStyle::Stream`].

use crate::event::Stream;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// How a task's output is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputStyle {
    /// Print each line as the task writes it.
    #[default]
    Stream,
    /// Print the task's output as one block when the task ends.
    Buffer,
    /// Like [`OutputStyle::Buffer`], but print only when the task failed.
    OnFailure,
    /// Print nothing.
    None,
}

impl OutputStyle {
    /// The name this style has in CUE and on the command line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Buffer => "buffer",
            Self::OnFailure => "onFailure",
            Self::None => "none",
        }
    }
}

impl fmt::Display for OutputStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OutputStyle {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "stream" => Ok(Self::Stream),
            "buffer" => Ok(Self::Buffer),
            "onFailure" | "on-failure" => Ok(Self::OnFailure),
            "none" => Ok(Self::None),
            other => Err(format!(
                "unknown output style `{other}`; expected stream, buffer, onFailure or none"
            )),
        }
    }
}

/// The styles of a run: one from the command line that wins over everything,
/// and the `outputStyle` of each task that sets one.
#[derive(Debug)]
pub struct OutputStyles {
    /// Whether styles take effect. Only a command that prints through the CLI
    /// renderer has any: `--json`, the TUI and the event streams show every
    /// task as it is, whatever it asks for.
    enabled: AtomicBool,
    /// Whether anything is set. The renderer asks this for every line of
    /// output, and a run without styles must not pay for a lock.
    active: AtomicBool,
    inner: RwLock<StyleTable>,
}

#[derive(Debug, Default)]
struct StyleTable {
    forced: Option<OutputStyle>,
    tasks: HashMap<String, OutputStyle>,
}

impl Default for OutputStyles {
    fn default() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            active: AtomicBool::new(false),
            inner: RwLock::default(),
        }
    }
}

impl OutputStyles {
    /// An empty set: every task streams.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The set the executors and the CLI renderer share. It ignores styles
    /// until [`OutputStyles::enable`] is called on it.
    #[must_use]
    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<OutputStyles>> = OnceLock::new();
        Arc::clone(GLOBAL.get_or_init(|| {
            Arc::new(Self {
                enabled: AtomicBool::new(false),
                ..Self::new()
            })
        }))
    }

    /// Start taking styles.
    pub fn enable(&self) {
        self.enabled.store(true, Ordering::Release);
    }

    /// Make every task print in this style, whatever the task asks for.
    pub fn force(&self, style: OutputStyle) {
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut table) = self.inner.write() {
            table.forced = Some(style);
            self.active.store(true, Ordering::Release);
        }
    }

    /// Record the style a task asks for. A task that does not ask is not
    /// recorded.
    pub fn set_task(&self, name: &str, style: OutputStyle) {
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut table) = self.inner.write() {
            table.tasks.insert(name.to_string(), style);
            self.active.store(true, Ordering::Release);
        }
    }

    /// How the task of this name prints.
    #[must_use]
    pub fn style_for(&self, name: &str) -> OutputStyle {
        if !self.active.load(Ordering::Acquire) {
            return OutputStyle::Stream;
        }
        let Ok(table) = self.inner.read() else {
            return OutputStyle::Stream;
        };
        table
            .forced
            .or_else(|| table.tasks.get(name).copied())
            .unwrap_or_default()
    }
}

/// Start taking task output styles. The command line calls this when it
/// prints through the CLI renderer; without it every task streams.
pub fn enable_output_styles() {
    OutputStyles::global().enable();
}

/// Make every task print in this style, whatever the task asks for
/// (`--output-style`).
pub fn force_output_style(style: OutputStyle) {
    OutputStyles::global().force(style);
}

/// Record the style a task asks for (its `outputStyle`).
pub fn set_task_output_style(name: &str, style: OutputStyle) {
    OutputStyles::global().set_task(name, style);
}

/// The most output one task's block keeps. A task that writes more keeps its
/// last lines and says how many it left out: what failed is at the end.
const MAX_BUFFERED_BYTES: usize = 16 * 1024 * 1024;

/// How a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    /// The task succeeded.
    Passed,
    /// The task failed.
    Failed,
}

/// One line a task wrote, and the stream it went to.
#[derive(Debug, Clone, Copy)]
pub struct OutputLine<'line> {
    /// The stream the task wrote it to.
    pub stream: Stream,
    /// The line, without its newline.
    pub content: &'line str,
}

/// One task's held output.
#[derive(Debug, Default)]
struct HeldOutput {
    style: OutputStyle,
    lines: VecDeque<(Stream, String)>,
    bytes: usize,
    omitted: usize,
}

impl HeldOutput {
    fn push(&mut self, stream: Stream, content: &str) {
        self.bytes += content.len();
        self.lines.push_back((stream, content.to_string()));
        while self.bytes > MAX_BUFFERED_BYTES && self.lines.len() > 1 {
            if let Some((_, dropped)) = self.lines.pop_front() {
                self.bytes -= dropped.len();
                self.omitted += 1;
            }
        }
    }
}

/// A task's output, ready to print as one block.
#[derive(Debug, PartialEq, Eq)]
pub struct OutputBlock {
    /// The task.
    pub name: String,
    /// How many earlier lines were left out, because the task wrote more than
    /// is kept.
    pub omitted: usize,
    /// The lines and the stream each went to.
    pub lines: Vec<(Stream, String)>,
}

/// The output of tasks that print when they end.
#[derive(Debug, Default)]
pub struct OutputBuffers {
    held: HashMap<String, HeldOutput>,
}

impl OutputBuffers {
    /// Hold a line of a task's output. A task that streams, or prints
    /// nothing, holds nothing; the caller prints the line itself.
    ///
    /// Returns whether the line was taken.
    pub fn hold(&mut self, name: &str, style: OutputStyle, line: OutputLine<'_>) -> bool {
        match style {
            OutputStyle::Stream => false,
            OutputStyle::None => true,
            OutputStyle::Buffer | OutputStyle::OnFailure => {
                let held = self.held.entry(name.to_string()).or_default();
                held.style = style;
                held.push(line.stream, line.content);
                true
            }
        }
    }

    /// The task ended: its block, when its style prints one.
    pub fn complete(&mut self, name: &str, outcome: TaskOutcome) -> Option<OutputBlock> {
        let held = self.held.remove(name)?;
        if held.style == OutputStyle::OnFailure && outcome == TaskOutcome::Passed {
            return None;
        }
        Some(Self::block(name, held))
    }

    /// The run is over. Every block that was never printed, whatever the
    /// style asked: a task that did not end did not say it passed, and a
    /// failing run must not lose its own error output.
    pub fn drain(&mut self) -> Vec<OutputBlock> {
        let mut names: Vec<String> = self.held.keys().cloned().collect();
        names.sort();
        names
            .into_iter()
            .filter_map(|name| {
                let held = self.held.remove(&name)?;
                Some(Self::block(&name, held))
            })
            .collect()
    }

    fn block(name: &str, held: HeldOutput) -> OutputBlock {
        OutputBlock {
            name: name.to_string(),
            omitted: held.omitted,
            lines: held.lines.into_iter().collect(),
        }
    }
}

#[cfg(test)]
#[path = "output_style_tests.rs"]
mod tests;
