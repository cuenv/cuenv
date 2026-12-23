package schema

import "strings"

// A project-local .infrastructure.cue file selects the separately evaluated
// infrastructure package. The directory is relative to the project directory.
#InfrastructureLocator: {
	directory!: string & !=""
	"package"!: string & !=""
	projectPackage?: string & !=""
}

// Require a secret for a managed string argument marked write-only by its provider.
#WriteOnly: #Secret & {writeOnly: true}

// =============================================================================
// Infrastructure — infrastructure as code through Terraform provider plugins
// =============================================================================
//
// cuenv launches unmodified Terraform provider binaries and drives them over
// the Terraform plugin protocol (versions 5 and 6) using gRPC. Every managed
// resource is stored as its own record in a remote state backend (a Turso or
// Cloudflare D1 SQLite database, or an S3-compatible object store),
// keyed by the CUE module path (tenant), project name (discriminator) and
// selected named environment. Legacy no-flag configuration has a distinct
// state namespace.
//
// Typed configuration: `cuenv infrastructure provider add <source>@<version>`
// generates CUE types from the provider binary's own schema into
// `cue.mod/gen/<hostname>/<namespace>/<type>` and pins the release in
// `cuenv.lock`. Use the generated `#Provider` as the provider declaration and
// each `resources/<type>` package's `#Resource` as a resource declaration, or
// `data/<type>` package's `#DataSource` for a lookup, to have CUE reject unknown
// and mistyped arguments before any provider runs.
// `cuenv sync infrastructure` regenerates them from `cuenv.lock`.
//
// Semantic checks: this file reports a provider that sets both or neither of
// `version` and `path`, a `dependsOn` entry or `provider` that names nothing
// declared, a state block that names no backend or two, and an invalid Turso
// URL, with `error()`. Each check applies to
// the top-level configuration and to every `environments.NAME` configuration,
// so a mistake in an environment that is not selected is still found. A check
// reads only the part of the configuration it needs and runs only when that
// part has no error of its own: when a provider, a resource or a nested
// `configuration` is invalid, the CUE error for that value is the only one
// reported for it, and the checks that read it wait until it is fixed. The
// `error()` builtin needs CUE language v0.14 or later in the module that
// holds this file; a project that depends on this schema through a registry
// is not affected by its own module's language version. The Rust engine
// repeats the checks for projects that do not unify with this schema.
//
// Output references: every field of a resource's or data source's `outputs`
// is a concrete reference descriptor (#OutputReference) naming that output.
// Copy one into a primitive resource or data-source argument, including a
// nested object, map or list element, and cuenv puts the real value there
// when planning, or plans the argument as known after apply. CUE never sees
// the real value, so the configuration exports with plain `cue export`.
// Compute a value from outputs with #Format, #Sha256, #Base64 and #Join, and
// read inside a list or object output with #Select. Interpolation,
// arithmetic and builtins cannot read an output: they fail in CUE. A set
// takes references as its elements, and equal elements merge once they are
// known. Sets, data sources' arguments and provider configuration do not take
// references at write-only fields; a managed resource's write-only string
// argument takes an output or a string expression, resolved at apply and never
// stored.
// A sensitive source attribute may be referenced: plans mask the receiving
// argument, and a string computed from it is registered for redaction too.
// References infer dependencies; use `dependsOn` when only ordering is needed.
//
// Secrets: a string argument of a resource or data source, including a
// nested object, map or list element (not a set element, a number, a bool,
// or a computed-only argument), can be a `#Secret`. cuenv
// resolves it with the project's resolvers only when the configuration
// reaches a provider (never through CUE), once per command, and registers it
// for redaction first. Plans mask the argument as (sensitive); state stores
// the value in plaintext, marked sensitive. Provider `configuration` cannot
// take a `#Secret` yet.
// Managed string arguments marked write-only by the provider take a secret
// refined with #WriteOnly, or an output reference or string expression such as
// `#Sha256 & {of: infrastructure.resources.token.outputs.value}`. Attribute
// names stay exactly as the provider declares them; these values stay null in
// all states and require manual companion-version bumps.
#Infrastructure: {
	// What provider processes and the state commands receive from the project:
	// the variables of `vars` named here, `CLOUDFLARE_API_TOKEN: vars.CLOUDFLARE_API_TOKEN`.
	env?: [string]: #EnvironmentVariable

	// Where managed resource state lives. One state backend serves the
	// top-level configuration and every named environment; each has its own
	// identity inside it (module path, project name and environment, and
	// for `s3` the CUE package too).
	state!: {#InfrastructureState}

	// Exactly one state backend. Presence is decided from the field names,
	// so a backend with an error of its own (an invalid Turso URL, a
	// malformed D1 identifier) reports only that error.
	if state != _|_ {
		let backends = [for field, _ in state {field}]
		if len(backends) == 0 {
			_unresolved: state: error("set one state backend: `turso`, `d1` or `s3`")
		}
		if len(backends) > 1 {
			_unresolved: state: error("set exactly one state backend: `turso`, `d1` or `s3`")
		}
	}

	// Where `cuenv infrastructure state migrate` copies this project's
	// state to, while a migration is under way. Keep `state` naming the
	// backend the state is in now; once every environment is migrated,
	// make this the `state` and remove `migrateStateTo`. `plan` and `apply`
	// warn while it is set.
	migrateStateTo?: {#InfrastructureState}

	if migrateStateTo != _|_ {
		let targets = [for field, _ in migrateStateTo {field}]
		if len(targets) != 1 {
			_unresolved: migrateStateTo: error("set exactly one migration target: `turso`, `d1` or `s3`")
		}
	}

	// Named environments, selected with `--env NAME`. A selected environment
	// supplies its complete provider, resource, data source and ephemeral resource set: nothing is
	// inherited from top-level `providers`, `resources`, `data`, `ephemeral` or `providerEnvironment`.
	// The common state backend remains above the environment selection.
	environments?: [#InfrastructureName]~(environment,_): #InfrastructureConfiguration & {
		#environment: environment
	}

	// CI workflows that `cuenv sync ci` emits for this infrastructure, for
	// the project's `ci.providers`. Only the top-level configuration is
	// planned and applied.
	workflows?: {#InfrastructureWorkflows}

	// Top-level configuration, used when no `--env` is given.
	#InfrastructureConfiguration...
}

// CI workflows for infrastructure: `cuenv infrastructure plan` on pull
// requests that touch the project, and `cuenv infrastructure apply --yes` on
// `apply.on`. They are emitted for the project's `ci.providers` (only GitHub
// Actions so far) and reuse its `ci` contributors (cuenv install, secret
// providers).
#InfrastructureWorkflows: {
	plan: {
		// Post the plan as a pull request comment. Each project keeps one
		// comment, which later runs edit in place. A separate job posts it,
		// so the plan job's token stays read-only.
		comment: *true | bool

		// GitHub environment for the plan job. The plan job runs
		// configuration a pull request controls (provider `path`, secret
		// resolvers), so give it read-only credentials, scoped to this
		// environment.
		environment?: string
	}

	apply: {
		// What triggers an apply:
		//   "push"    pushes to `branch`
		//   "tag"     pushed tags matching `tags`
		//   "release" published GitHub releases
		//   "manual"  manual runs (`workflow_dispatch`) only
		on: *"push" | "tag" | "release" | "manual"

		// The branch whose pushes apply, when `on` is "push".
		branch: *"main" | (string & !="")

		// Tag patterns whose pushes apply, when `on` is "tag".
		tags: *["v*"] | [string, ...string]

		// Also allow manual runs when `on` is "push", "tag" or "release".
		manual: *true | bool

		// GitHub environment for the apply job, for example to require a
		// reviewer's approval before it runs.
		environment?: string

		// Apply only the plan reviewed on the merged pull request: the apply
		// reads the reviewed plan digest from the pull request's plan comment
		// and refuses a plan with another digest. Needs `on: "push"` and
		// `plan.comment`; a manual run takes the digest as its `plan_digest`
		// input.
		requireReviewedPlan: *false | bool
	}
}

// The complete provider, resource and data source set of one configuration: the top level
// of `infrastructure`, or one entry of `infrastructure.environments`. Every
// semantic check below reads only this configuration's own maps, so each
// configuration is checked on its own.
#InfrastructureConfiguration: {
	// The environment this configuration belongs to: "" at the top level.
	// Output references carry it, so a reference cannot cross from one
	// configuration into another.
	#environment: *"" | string

	// Provider plugins keyed by local name. Resource types default to the
	// provider named by their prefix (`random_pet` → `random`). The field is
	// always present (an empty struct when no provider is declared), so the
	// checks below can tell "no providers" from "providers that failed to
	// evaluate".
	providers: [#InfrastructureName]: {#InfrastructureProvider}

	// Managed resources keyed by name. The state address is `type.name`.
	// Every `dependsOn` entry must name a resource in this configuration, and
	// the resource's provider (explicit, or the type prefix) must be declared
	// in this configuration's `providers`.
	resources?: [#InfrastructureName]~(label,_): {
		#ManagedResource
		#address: {namespace: "resources", name: label, environment: #environment}
	}

	// Read-only provider lookups. Results are read for each plan/apply and
	// are never persisted as managed resource state.
	data?: [#InfrastructureName]~(label,_): {
		#DataSource
		#address: {namespace: "data", name: label, environment: #environment}
	}

	// Ephemeral resources: values that exist only while a run needs them, such
	// as a generated key. cuenv opens one only when apply needs it, never while
	// planning, and closes it when the run ends. Its outputs can feed only a
	// managed resource's write-only argument or another ephemeral resource, so
	// they never reach plans, plan digests or state.
	ephemeral?: [#InfrastructureName]~(label,_): {
		#EphemeralResource
		#address: {namespace: "ephemeral", name: label, environment: #environment}
	}

	// What provider processes inherit from the cuenv process environment.
	//
	//   "inherit"  the ambient environment, minus the credentials of cuenv's
	//              own secret resolvers, plus the project's variables that the
	//              action's policy allows;
	//   "isolated" an empty environment except PATH, HOME, USER, LOGNAME,
	//              TMPDIR, proxy and TLS variables, plus the project's
	//              variables that the action's policy allows.
	providerEnvironment?: *"inherit" | "isolated"

	// Semantic checks. They live beside `providers` and `resources`, not
	// inside them: an `error()` inside a provider or a resource makes that
	// whole struct an error, which would hide every name the other checks
	// read. Each check runs only when the struct it reads is itself free of
	// errors (`!= _|_`), so an invalid provider or resource reports its own
	// error and nothing is reported on its behalf. Name sets are built once
	// and every per-resource condition is a plain lookup, so the work grows
	// linearly with the number of resources. The checks compare names only:
	// looking a name up by value would evaluate the target, turning a
	// dependency cycle (which cuenv reports itself) or an unrelated error in
	// the target into a misleading "no resource named" error. Each failure is
	// an `error()` under `_unresolved`, keyed by the path of the offending
	// field inside this configuration, naming the missing resource or
	// provider without repeating any other value. CUE prefixes the path of the
	// configuration itself (`infrastructure` or
	// `infrastructure.environments.NAME`).
	let declaredResources = {if resources != _|_ for name, _ in resources {(name): true}}
	let declaredProviders = {if providers != _|_ for name, _ in providers {(name): true}}

	// Inside a struct of their own: while they are pending on the configuration, reading
	// a field of it would force them, and they read every resource. A resource reading
	// an output through a field outside the configuration would then read itself,
	// which CUE reports as a structural cycle.
	_unresolved: {
		// Exactly one of `version` and `path` per provider. Presence is decided
		// from the field names a provider has, not from their values: a value
		// that is still open (`version: string`, filled in by another file or an
		// overlay) is present, and an invalid value reports its own error instead
		// of a second "set version or path". The check waits for `source`, which
		// has its own error when it is missing.
		if providers != _|_ for name, provider in providers {
			let fields = [for field, _ in provider {field}]
			let hasSource = len([for field in fields if field == "source" {field}]) > 0
			let hasVersion = len([for field in fields if field == "version" {field}]) > 0
			let hasPath = len([for field in fields if field == "path" {field}]) > 0
			if hasSource if !hasVersion if !hasPath {
				"providers.\(name)": error("set `version` (an exact registry release) or `path` (a local provider binary)")
			}
			if hasVersion if hasPath {
				"providers.\(name)": error("set exactly one of `version` and `path`, not both")
			}
		}

		// References between declarations.
		if resources != _|_ for name, resource in resources {
			if resource.dependsOn != _|_ for index, dependency in resource.dependsOn if (dependency =~ "") if declaredResources[dependency] == _|_ {
				"resources.\(name).dependsOn[\(index)]": error("no resource named \"\(dependency)\" in `resources` of this configuration")
			}
			if providers != _|_ {
				if resource.provider != _|_ if (resource.provider =~ "") if declaredProviders[resource.provider] == _|_ {
					"resources.\(name).provider": error("no provider named \"\(resource.provider)\" in `providers` of this configuration")
				}
				if resource.provider == _|_ if resource.type != _|_ if declaredProviders[strings.SplitN(resource.type, "_", 2)[0]] == _|_ {
					"resources.\(name).type": error("no provider named \"\(strings.SplitN(resource.type, "_", 2)[0])\" (the prefix of type \"\(resource.type)\") in `providers` of this configuration; declare it or set `provider`")
				}
			}
		}
		if ephemeral != _|_ for name, source in ephemeral {
			if source.dependsOn != _|_ for index, dependency in source.dependsOn if (dependency =~ "") if declaredResources[dependency] == _|_ {
				"ephemeral.\(name).dependsOn[\(index)]": error("no resource named \"\(dependency)\" in `resources` of this configuration")
			}
			if providers != _|_ {
				if source.provider != _|_ if (source.provider =~ "") if declaredProviders[source.provider] == _|_ {
					"ephemeral.\(name).provider": error("no provider named \"\(source.provider)\" in `providers` of this configuration")
				}
				if source.provider == _|_ if source.type != _|_ if declaredProviders[strings.SplitN(source.type, "_", 2)[0]] == _|_ {
					"ephemeral.\(name).type": error("no provider named \"\(strings.SplitN(source.type, "_", 2)[0])\" (the prefix of type \"\(source.type)\") in `providers` of this configuration; declare it or set `provider`")
				}
			}
		}
		if data != _|_ for name, source in data {
			if source.dependsOn != _|_ for index, dependency in source.dependsOn if (dependency =~ "") if declaredResources[dependency] == _|_ {
				"data.\(name).dependsOn[\(index)]": error("no resource named \"\(dependency)\" in `resources` of this configuration")
			}
			if providers != _|_ {
				if source.provider != _|_ if (source.provider =~ "") if declaredProviders[source.provider] == _|_ {
					"data.\(name).provider": error("no provider named \"\(source.provider)\" in `providers` of this configuration")
				}
				if source.provider == _|_ if source.type != _|_ if declaredProviders[strings.SplitN(source.type, "_", 2)[0]] == _|_ {
					"data.\(name).type": error("no provider named \"\(strings.SplitN(source.type, "_", 2)[0])\" (the prefix of type \"\(source.type)\") in `providers` of this configuration; declare it or set `provider`")
				}
			}
		}
	}
}

#InfrastructureName: string & =~"^[a-zA-Z][a-zA-Z0-9_-]*$"

// The credentials of an S3 state bucket for one named context.
#S3StateCredentials: {
	accessKeyId!:     #InfrastructureStateToken
	secretAccessKey!: #InfrastructureStateToken
	sessionToken?:    #InfrastructureStateToken
}

