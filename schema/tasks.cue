package schema

// =============================================================================
// Task API v2 - Explicit Types
// =============================================================================
//
// Users annotate tasks with their type to unlock specific semantics:
//   - #Task: Single command or script
//   - #TaskGroup: Parallel execution (all children run concurrently)
//   - #TaskSequence: Sequential execution (steps run in order)
//
// Example:
//   tasks: {
//       build: #Task & { command: "cargo build" }
//       check: #TaskGroup & {
//           type: "group"
//           lint: #Task & { command: "cargo clippy" }
//           test: #Task & { command: "cargo test" }
//       }
//       deploy: #TaskSequence & [
//           #Task & { command: "build" },
//           #Task & { command: "push" },
//       ]
//   }

// Union of all task types - explicit typing required
#TaskNode: #Task | #TaskGroup | #TaskSequence

// =============================================================================
// Task Output References
// =============================================================================
//
// Tasks produce stdout, stderr, and exitCode fields that evaluate to
// #TaskOutputRef structs. These can be referenced by other tasks:
//
//   tasks: {
//       tmpdir: { command: "mktemp", args: ["-d"] }
//       work: {
//           command: "ls"
//           env: TEMP_DIR: tasks.tmpdir.stdout
//       }
//   }
//
// Field names use no underscore prefix so they appear in JSON output.
// The Rust executor resolves these at runtime after upstream tasks complete.

#TaskOutputRef: {
	cuenvOutputRef: true
	cuenvProject:   string
	cuenvTask:      string
	cuenvOutput:    "stdout" | "stderr" | "exitCode"
}

// =============================================================================
// Changed Files
// =============================================================================

// A task argument that becomes the files a run changed, one argument per file,
// so a formatter or linter touches three files instead of three thousand.
//
//   tasks: lint: #Task & {
//       command: "eslint"
//       inputs:  ["src/**/*.ts"]
//       args:    ["--max-warnings=0", #ChangedFiles & {filter: ["src/**/*.ts"]}]
//   }
//
// `cuenv task lint --affected --from origin/main` runs
// `eslint --max-warnings=0 src/a.ts src/b.ts`, and `cuenv ci` runs the same
// argument list for the files that run changed. Without `--affected`, or when a
// run has no base to compare with, the argument is every file the filter
// matches among the task's inputs, so one definition works with and without
// the flag.
//
// The files are those among the task's own path `inputs` that changed and
// match `filter` (patterns relative to the task's project; none means every
// input), as paths relative to the task's working directory, sorted. A
// deleted file is not an input, so it is not listed. When nothing qualifies,
// the task is skipped rather than run with no files, which most tools take to
// mean "everything".
//
// The list is part of the task's arguments and so of its cache key: a cache
// hit needs the same list. Use it for tools that judge one file at a time. A
// type-checker or test runner given only the changed files can pass while a
// file that imports them is broken.
#ChangedFiles: {
	cuenvChangedFiles: true
	filter?: [...string]
}

// =============================================================================
// Script Shell Configuration
// =============================================================================

// Interpreter for script-based tasks
#ScriptShell: "bash" | "sh" | "zsh" | "fish" | "nu" | "powershell" | "pwsh" | "python" | "node" | "ruby" | "perl"

// Shell options (for bash-like shells)
#ShellOptions: {
	errexit?:  bool | *true  // -e: exit on error
	nounset?:  bool | *true  // -u: error on undefined vars
	pipefail?: bool | *true  // -o pipefail: fail on pipe errors (bash/zsh only)
	xtrace?:   bool | *false // -x: debug/trace mode
}

// =============================================================================
// Task Cache Policy
// =============================================================================

#TaskCacheMode: "never" | "read" | "write" | "read-write"

// How `cuenv task` and `cuenv ci` print a task's output. It changes what the
// terminal shows, never what the task does: events, cache and exit status are
// the same under every style.
//
//   "stream"    — each line as the task writes it (the default).
//   "buffer"    — the output together, under a `> [task] output` line, when
//                 the task ends, so parallel tasks do not interleave.
//   "onFailure" — as "buffer", but only when the task failed.
//   "none"      — nothing.
//
// `--output-style` on the command line wins over this field. Buffering cannot
// work for a task that needs the terminal (a prompt, a progress bar): select
// "stream" for it on the command line. Output held when the run ends early is
// still printed, except under "none".
#OutputStyle: "stream" | "buffer" | "onFailure" | "none"

