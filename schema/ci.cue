package schema

// Workflow dispatch input definition for manual triggers
#WorkflowDispatchInput: {
	description!: string
	required?:    bool
	default?:     string
	type?:        "string" | "boolean" | "choice" | "environment"
	options?: [...string] // only valid when type is "choice"
}

// Workflow dispatch inputs map
#WorkflowDispatchInputs: [string]: #WorkflowDispatchInput

// Pull request trigger configuration (detailed form)
#PullRequestTrigger: {
	// Activity types to trigger on (e.g., ["opened", "edited", "synchronize", "reopened"])
	types?: [...string]
	// Target branches to filter on (omitted means no branch filter)
	branches?: [...string]
	// Explicit path filters (overrides derivePaths when set)
	paths?: [...string]
	// Paths to ignore (cannot be combined with paths)
	pathsIgnore?: [...string]
}

// Merge queue trigger configuration (detailed form)
#MergeGroupTrigger: {
	// Activity types to trigger on (defaults to ["checks_requested"])
	types?: [...string]
}

// Workflow run trigger configuration (chain after upstream workflow)
#WorkflowRunTrigger: {
	// Names of upstream workflows that trigger this pipeline
	workflows!: [...string]
	// Activity types to trigger on (defaults to ["completed"])
	types?: [...string]
	// Optional branch filter
	branches?: [...string]
}

#PipelineCondition: {
	pullRequest?: bool | #PullRequestTrigger
	mergeGroup?:  bool | #MergeGroupTrigger
	workflowRun?: #WorkflowRunTrigger
	branch?: string | [...string]
	tag?: string | [...string]
	defaultBranch?:                  bool
	scheduled?: string | [...string] // cron expression(s)
	manual?:                         bool | #WorkflowDispatchInputs // simple bool OR with inputs
	release?: [...string] // release event types e.g. ["published"]
}

// Token requirements are unioned per job. Pipeline maps cap named scopes;
// an explicit empty `{}` at pipeline or task level emits `permissions: {}`
// and forbids widening.
#GitHubPermissions: {
	[
		"actions" | "artifact-metadata" | "attestations" | "checks" |
		"contents" | "deployments" | "discussions" | "issues" |
		"packages" | "pages" | "pull-requests" | "repository-projects" |
		"security-events" | "statuses",
	]: "none" | "read" | "write"
	"id-token"?: "none" | "write"
	"models"?:   "none" | "read"
}

// GitHub deployment environment configuration (name and optional deployment URL)
#GitHubEnvironment: {
	name!: string
	url?:  string
}

// GitHub job container configuration (pinned image, options, env, volumes)
#GitHubContainer: {
	image!:   string
	options?: string
	env?: [string]: string
	volumes?: [...string]
}

// GitHub job defaults.run configuration
#GitHubRunDefaults: {
	workingDirectory?: string
	shell?:            string
}

// GitHub job defaults configuration
#GitHubJobDefaults: {
	run?: #GitHubRunDefaults
}

// GitHub Action pin override (commit SHA with optional trailing tag comment)
#GitHubActionPin: {
	ref!: string // commit SHA (or ref)
	tag?: string // optional trailing comment, e.g. "v7" -> `uses: actions/checkout@<ref> # v7`
}

// Checkout step configuration (provider, pipeline, and task level; merged in that order)
#GitHubCheckoutConfig: {
	uses?:               string // default: "actions/checkout@v7"
	persistCredentials?: bool
	fetchDepth?:         int
	ref?:                string
	submodules?:         bool | string
}

// Custom GitHub Actions step (exactly one of `uses` or `run` must be set)
#GitHubStep: {
	name?:             string
	id?:               string
	if?:               string
	env?: [string]: string
	workingDirectory?: string
	shell?:            string
	({
		uses!: string
		with?: [string]: string | number | bool
		run?: _|_
	} | {
		run!:  string
		uses?: _|_
		with?: _|_
	})
}

// Custom steps injected before and/or after a task's own step
#GitHubTaskSteps: {
	before?: [...#GitHubStep]
	after?: [...#GitHubStep]
}

// Plain-CUE helper for cross-job output references.
// Use `(#GitHubJobOutput & {job: "plan", output: "matrix"}).ref` to emit
// `"${{ needs.plan.outputs.matrix }}"` while staying compatible with `cue export`.
#GitHubJobOutput: {
	job!:    string
	output!: string
	ref:     "${{ needs.\(job).outputs.\(output) }}"
}