// Exactly one state backend. Turso and D1 keep the same tables, so a
// database written through one is never read through the other by accident:
// each backend names its own database. `s3` keeps one object per project and
// environment in a bucket.
#InfrastructureState: {
	// A Turso (libSQL) database, or a local `sqld`.
	turso?: {#TursoState}

	// A Cloudflare D1 database, reached through the Cloudflare API.
	d1?: {#D1State}

	// An S3-compatible bucket: AWS S3, Cloudflare R2 or MinIO.
	s3?: {#S3State}
}

// An S3-compatible bucket. Each project's state is one object,
// `[<root>/]<module>/_<package>/<project>/<env | _default>/state.json`,
// written with conditional requests, so the bucket needs no other service
// for locking. Anyone who can read the bucket can read every project's
// state, including provider secrets in plaintext, and anyone who can write
// it can change every project's state: use one bucket (or one prefix-scoped
// credential) per trust boundary.
#S3State: {
	// Bucket name: 3 to 63 lowercase letters, digits, dots and hyphens. A
	// name with a dot needs path addressing.
	bucket!: (string & =~"^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$") | #Scoped

	// Signing region, such as "eu-west-2". Cloudflare R2 uses "auto", and
	// then `endpoint` is required.
	region!: (string & =~"^[a-z0-9-]+$") | #Scoped

	// Endpoint URL: https:// with a host name or address and an optional
	// port, or http:// only for a loopback host (localhost, 127.x.y.z,
	// [::1]), since state holds provider secrets. No path, credentials,
	// query or fragment. Defaults to https://s3.<region>.amazonaws.com. For
	// R2: https://<ACCOUNT_ID>.r2.cloudflarestorage.com.
	endpoint?: (string & (=~_s3EncryptedEndpoint | =~_s3LoopbackEndpoint)) | #Scoped

	// Key prefix for every object of this configuration, so several
	// configurations can share a bucket: lowercase segments separated by
	// "/".
	root?: string & =~"^[a-z0-9][a-z0-9_-]*(/[a-z0-9][a-z0-9_-]*)*$"

	// How requests name the bucket. "auto" uses path style for an IP
	// address, localhost or a bucket name with a dot, and virtual-hosted
	// style otherwise.
	addressing: *"auto" | "virtual-hosted" | "path"

	// Credentials, written like a state token. No ambient credential chain
	// is read: name `AWS_ACCESS_KEY_ID` and friends with #EnvPassthrough to
	// use them.
	accessKeyId!:     #InfrastructureStateToken
	secretAccessKey!: #InfrastructureStateToken
	sessionToken?:    #InfrastructureStateToken

	// Credentials for named contexts (see `contexts`): while the context is
	// active its credentials replace the three above, session token
	// included. Two contexts that can be active together cannot both be
	// named here. The credentials above still apply when none is active,
	// so make them the least privileged.
	context?: [string]: #S3StateCredentials

	// Least time between two writes of one project's state, such as "1s"
	// or "250ms". Defaults to "1s" for R2, which accepts about one write
	// per second to a key, and to none elsewhere.
	minWriteInterval?: string & =~"^[0-9]+(ms|s)$"

	// How many earlier versions of each project's state to keep, written
	// when a lock that changed something is released. 0 keeps none and
	// deletes those kept so far. Restore one with
	// `cuenv infrastructure state restore`.
	history: *10 | int & >=0 & <=1000

	if addressing == "virtual-hosted" if (bucket & string) != _|_ if bucket =~ "\\." {
		_unresolved: addressing: error("a bucket name with a dot needs `addressing: \"path\"` (or \"auto\")")
	}
	if region == "auto" if endpoint == _|_ {
		_unresolved: endpoint: error("`region: \"auto\"` (Cloudflare R2) needs `endpoint`")
	}
}

#TursoState: {
	// Database URL. Accepted forms (scheme and `localhost` in any case):
	//
	//   libsql://, https:// or wss:// followed by a DNS name (whose last
	//   label starts with a letter), a dotted decimal IPv4 address (four
	//   octets from 0 to 255 without leading zeros) or a bracketed IPv6
	//   address in its standard text form;
	//   http:// or ws:// only for a loopback host — `localhost`, a dotted
	//   IPv4 address in 127.0.0.0/8, `[::1]` or `[::ffff:127.x.y.z]` — so
	//   the token never travels in cleartext to another machine;
	//
	// then an optional port from 1 to 65535 and an optional path. The URL must
	// not carry credentials, a query or a fragment. An invalid URL is reported
	// without repeating it, because it may hold a token.
	url!: string

	if url != _|_ if !(url =~ _tursoEncryptedUrl) if !(url =~ _tursoLoopbackUrl) {
		_invalidUrl: error("`url` must be libsql://, https:// or wss:// with a host name or address, or http:// or ws:// with a loopback host (localhost, 127.x.y.z, [::1]); an optional port from 1 to 65535 and path; no credentials, query, fragment or whitespace")
	}

	// Database authentication token. Optional: a local `sqld` may need
	// none, and cuenv then connects without one.
	token?: #InfrastructureStateToken
}