#TaskCachePolicy: {
	// Cache mode (default: never)
	mode?: #TaskCacheMode | *"never"
	// Maximum age for cache reads, e.g. "30m", "1h", "infinite"
	maxAge?: string
}

// =============================================================================
// Task Locks
// =============================================================================

// A lock a task holds while it runs. Tasks that name the same lock never run
// at the same time, in one `cuenv task` run or in two terminals, an editor
// and a git hook.
//
//   tasks: migrate: #Task & {command: "migrate", lock: {name: "dev-db"}}
//   tasks: seed:    #Task & {command: "seed",    lock: {name: "dev-db"}}
//
// The lock is taken after the task's result cache misses and released once its
// outputs are recorded; a cache hit never waits. The task that waited looks
// the cache up again after it gets the lock, because the holder may have just
// produced the result it needs. The lock is an operating-system file lock
// under `.cuenv/locks/` at the module root, so it follows the workspace and
// not the cache directory, and the kernel releases it when the holder dies.
//
// Limits: the lock names the task cuenv started, not what that task left
// running. If cuenv is killed with SIGKILL the task's own process is stopped
// with it, but a daemon or container it started can outlive both and keep
// using the resource after the lock is gone. Network file systems that do not
// honour `flock` (some NFS setups) cannot enforce it.
#TaskLock: {
	// Name that tasks share.
	name: string & !=""
	// How long this task waits for the lock before it fails, e.g. "30s". It
	// is the waiting task's own limit: tasks that share a lock may set
	// different ones. Without it the task waits for as long as the holder runs.
	timeout?: string
}

// =============================================================================
// Hermeticity
// =============================================================================

// Object form of a task's `hermetic` field. Setting it always means
// hermeticity is on; there would be nothing to configure otherwise.
#HermeticPassthrough: string & !~"(?i)^HOME$"

#Hermetic: {
	// Host environment variable names the action is allowed to depend on.
	//
	// Their host values are folded into the cache key. HOME is deliberately
	// excluded: use hermetic: false when a host task must use the caller's home.
	// Hermetic tasks default to HOME=/home/builder, USER=builder, and
	// LOGNAME=builder. The host executor uses a Cuenv-managed writable HOME
	// if the fixed path is unavailable, and keys the action on the selected path.
	// Host values of names not listed here never enter the key: cuenv will not
	// silently key a result on the machine it was computed on. Omit the field
	// when a task's result does not depend on the host environment, which is
	// the portable case and the one a shared cache can serve.
	passthrough?: [...#HermeticPassthrough]

	// Filesystem isolation tier. Defaults to "dir".
	//
	//   "dir"    — the task runs in a per-action directory populated from its
	//              declared `inputs`, and only declared `outputs` are projected
	//              back. This isolates relative workspace reads and writes, but
	//              is not an OS security boundary: absolute host paths remain
	//              reachable. A symlinked input is followed and staged as a
	//              regular file, unless it stays inside the workspace and what
	//              it points at is also an input: then it stays a link, so an
	//              installed `node_modules` keeps its layout. Output symlinks
	//              are rejected.
	//   "auto"   — uses OS-level strict confinement when the host supports it,
	//              otherwise degrades to "dir" and keys the action under the
	//              tier actually enforced.
	//   "strict" — requires OS-level confinement (Linux unprivileged namespaces
	//              with explicit read-only runtime roots and optional network
	//              isolation; macOS Seatbelt prototype). Fails closed if the
	//              host cannot enforce strict confinement, even when caching
	//              is disabled.
	//   "none"   — the task runs in the project directory and can read and
	//              write anything on the machine. Incomplete `inputs` produce
	//              stale cache hits, so entries recorded here are only ever as
	//              trustworthy as the declaration.
	//
	// Directory isolation is the default. Reach for "none" when a task must
	// touch the live checkout, or "strict" / "auto" for OS-level confinement.
	sandbox?: #Sandbox

	// Whether the task is allowed network access under strict OS confinement.
	// Defaults to false (network disabled when strict confinement is enforced).
	// Has no effect under "dir" or "none", which cannot enforce network
	// isolation; cuenv only records network isolation in the cache key when
	// it is actually enforced.
	network?: bool | *false
}