// Job-level dynamic or static matrix strategy configuration.
#GitHubDynamicMatrix: {
	// Static matrix entries or an expression / job output reference (wrapped in `fromJSON(...)`).
	include!: [...{[string]: _}] | string
	// Cancel in-progress matrix jobs when one fails (emits `strategy.fail-fast`).
	failFast?: bool
	// Maximum number of concurrent matrix jobs (emits `strategy.max-parallel`).
	maxParallel?: int & >0
	// Runner label(s) or expression string (e.g., `"${{ matrix.runner }}"`).
	runsOn?: string | [...string]
}

// Task and contributor-step GitHub configuration.
#TaskCI: {
	github?: {
		permissions?: #GitHubPermissions
		// Contributor steps only: restrict emission to these task IDs.
		tasks?: [...string]
		// Tasks in expanded pipelines only: run the task's command in its job
		// without `cuenv task`. The job needs no cuenv setup, and the task gets no
		// secrets or environment through cuenv. Non-release Nix tasks already run
		// this way; use it for a release task that needs nothing from cuenv.
		execution?: "direct"
		// Per-task runner override (single label, expression string, or label list).
		runner?: string | [...string]
		// Job-level concurrency configuration.
		concurrency?: #Concurrency
		// Job timeout in minutes (overrides pipeline timeoutMinutes).
		timeoutMinutes?: int & >0
		// GitHub deployment environment (name shorthand or {name, url?}).
		environment?: string | #GitHubEnvironment
		// Container image (or detailed container config) to run the job in.
		container?: string | #GitHubContainer
		// Default working-directory / shell for run steps in this job.
		defaults?: #GitHubJobDefaults
		// Job-level `if` condition expression (e.g., "always()", "needs.changes.outputs.rust == 'true'").
		if?: string
		// Per-task checkout step override (merged on top of pipeline/provider checkout).
		checkout?: #GitHubCheckoutConfig
		// Custom steps injected before and/or after the task's own step.
		steps?: #GitHubTaskSteps
		// Output names written to $GITHUB_OUTPUT and exposed as `jobs.<id>.outputs.<name>`.
		outputs?: [...string]
		// Optional explicit step `id` for the task's step (defaults to sanitized task ID).
		stepId?: string
		// Dynamic or static job-level matrix strategy (`fromJSON` include, fail-fast, max-parallel, runs-on).
		matrix?: #GitHubDynamicMatrix
		// Job display name (`jobs.<id>.name`), an expression such as
		// "Release ${{ matrix.tag }}" is allowed. The job ID stays the task ID.
		jobName?: string
		// `false` leaves `GITHUB_TOKEN` out of this task's step environments.
		token?: bool
	}
}

// GitHub Actions provider configuration
#GitHubConfig: {
	// Display name of the workflow (top-level `name`). Defaults to `<project>-<pipeline>`.
	// Set it where another workflow refers to this one, e.g. `workflowRun.workflows`.
	name?: string
	// File name under `.github/workflows`, a stem with an optional `.yml`
	// (default: the sanitized `<project>-<pipeline>`). Two pipelines cannot share one.
	file?: =~"^[A-Za-z0-9_-]+(\\.yml)?$"
	// `false` leaves `GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}` out of the step
	// environments cuenv writes, for workflows that run code a pull request controls.
	// Per-task `ci.github.token` overrides it. Default: the token is passed.
	token?: bool
	// With an explicit empty `permissions: {}`: "ceiling" (default) fails sync when a task
	// needs a scope; "inferred" keeps the workflow block empty and grants each job the
	// scopes its tasks need.
	jobPermissions?: "ceiling" | "inferred"
	// Dynamic display name for workflow runs (emitted as top-level `run-name`)
	runName?: string
	runner?: string | [...string]
	// Runner mapping for matrix dimensions (e.g., arch -> runner name)
	runners?: {
		arch?: [string]: string
	}
	// Default job timeout in minutes for this pipeline (task timeoutMinutes wins)
	timeoutMinutes?: int & >0
	// Job-level `if` of a thin pipeline's job: when false, GitHub skips the
	// whole pipeline (e.g. "github.event.pull_request.head.repo.full_name == github.repository").
	// Setting it on a pipeline that emits a job per task (expanded mode, or
	// matrix tasks) fails `cuenv sync ci`; use `#TaskCI.github.if` there.
	if?: string
	// Configurable checkout step (provider/pipeline/task merged in that order)
	checkout?: #GitHubCheckoutConfig
	// Action pin overrides keyed by "<owner>/<repo>" (emitted as `uses: <action>@<ref> # <tag>`)
	pins?: [string]: #GitHubActionPin
	// When true, fail `cuenv sync ci` if any emitted `uses:` step is not pinned to a 40-char SHA
	requirePinnedActions?: bool
	cachix?: {
		name!:       string
		authToken?:  string
		pushFilter?: string
	}
	// Hestia Nix binary cache backed by the GitHub Actions cache API.
	// cuenv emits a pinned setup step and a repository-wide daily GC workflow.
	hestia?: {}
	namespaceCache?: {}
	artifacts?: {
		paths?: [...string]
		ifNoFilesFound?: "warn" | "error" | "ignore"
	}
	// Trusted publishing via OIDC (no secrets needed)
	trustedPublishing?: {
		cratesIo?:    bool // Enable trusted publishing for crates.io
		cueRegistry?: bool // Enable trusted publishing for the CUE Registry
	}
	// Ceiling for named scopes: omitted scopes are unrestricted; none forbids.
	// An explicit empty `{}` emits top-level `permissions: {}` and forbids widening.
	// Per-pipeline maps replace global maps.
	permissions?: #GitHubPermissions
}