#D1State: {
	// Cloudflare account ID: the 32 lowercase hexadecimal digits shown in
	// the dashboard and by `wrangler whoami`.
	accountId!: string & =~"^[0-9a-f]{32}$"

	// D1 database ID: the lowercase UUID `wrangler d1 list` prints (not the
	// database name).
	databaseId!: string & =~"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"

	// Cloudflare API token with D1 Edit access. Required: the Cloudflare
	// API refuses every request without one.
	token!: #InfrastructureStateToken
}

// A state backend's authentication token, written like a project environment
// variable: a literal string, a #Secret resolved when the command runs, an
// interpolation of strings and secrets, or #EnvPassthrough with a `name` to
// read that variable from cuenv's own environment (a CI secret, for
// instance). Nothing is read from the environment unless it is named here.
// Integers, booleans and policies do not apply to a token. One state backend
// serves the top level and every environment, so each credential is set
// once.
//
// cuenv redacts the resolved token from all output and never passes it to a
// provider; a passthrough variable is withheld from providers under its name.
// The passthrough arm is an inline struct, not a definition, so it is closed
// explicitly. An open arm would accept extra fields.
#InfrastructureStateToken: string | #Secret | #InterpolatedEnv | close({
	cuenvPassthrough: true
	name!:            string & =~"^[A-Za-z_][A-Za-z0-9_]*$"
}) | #ScopedStateToken