// Workspace filesystem and OS-level isolation tiers.
#Sandbox: "dir" | "auto" | "strict" | "none"

// Working directory base for object-shaped task dir values.
#TaskDirBase: "definition" | "caller" | "module"

// Working directory override. Resolves relative to the executable task
// definition, the importing/re-exporting caller, or the module.
#TaskDir: {
	from: #TaskDirBase | *"definition"
	path: string | *"."
}

// =============================================================================
// Scripts
// =============================================================================

// An interpreter cuenv runs a script with, including a versioned Python such
// as "python3.12" from a shebang.
#ScriptInterpreter: "bash" | "sh" | "fish" | "nu" | "python" | "python3" | "bun" | =~"^python3\\.[0-9]+$"

// A directory whose script files become `scripts` of the project, declared
// in `scriptDirs` under its path (relative to `from`):
// `scriptDirs: "tools": {from: "module"}`. Only files
// directly inside it are read, never in subdirectories; dotfiles, excluded
// names and links that leave the project are skipped. A file's interpreter is
// its shebang, else an extension only one interpreter uses (.bash, .fish,
// .nu, .py); a `.sh`, JavaScript or TypeScript file needs a shebang or an
// `interpreter` on its entry in `scripts`. Its name is `prefix` + the file
// name without its extension, or its entry in `rename`. cuenv writes the
// entries to `scripts.gen.cue` beside the project, on any command.
#ScriptDirectory: {
	// What the key of the entry is relative to: the project (the default) or
	// the module root, like `dir` of a task. `from: "module"` reaches a directory outside
	// the project, such as the repository's `tools`.
	from?: "project" | "module"
	// Prepended to each file name to name its script.
	prefix?: string & =~"^[A-Za-z0-9_-]*$"
	// File-name globs that never become scripts, such as "*.lib.sh".
	exclude?: [...string]
	// Script names by file name, for files whose names would clash:
	// {"make.ts": "makeTs"}.
	rename?: [string]: string & =~"^[A-Za-z0-9_-]+$"
	// Scripts run in the workspace and are never cached unless the directory
	// opts into hermetic execution, with the inputs, outputs and cache policy
	// that needs. A script's own entry overrides these.
	hermetic?: bool | #Hermetic
	inputs?: [...#Input]
	outputs?: [...string]
	cache?: #TaskCachePolicy
	// Where each script runs and its environment. A script's own entry
	// overrides these (`env` merges by name).
	dir?: #TaskDir
	env?: [string]: #EnvironmentVariable
}