// Buildkite provider configuration
#BuildkiteConfig: {
	queue?:     string
	useEmojis?: bool
	plugins?: [...{
		name!: string
		config?: {...}
	}]
}

// GitLab CI provider configuration
#GitLabConfig: {
	image?: string
	tags?: [...string]
	cache?: {
		key?: string
		paths?: [...string]
	}
}

// Provider-specific configuration
#ProviderConfig: {
	github?:    #GitHubConfig
	buildkite?: #BuildkiteConfig
	gitlab?:    #GitLabConfig
}

// Artifact download configuration for pipeline tasks
#ArtifactDownload: {
	from!:   string       // Source task name (must have outputs)
	to!:     string       // Base directory to download artifacts into
	filter?: string | *"" // Glob pattern to filter matrix variants (e.g., "*stable")
}

// Matrix task configuration for pipeline
#MatrixTask: {
	type:  "matrix"  // Discriminator for CUE disjunction (distinguishes from #TaskNode)
	task!: #TaskNode | #ProjectScript // Task or script reference (CUE ref for compile-time validation)
	matrix: [string]: [...string] // Matrix dimensions (e.g., arch: ["linux-x64", "darwin-arm64"])
	artifacts?: [...#ArtifactDownload] // Artifacts to download before running
	params?: [string]: string // Parameters to pass to the task
}

// Several tasks that run as the steps of one job of an expanded GitHub
// pipeline. Declare it under the pipeline's `jobs` and list it in `tasks`:
//
//	jobs: quick: {tasks: [_t.fmt, _t.lint]}
//	tasks: [jobs.quick, _t.test]
//
// The job checks out and sets up once. Each member keeps its own step
// (`cuenv task <member> --skip-dependencies`), so it is reported alone and
// keeps its secrets and environment; a member runs after the members it
// depends on, and a failed member does not stop the others. A task that
// depends on a member waits for the job. A member cannot be listed on its
// own, run in a matrix, or set `ci.github` options of a job (runner,
// timeout, container, environment, steps, ...): set `runner` and
// `timeoutMinutes` here instead.
#PipelineJob: {
	// The label the job is declared under. Reserved.
	_cuenvSelf: string | *""
	_name:      _cuenvSelf
	type:       "job"
	// A task, or a group that stands for its tasks.
	tasks!: [_, ...(#TaskNode | #ProjectScript)]
	// Runner label(s) of the job.
	runner?: string | [...string]
	// Job timeout in minutes.
	timeoutMinutes?: int & >0
}

// Pipeline task reference - either a direct task reference, a matrix task,
// or a job that runs several tasks
#PipelineTask: #TaskNode | #MatrixTask | #ProjectScript | #PipelineJob

// GitHub Action configuration for contributor tasks
#GitHubActionConfig: {
	uses!: string // Action reference (e.g., "Mozilla-Actions/sccache-action@v0.2")
	with?: [string]: string | number | bool // Action inputs (GitHub accepts scalars only)
	if?: string // GitHub Actions step condition (e.g., "runner.os == 'Linux'")
}