// A state token with a value per environment or context (see #Scoped): the
// read-only credential as `default` and the read-write one under `apply`.
// A host passthrough is allowed in an arm.
#ScopedStateToken: {
	cuenvScopedVar: true
	default?:       #InfrastructureStateTokenValue
	[!~"^(default|value|policies|resolver|cuenv.*)$"]: #InfrastructureStateTokenValue
}

#InfrastructureStateTokenValue: string | #Secret | #InterpolatedEnv | close({
	cuenvPassthrough: true
	name!:            string & =~"^[A-Za-z_][A-Za-z0-9_]*$"
})

// Building blocks of the Turso URL contract. The Rust state store parses the
// URL independently. The schema accepts a subset of what the store accepts and
// never a URL the store rejects, so a project that evaluates here cannot fail
// later on its database address. Spellings the store reads leniently are
// refused here: zero-padded, octal, hexadecimal and shorthand IPv4 hosts
// (`010.0.0.1`, `0x7f.1`, `127.1`, `2130706433`), a host name whose last label
// starts with a digit, an empty label, a trailing dot and an IPv6 zone.
_tursoOctet:        "(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])"
_tursoPort:         "(:(6553[0-5]|655[0-2][0-9]|65[0-4][0-9]{2}|6[0-4][0-9]{3}|[1-5][0-9]{4}|[1-9][0-9]{0,3}))?"
_tursoPath:         "(/[A-Za-z0-9._~!$&'()*+,;=:@%/-]*)?"
_tursoIPv4:         "\(_tursoOctet)(\\.\(_tursoOctet)){3}"
_tursoLoopback4:    "127\\.\(_tursoOctet)\\.\(_tursoOctet)\\.\(_tursoOctet)"
_tursoGroup:        "[0-9A-Fa-f]{1,4}"
_tursoIPv6:         "((\(_tursoGroup):){7}\(_tursoGroup)|(\(_tursoGroup):){1,7}:|(\(_tursoGroup):){1,6}:\(_tursoGroup)|(\(_tursoGroup):){1,5}(:\(_tursoGroup)){1,2}|(\(_tursoGroup):){1,4}(:\(_tursoGroup)){1,3}|(\(_tursoGroup):){1,3}(:\(_tursoGroup)){1,4}|(\(_tursoGroup):){1,2}(:\(_tursoGroup)){1,5}|\(_tursoGroup):(:\(_tursoGroup)){1,6}|:((:\(_tursoGroup)){1,7}|:)|::((?i:ffff)(:0{1,4})?:)?\(_tursoIPv4)|(\(_tursoGroup):){1,4}:\(_tursoIPv4))"
_tursoLabel:        "[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?"
_tursoName:         "(\(_tursoLabel)\\.)*[A-Za-z]([A-Za-z0-9-]*[A-Za-z0-9])?"
_tursoHost:         "(\(_tursoName)|\(_tursoIPv4)|\\[\(_tursoIPv6)\\])"
_tursoLoopback:     "((?i:localhost)|\(_tursoLoopback4)|\\[::1\\]|\\[(?i:::ffff:)\(_tursoLoopback4)\\])"
_tursoEncryptedUrl: "^(?i:libsql|https|wss)://\(_tursoHost)\(_tursoPort)\(_tursoPath)$"
_tursoLoopbackUrl:  "^(?i:http|ws)://\(_tursoLoopback)\(_tursoPort)\(_tursoPath)$"

