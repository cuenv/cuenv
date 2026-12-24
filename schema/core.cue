package schema

// Project files embed `schema.#Project` as a closed definition so CUE rejects
// unknown fields. A shared base embeds `schema.#Base...` because the projects
// inheriting that base declare their own fields.
//
// The task, service and image maps reference definitions directly so cuenv's
// CUE fork can share typed references to entries in `dependsOn` and pipeline
// task lists. Wrapping those references in a struct literal loses that
// sharing (see docs/design/specs/cue-recursive-sharing.md).
#Base: {
	// Human-readable grouping inherited by projects in this directory tree.
	group?: string
	config?: {#Config}
	// Removed in 1.0. Declaring it fails with the rewrite.
	env?: error("`env` was removed in 1.0: declare `vars` and pull each variable by name in the consumer that needs it, for example `tasks.build.env: NPM_TOKEN: vars.NPM_TOKEN`. `cuenv migrate env` rewrites a project.")
	// The project's variables. A dictionary: nothing in it reaches a process
	// until a task, script, service, `exec` command, `shell` or the
	// infrastructure engine names it in its own `env` (see #Scoped).
	vars?: [=~"^[A-Z_][A-Z0-9_]*$"]: #Var
	// The environments `-e` may select and a #Scoped value may name.
	environments?: [!~"^(default|value|policies|resolver|cuenv.*)$"]: {}
	// Named contexts, selected automatically for each invocation.
	// A #Scoped value may key a value by a context name.
	contexts?: [string]: {#When}
	formatters?: {#Formatters}
	runtime?: #Runtime
	hooks?: {#Hooks}
	vcs?: [#VcsDependencyName]: {#VcsDependency}
}

#ProjectName: string & =~"^[a-zA-Z0-9._-]+$"

#VcsDependencyName: string & =~"^[a-zA-Z0-9_-][a-zA-Z0-9._-]*$" & !~"\\.\\."

#Project: {
	#Base...
	name!: #ProjectName
	// Presentation only. References and task addresses keep using name.
	displayName?: string
	// Files of this project, chosen by whoever imports it:
	// `<pkg>.#Files & {paths: ["articles/**"]}`. Paths are relative to this
	// project's directory. A #Base has no #Files: it is merged into every
	// project below it and owns no directory of its own; files beside one are
	// named with #ModuleFiles.
	#Files: {#ProjectFiles, cuenvProject: name}
	ci?: {#CI}
	cache?: {#Cache}
	release?: {#Release}
	// Named tasks and groups derive fully-qualified runtime names from their
	// field labels. Sequences are named by cuengine because list element
	// aliases are not implemented in CUE yet.
	// Every task, group, service and image is stamped with the project it
	// belongs to, so a reference to one from another project carries where it
	// came from in its value.
	tasks?: [string]~(taskName,_): ((#Task | #TaskGroup) & {
		_cuenvPrefix:  ""
		_cuenvSelf:    taskName
		_cuenvProject: name
	}) | (#TaskSequence & [...({_cuenvProject: name, ...} | [...])])
	// Directories whose script files become `scripts`, named after each
	// file. Nothing is scanned unless a directory is listed here.
	// A map keyed by directory, so a base and a project merge their entries.
	// The list form of earlier releases is rejected; move `path` to the key.
	scriptDirs?: [#AnchoredPath]: #ScriptDirectory
	// Scripts found in `scriptDirs`, written by cuenv to `scripts.gen.cue`,
	// with what the project adds to them by name. Each runs as a task of the
	// same name.
	scripts?: [string]~(scriptName,_): #ProjectScript & {
		_cuenvSelf:    scriptName
		_cuenvProject: name
	}
	// Services live in their own field but share the project DAG.
	// Services may depend on tasks (build → run); tasks may depend on
	// services (db ready → seed task). Cycles forbidden as with tasks.
	services?: [string]~(svcName,_): #Service & {
		_cuenvPrefix:  ""
		_cuenvSelf:    svcName
		_cuenvProject: name
	}
	// Container image builds — declarative image definitions that
	// participate in the task DAG and produce output references
	// (ref, digest) consumable by tasks and other images.
	images?: [string]~(imageName,_): #ContainerImage & {
		_cuenvPrefix:  ""
		_cuenvSelf:    imageName
		_cuenvProject: name
	}
	codegen?: {#Codegen}
	// Infrastructure managed through Terraform provider plugins.
	infrastructure?: {#Infrastructure}
	// What `cuenv exec -- COMMAND` receives, by the command as typed.
	exec?: [string]: {env?: [string]: #EnvironmentVariable}
	// What `cuenv shell` and the shell integration receive.
	shell?: {env?: [=~"^[A-Z_][A-Z0-9_]*$"]: #EnvironmentVariable}
	// A #Scoped key must name a declared environment or context, so a
	// misspelling fails `cue export` instead of silently using `default`.
	vars?: [=~"^[A-Z_][A-Z0-9_]*$"]: #Var
	environments?: [!~"^(default|value|policies|resolver|cuenv.*)$"]: {}
	contexts?: [string]: {#When}
	_cuenvScopeCheck: {
		if vars != _|_ {
			for n, v in vars if (v & {cuenvScopedVar: true, ...}) != _|_ {
				for k, _ in v if k != "default" && k != "cuenvScopedVar" && environments[k] == _|_ && contexts[k] == _|_ {
					(n): (k): error("vars.\(n): `\(k)` is not a declared environment or context")
				}
			}
		}
		if infrastructure != _|_ if infrastructure.state != _|_ {
			for b, backend in infrastructure.state for f, v in backend if (v & {cuenvScopedVar: true, ...}) != _|_ {
				for k, _ in v if k != "default" && k != "cuenvScopedVar" && environments[k] == _|_ && contexts[k] == _|_ {
					(b): (f): (k): error("infrastructure.state.\(b).\(f): `\(k)` is not a declared environment or context")
				}
			}
		}
	}
}