// =============================================================================
// Contributors
// =============================================================================

// Auto-association rules for contributors
// Defines how user tasks are automatically connected to contributor tasks
#AutoAssociate: {
	// Commands that trigger auto-association (e.g., ["bun", "bunx"])
	command?: [...string]
	// Task to inject as dependency (e.g., "cuenv:contributor:bun.workspace.setup")
	injectDependency?: string
}

// Secret reference for contributor tasks
#SecretRef: {
	source!:   string        // CI secret name (e.g., "CACHIX_AUTH_TOKEN")
	cacheKey?: bool | *false // Include in cache key via salted HMAC
}

// Execution condition for contributor tasks
#TaskCondition: "on_success" | "on_failure" | "always"

// Provider-specific task configuration
#TaskProviderConfig: {
	github?: #GitHubActionConfig
}

// Contributor task definition
// Tasks injected into the DAG by contributors
#ContributorTask: {
	// Requirements apply only where this contributor task is emitted.
	ci?: #TaskCI
	// Task identifier (will be prefixed with cuenv:contributor:)
	id!: string
	// Shell command to execute
	command?: string
	// Command arguments
	args?: [...string]
	// Multi-line script (alternative to command)
	script?: string
	// Wrap command in shell
	shell?: bool | *false
	// Environment variables
	env?: [string]: string
	// Secret references (key=env var name)
	secrets?: [string]: #SecretRef | string
	// Input files/patterns for caching
	inputs?: [...string]
	// Output files/patterns for caching
	outputs?: [...string]
	// Whether task requires hermetic execution
	hermetic?: bool | *false
	// Dependencies on other tasks
	dependsOn?: [...string]
	// Human-readable description
	description?: string
	// Human-readable display name
	label?: string
	// Ordering priority (lower = earlier)
	priority?: int | *10
	// Execution condition (on_success, on_failure, always)
	condition?: #TaskCondition
	// Provider-specific overrides (e.g., GitHub Actions)
	provider?: #TaskProviderConfig
}

// Contributor activation condition
// All specified conditions must be true (AND logic)
#ActivationCondition: {
	// False disables activation; true leaves the other conditions in force.
	always?: bool

	// Workspace membership detection (active if project is member of these workspace types)
	// Values: "npm", "bun", "pnpm", "yarn", "cargo", "deno"
	workspaceMember?: [...string]

	// Runtime type detection (active if project uses any of these runtime types)
	// Values: "nix", "devenv", "container", "oci", "tools"
	runtimeType?: [...string]

	// Cuenv source mode detection (for cuenv installation strategy)
	// Values: "git", "nix", "homebrew", "release", "native", "artifact"
	cuenvSource?: [...string]

	// Secrets provider detection (active if environment uses any of these providers)
	// Values: "onepassword", "infisical", "aws", "vault", "azure", "gcp"
	secretsProvider?: [...string]

	// Provider configuration detection (active if these config paths are set)
	// Path format: "github.cachix", "github.trustedPublishing.cratesIo"
	// or "github.trustedPublishing.cueRegistry"
	providerConfig?: [...string]

	// Task command detection (active if any task uses these commands)
	taskCommand?: [...string]

	// Task label detection (active if a pipeline task has any listed label)
	taskLabels?: [...string]

	// Environment name matching (active only in these environments)
	environment?: [...string]

	// Active if any service's primary command matches any listed command.
	serviceCommand?: [...string]

	// Require services to be present (true) or absent (false).
	hasService?: bool
}

// Contributor definition
// Contributors inject tasks into the DAG based on activation conditions
#Contributor: {
	// Contributor identifier (e.g., "bun.workspace", "nix", "1password")
	id!: string
	// Activation condition (defaults to always active)
	when?: #ActivationCondition
	// Tasks to contribute when active
	tasks!: [...#ContributorTask]
	// Auto-association rules for user tasks
	autoAssociate?: #AutoAssociate
}

// Pipeline generation mode
// - "thin": Generate minimal workflow with cuenv ci orchestration (default)
//   Structure: bootstrap contributors → cuenv ci --pipeline <name> → finalizer contributors
// - "expanded": Generate full workflow with all tasks as individual jobs/steps
//   Structure: All tasks expanded inline with proper dependencies
#PipelineMode: "thin" | "expanded"