// The S3 endpoint reuses the Turso host grammar without a path.
_s3EncryptedEndpoint: "^(?i:https)://\(_tursoHost)\(_tursoPort)/?$"
_s3LoopbackEndpoint:  "^(?i:http)://((?i:localhost)|\(_tursoLoopback4)|\\[::1\\])\(_tursoPort)/?$"

#InfrastructureProvider: {
	// Registry source address: "namespace/type" or
	// "hostname[:port]/namespace/type".
	source!: string & =~"^([a-zA-Z0-9.-]+(:[0-9]{1,5})?/)?[a-zA-Z0-9-]+/[a-zA-Z0-9-]+$"

	// Exact version to install from the registry. Exactly one of `version`
	// and `path` must be set; version constraints are not supported. A
	// generated `#Provider` sets it to the version its types describe.
	version?: string & =~"^(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?(\\+[0-9A-Za-z.-]+)?$"

	// Local provider binary, absolute or relative to the project directory.
	path?: string & !=""

	// Digest of the provider schema the project's generated CUE types were
	// made from. Set by a generated `#Provider`; the engine refuses a
	// provider whose schema has a different digest.
	schemaDigest?: string & =~"^sha256:[0-9a-f]{64}$"

	// OpenPGP fingerprints (40 or 64 hex digits, spaces allowed) of the keys
	// allowed to sign the release's SHA256SUMS. By default HashiCorp's key
	// is required for `hashicorp/` providers and any key the registry lists
	// is accepted for others; set this to anchor trust in a known key.
	signingKeys?: [...string & =~"^[0-9A-Fa-f ]{40,79}$"]

	// Provider configuration block, validated by the provider's schema. A
	// generated `#Provider` types it with its `#Configuration`.
	configuration?: {...}
}