// A script of the project: a file found in `scriptDirs`, written to
// `scripts.gen.cue` by cuenv, plus what the project adds by name:
// `scripts: release: dependsOn: [tasks.build]`. It runs as a task of the same
// name, from the project directory, with the command line's arguments after
// the script path. Tasks and pipelines depend on it as `scripts.release`.
#ProjectScript: {
	_cuenvSelf:    string | *""
	_cuenvProject: string | *""
	_name:         _cuenvSelf
	// What this script runs as. Reserved.
	cuenvRef: {kind: "task", project: _cuenvProject, name: _cuenvSelf}

	// The script, relative to the project. The only field cuenv writes.
	file!: string
	// Read by cuenv from the shebang or extension when the project loads; set
	// it for a file without either.
	interpreter?: #ScriptInterpreter
	// Older generated files named a shebang program cuenv cannot run here.
	unsupported?: string

	description?: string
	// How the terminal prints this script's output. See #OutputStyle.
	outputStyle?: #OutputStyle
	// Arguments cuenv checks before passing them to the script, positional
	// ones in order and named ones as `--name value`. Without params every
	// argument is passed as given.
	params?: #TaskParams
	dependsOn?: [...(#TaskNode | #ContainerImage | #ProjectScript)]
	hermetic?: bool | #Hermetic
	inputs?: [...#Input]
	outputs?: [...string]
	cache?: #TaskCachePolicy
	labels?: [...string]
	// Where the script runs, from the project directory by default.
	dir?: #TaskDir
	env?: [string]: #EnvironmentVariable
}

// =============================================================================
// Single Executable Task
// =============================================================================

// Hidden helper fields used to derive fully-qualified task names from label aliases.
// Named tasks and group children get these from schema templates; sequence items
// are named by cuengine after evaluation because CUE does not yet support aliases on list
// elements.
#Task: {
	// GitHub token requirements for the job executing this task.
	ci?:           #TaskCI
	_cuenvPrefix:  string | *""
	_cuenvSelf:    string | *""
	_cuenvProject: string | *""
	// What this task is and which project it belongs to. Reserved.
	cuenvRef: {kind: "task", project: _cuenvProject, name: _name}

	// Executable tasks use command/script; task groups use type: "group".
	type?: _|_

	// Fully-qualified task name used by runtime output references.
	// For named tasks and group children this is derived in schema via label aliases.
	// cuengine fills sequence item names (pipeline[0], etc.) before JSON serialization.
	// The default empty string preserves evaluation when no name has been injected yet.
	_name: string | *(_cuenvPrefix + _cuenvSelf)

	// Runtime output references - resolve to #TaskOutputRef structs.
	// Other tasks can reference these (e.g., tasks.tmpdir.stdout) to pass
	// runtime outputs between tasks. Resolved by Rust executor, not CUE.
	stdout: #TaskOutputRef & {cuenvProject: _cuenvProject, cuenvTask: _name, cuenvOutput: "stdout"}
	stderr: #TaskOutputRef & {cuenvProject: _cuenvProject, cuenvTask: _name, cuenvOutput: "stderr"}
	exitCode: #TaskOutputRef & {cuenvProject: _cuenvProject, cuenvTask: _name, cuenvOutput: "exitCode"}

	// Every file this task declares in `outputs`, as an input of another
	// task: `inputs: [content.tasks.build.outputFiles]`. Reading them also
	// makes the reader depend on this task. Reserved.
	outputFiles: #TaskOutputFilesRef & {cuenvProject: _cuenvProject, cuenvTask: _name}

	// Command-based execution
	command?: string
	args?: [...(string | #TaskOutputRef | #ChangedFiles)]

	// Script-based execution (mutually exclusive with command)
	script?:       string
	scriptShell?:  #ScriptShell | *"bash"
	shellOptions?: #ShellOptions

	// An executable task has exactly one execution mode.
	// An executable task runs a command or a script, not both. This is a
	// value check, not a disjunction and not a comprehension: a comprehension
	// in a task (`if`, `for`) would leave a disjunction unresolved so plain
	// `cue export` reports an incomplete value, and any `if` in this struct
	// makes a reference to the task (`dependsOn: [tasks.build]`) lose the
	// task's name. A task with neither is refused when cuenv loads it.
	_hasCommand: command != _|_
	_hasScript:  script != _|_
	_mode:       [_hasCommand, _hasScript] & ([true, false] | [false, true] | [false, false])

	// Environment variables
	// Host HOME is never passed through by a task env marker. A non-hermetic
	// host task inherits the caller's environment without declaring a marker.
	env?: {
		[string]: #EnvironmentVariable | #TaskOutputRef
		HOME?:    (string & !~"(?i)^cuenv:passthrough:HOME$") | int | bool | #Secret | #InterpolatedEnv | #Scoped | #TaskOutputRef
	}

	// Working directory override. Defaults to the task definition directory.
	dir: #TaskDir

	// Hermeticity settings.
	//
	// When true (default), the task opts into hermetic execution: it is
	// eligible for the action cache, and its cache key records only what it
	// declares. When false, the task runs directly in the workspace with the
	// ambient host environment and is never cached, because the key would
	// describe a fraction of what produced the result.
	//
	// The object form additionally declares which host environment variables
	// the action may depend on. See #Hermetic.
	hermetic?: bool | #Hermetic | *true

	// Dependencies - reference other tasks, scripts or images for compile-time validation
	dependsOn?: [...(#TaskNode | #ContainerImage | #ProjectScript)]

	// Tasks that run after this one, whether it passed, failed, timed out or
	// was interrupted:
	//
	//   dbUp:   #Task & {command: "docker", args: ["compose", "up", "-d", "db"]}
	//   dbDown: #Task & {command: "docker", args: ["compose", "down"]}
	//   test: #Task & {
	//       command:   "go"
	//       args:      ["test", "./..."]
	//       dependsOn: [tasks.dbUp]
	//       cleanup:   [tasks.dbDown]
	//   }
	//
	// A cleanup runs once, after every task that names it has ended, and
	// before anything that depends on one of those tasks starts. It runs
	// when one of those tasks, or anything they depend on, started: `test`
	// skipped because a sibling dependency failed still tears down the
	// `dbUp` that did run, and a run that stopped before reaching any of
	// them has nothing to clean up. A cleanup that fails fails the run, and
	// the failure that came first is reported first.
	//
	// The first interrupt (Ctrl-C, SIGTERM, SIGHUP) stops the running tasks
	// and then runs the cleanups that are due, each for at most five seconds;
	// a second interrupt skips them. A cleanup is a task of its own: it must
	// not depend on other tasks or be one of them, and it is not a group.
	// Generated CI workflows with a job per task cannot run a cleanup in the
	// job of the task that names it, and refuse it; `cuenv ci` runs it.
	cleanup?: [...(#Task | #ProjectScript)]

	// Labels for task discovery via #TaskMatcher
	labels?: [...string]

	// Input files/patterns for caching and hermetic execution
	inputs?: [...#Input]

	// A string input is a path of this project and cannot leave it. The
	// error is keyed on the input as written and unified with it, so the
	// user's own line is reported.
	_cuenvInputCheck: {
		if inputs != _|_ for v in inputs if (v & =~"(^|/)\\.\\.(/|$)") != _|_ {
			(v & string): v & error(_cuenvLeavesProject)
		}
	}

	// Output files/patterns for caching
	outputs?: [...string]

	// Per-task task-result cache policy
	cache?: #TaskCachePolicy

	// Human-readable description
	description?: string

	// How the terminal prints this task's output. See #OutputStyle.
	outputStyle?: #OutputStyle

	// Runtime override for this task
	runtime?: #Runtime

	// Task parameter definitions for CLI arguments
	params?: #TaskParams

	// Execution policies
	timeout?: string // e.g. "30m"
	retry?: {
		attempts: int | *3
		delay?:   string // e.g. "5s"
	}
	continueOnError?: bool | *false

	// Lock held while the task runs; see #TaskLock
	lock?: #TaskLock

	// Named regex captures extracted from task stdout/stderr after execution
	captures?: [string]~(capture,_): #TaskCapture & {cuenvTask: _name, cuenvCapture: capture}
}

// =============================================================================
// Parallel Execution (Task Group)
// =============================================================================

#TaskGroup: {
	_cuenvPrefix:  string | *""
	_cuenvSelf:    string | *""
	_cuenvProject: string | *""
	let _groupProject = _cuenvProject
	// What this group is and which project it belongs to. Reserved: a group
	// cannot have a child named `cuenvRef`.
	cuenvRef: {kind: "group", project: _cuenvProject, name: _name}

	// Fully-qualified group path used to derive child task names.
	_name: string | *(_cuenvPrefix + _cuenvSelf)

	// Type discriminator - must be "group"
	type: "group"

	// Dependencies on other tasks and scripts
	dependsOn?: [...(#TaskNode | #ProjectScript)]

	// Limit concurrent executions (0 = unlimited)
	maxConcurrency?: int

	// Human-readable description
	description?: string

	// Named children - all run concurrently (as direct fields).
	// Task and group children derive their fully-qualified names from the
	// current group's _name. Sequence children keep their name context in the
	// bridge, which can see list indexes.
	// Select child validation from the group's existing type discriminator.
	// This avoids applying the recursive group pattern to every task-shaped
	// object while preserving the public task fields and flat child syntax.
	// A sequence child is checked as a #TaskSequence and only stamped with the
	// project here. Spelling its members out as a fresh `#Task | #TaskGroup`
	// disjunction made every task with a struct input (a file reference)
	// cost minutes under CUE v0.17 wherever it met #TaskNode: a pipeline
	// entry, a dependsOn entry, a matrix entry's task.
	let _childrenByType = {
		group: {
			// `cuenvRef` is reserved for what cuenv writes on a group.
			{
				[!~"^(type|dependsOn|maxConcurrency|description|cuenvRef)$"]~(childName,_): ((#Task | #TaskGroup) & {
					_cuenvPrefix:  _name + "."
					_cuenvSelf:    childName
					_cuenvProject: _groupProject
				}) | (#TaskSequence & [...({_cuenvProject: _groupProject, ...} | [...])])
			}
		}
	}
	_childrenByType[type]
}

// =============================================================================
// Sequential Execution (Task Sequence)
// =============================================================================

// A sequence is simply an ordered list of task nodes - run in order
// A step may be a script of the project (`scripts.<name>`): it runs as the
// task cuenv generates for it.
#TaskSequence: [...(#TaskNode | #ProjectScript)]

// =============================================================================
// Task Parameters
// =============================================================================

#TaskParams: {
	// Positional arguments (order matters, consumed left-to-right)
	positional?: [...#Param]
	// Named arguments are declared as direct fields (--flag style)
	[!~"^positional$"]: #Param
}

#Param: {
	description?: string
	required?:    bool | *false
	default?:     string
	type?:        "string" | "bool" | "int" | *"string"
	short?:       =~"^[a-zA-Z]$"
}

// =============================================================================
// Task Inputs
// =============================================================================

// Accepted task inputs:
// - string: File path, directory, or glob pattern of this project
// - #TaskOutput: The declared outputs of a task of this project, by name
// - #TaskOutputFilesRef: The declared outputs of a task, by reference:
//   `tasks.<name>.outputFiles`, or `<pkg>.tasks.<name>.outputFiles` through
//   the import of another project
// - #ProjectFiles: Files of another project, by import (`<pkg>.#Files`)
// - #ModuleFiles: Files anywhere in the module, from the module root
#Input: string | #TaskOutput | #TaskOutputFilesRef | #ProjectFiles | #ModuleFiles

// What a string input with a `..` segment is told: it would leave the
// project's directory, where no reader of inputs can follow it.
_cuenvLeavesProject: "an input cannot leave the project directory: import the project that holds these files and use `<pkg>.#Files & {paths: [...]}` (or `<pkg>.tasks.<name>.outputFiles` for files a task builds); for files outside every project use `schema.#ModuleFiles & {paths: [...]}` with paths from the module root (see https://cuenv.dev/how-to/run-tasks/#files-of-another-project)"

// One path of a file reference: relative to its anchor and inside it, and
// never into the repository's metadata. Every reader of inputs sees the same
// string: no empty path, no leading "/", no "." or ".." segment, no ".git"
// segment in any letter case, no empty segment, no whitespace at either end.
#AnchoredPath: string & !="" & !~"^/" & !~"//" & !~"(^|/)\\.\\.?(/|$)" & !~"(^|/)\\.(?i:git)(/|$)" & !~"^[\\s\\v\\pZ\\x{85}]|[\\s\\v\\pZ\\x{85}]$"

// Files another project holds, chosen by the caller. Written through the
// project's import: `content.#Files & {paths: ["articles/**"]}`. Paths (globs
// allowed) are relative to that project's directory. Reading them adds no
// dependency on any task of that project, and every path must match at least
// one file.
#ProjectFiles: {
	cuenvFiles:   "project"
	cuenvProject: string
	paths!: [#AnchoredPath, ...#AnchoredPath]
}

// Files anywhere in the CUE module that no project import reaches: lockfiles
// at the root, a directory several projects share. Paths (globs allowed) are
// relative to the module root, and every path must match at least one file.
#ModuleFiles: {
	cuenvFiles: "module"
	paths!: [#AnchoredPath, ...#AnchoredPath]
}

#Mapping: {
	from!: string
	to!:   string
}

// Reference to another task's outputs within the same project, by name.
// New configurations write `tasks.<name>.outputFiles` instead.
#TaskOutput: {
	task!: string
	map?: [...#Mapping]
}

// The declared outputs of one task, as an input of another: every path in
// that task's `outputs`. The schema writes it on every task as
// `outputFiles`; it is not written by hand. Reading it adds a dependency on
// the task.
#TaskOutputFilesRef: {
	cuenvOutputFilesRef: true
	cuenvProject:        string
	cuenvTask:           string
}

// =============================================================================
// Task Captures (Regex Extraction from Output)
// =============================================================================

// Regex capture from task output streams.
// The first capture group's match becomes the named value. A task's captures
// are also references to their values, so a pipeline annotation takes one
// directly: `annotations: "Preview URL": tasks.deploy.captures.previewUrl`.
#TaskCapture: {
	pattern!: string
	source?:  "stdout" | "stderr" | *"stdout"

	// Which task and capture this is. The task schema fills these in. Reserved.
	cuenvCaptureRef: true
	cuenvTask:       string
	cuenvCapture:    string
}