// CI provider names for workflow generation
// Used to specify which CI providers should emit workflow manifests.
// "tartan" marks a pipeline that a forge runs natively with
// `cuenv ci --context-file`; `cuenv sync ci` writes nothing for it.
#CIProvider: "github" | "buildkite" | "gitlab" | "tartan"

// Per-event cancel-in-progress map for workflow concurrency
#CancelInProgressByEvent: {
	pullRequest?: bool
	push?:        bool
	mergeGroup?:  bool
	workflowRun?: bool
	manual?:      bool
	scheduled?:   bool
	release?:     bool
}

// Workflow or job concurrency configuration
#Concurrency: {
	// Concurrency group name or expression.
	// When omitted at workflow level, defaults to `${{ github.workflow }}-${{ github.head_ref || github.ref }}`.
	group?: string
	// Whether to cancel in-progress runs: a bool, an expression string, or a per-event map.
	cancelInProgress?: bool | string | #CancelInProgressByEvent
}

// Single required check job that aggregates every other job in a pipeline.
#PipelineGate: {
	// Required: stable check name (emitted as both job `name` and sanitized job ID).
	name!: string
	// Job IDs that must finish with `success` (all other jobs may be `success` or `skipped`).
	required?: [...string]
	// Optional runner override for the gate job (defaults to pipeline runner).
	runner?: string | [...string]
	// Optional timeout in minutes for the gate job (defaults to 5).
	timeoutMinutes?: int & >0
}

// A lane in `#PipelineChanges`: true when any listed task is affected.
#PipelineChangeLane: {
	tasks!: [...string]
}

// Per-lane change detection job exposed as job outputs for job-level `if` conditions.
#PipelineChanges: {
	// Emitted detection job ID/name (defaults to `"changes"`).
	job?: string | *"changes"
	// Named lanes mapped to the pipeline tasks they guard.
	lanes!: [string]: #PipelineChangeLane
	// Optional custom shell script replacing the default `cuenv ci` affected-detection step
	// (must write `<lane>=true|false` lines to `$GITHUB_OUTPUT`).
	script?: string
	// Optional runner override for the detection job (defaults to pipeline runner).
	runner?: string | [...string]
}

#Pipeline: {
	// Generation mode for this pipeline (default: "thin")
	mode?: #PipelineMode | *"thin"

	// CI providers to emit workflows for (overrides global ci.providers for this pipeline)
	// If specified, completely replaces the global providers list for this pipeline
	providers?: [...#CIProvider]

	environment?: string // environment for secret resolution (e.g., "production")
	when?:        #PipelineCondition

	// Tasks to run - can be simple task names or matrix task objects
	tasks?: [...#PipelineTask]

	// Jobs of an expanded pipeline that run several tasks: declared here,
	// listed in `tasks` as `jobs.<name>`.
	jobs?: [string]~(jobName, _): #PipelineJob & {_cuenvSelf: jobName}

	// Key-value annotations surfaced in CI reports and job summaries.
	// Values can be literal strings or a task's capture, resolved after
	// execution: `tasks.deploy.captures.previewUrl`.
	annotations?: [string]: string | #TaskCapture

	// When true, a failing task does not abort the rest of the pipeline.
	// Subsequent tasks whose dependencies failed are reported as Skipped
	// (with the failing dependency named) instead of being silently
	// dropped. The pipeline still exits non-zero overall if any task
	// failed. Default: false (current behaviour — first failure aborts).
	continueOnError?: bool | *false

	// Workflow-level concurrency configuration (overrides the default concurrency block)
	concurrency?: #Concurrency

	// Per-label job parallelism caps in expanded pipelines (e.g., {heavy: 2}
	// assigns tasks labelled "heavy" round-robin across 2 concurrency slots).
	limits?: [string]: int & >0

	// Single required check job that aggregates every other job in this pipeline.
	gate?: #PipelineGate

	// Per-lane change detection job exposed as job outputs for job-level `if` conditions.
	changes?: #PipelineChanges

	derivePaths?: bool // whether to derive trigger paths from task inputs
	provider?:    #ProviderConfig
}

#CI: {
	// CI providers to emit workflows for (e.g., ["github", "buildkite"])
	// If not specified, no workflows are emitted (explicit configuration required)
	// Per-pipeline providers can override this global setting
	providers?: [...#CIProvider]

	pipelines?: [string]: #Pipeline
	provider?: #ProviderConfig

	// Contributors that inject tasks into the DAG
	contributors?: [...#Contributor]
}