#ManagedResource: {
	// Managed resource type, for example "random_pet".
	type!: string & =~"^[a-z][a-z0-9]*(_[a-z0-9]+)+$"

	// Local provider name; defaults to the type prefix.
	provider?: #InfrastructureName

	// Resources that must be applied before this one (and destroyed after).
	dependsOn?: [...#InfrastructureName]

	// Where this declaration lives, stamped by #InfrastructureConfiguration
	// from its name. Output references are built from it.
	#address: #OutputAddress

	// Selectable provider outputs, each a concrete #OutputReference.
	// Generated provider types fill in every attribute; untyped resources
	// declare each output they read by its type, for example
	// `outputs: id: type: "string"`, or `type: "list"` for a list read with
	// #Select. Never sent to the provider.
	outputs?: [string]~(output,_): {
		cuenvOutput: {
			namespace:   #address.namespace
			name:        #address.name
			environment: #address.environment
			path:        [output]
		}
		type: #OutputType
	}

	// Resource arguments, validated by the provider's schema. A generated
	// `#Resource` types them with its `#Configuration`.
	configuration?: {...}
}

// A read-only lookup through a provider's data source schema. `dependsOn`
// names managed resources; references infer dependencies on either kind.
#DataSource: {
	#ManagedResource
}

// An ephemeral resource, opened through a provider's ephemeral resource schema
// while apply needs it. `dependsOn` names managed resources; references infer
// dependencies on either kind. Its outputs are #OutputReferences too, usable
// only at write-only arguments and in other ephemeral resources.
#EphemeralResource: {
	#ManagedResource
}

// Where a resource, data source or ephemeral resource is declared.
#OutputAddress: {
	namespace:   "resources" | "data" | "ephemeral"
	name:        string
	environment: string
}

// The type of an output: a scalar, or a list or object read with #Select.
#OutputType: "string" | "number" | "bool" | "list" | "object"

// A reference to one provider output: a concrete value cuenv replaces with
// the output's real value when it plans. Take it from a declaration's
// `outputs`, for example `infrastructure.resources.bucket.outputs.id`.
#OutputReference: {
	cuenvOutput: {
		namespace:   "resources" | "data" | "ephemeral"
		name:        string
		environment: string
		path:        [string, ...(string | int)]
	}
	type: #OutputType
}

// Values a string, number or bool argument accepts besides a literal: an
// output reference of that type, or a function computing one.
#StringExpression: (#OutputReference & {type: "string"}) | (#Select & {type: "string"}) | #Format | #Sha256 | #Base64 | #Join
#NumberExpression: (#OutputReference & {type: "number"}) | (#Select & {type: "number"})
#BoolExpression:   (#OutputReference & {type: "bool"}) | (#Select & {type: "bool"})

// Concatenate strings, numbers, bools and expressions, in place of string
// interpolation: `#Format & {parts: ["app-", infrastructure.resources.bucket.outputs.id]}`.
#Format: {
	cuenvFunction: "format"
	parts:         [...(string | number | bool | #StringExpression | #NumberExpression | #BoolExpression)]
	type:          "string"
}

// The SHA-256 digest of a string, as lowercase hex (default) or standard
// base64. `hex.Encode(sha256.Sum256(x))` becomes `#Sha256 & {of: x}`.
#Sha256: {
	cuenvFunction: "sha256"
	of:            string | #StringExpression
	encoding:      *"hex" | "base64"
	type:          "string"
}

// A string in base64: "standard" (RFC 4648, padded, the default) or "url"
// (the URL-safe alphabet, padded).
#Base64: {
	cuenvFunction: "base64"
	of:            string | #StringExpression
	encoding:      *"standard" | "url"
	type:          "string"
}

// Strings and string expressions joined with a separator. Each output it
// reads is a scalar: take list elements with #Select.
#Join: {
	cuenvFunction: "join"
	items:         [...(string | #StringExpression)]
	separator:     string
	type:          "string"
}

// A scalar inside a list or object output, in place of a selector such as
// `outputs.result[0].id`:
// `#Select & {from: infrastructure.data.groups.outputs.result, path: [0, "id"], type: "string"}`.
#Select: {
	cuenvFunction: "select"
	from:          #OutputReference & {type: "list" | "object"}
	path:          [string | int, ...(string | int)]
	type:          "string" | "number" | "bool"
}
