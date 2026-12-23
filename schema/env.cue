package schema

// Part of an interpolated environment variable.
// Can be a literal string or a secret that needs runtime resolution.
#EnvPart: string | #Secret

// Interpolated environment variable (array of parts).
// Parts are concatenated at runtime after resolving any secrets.
#InterpolatedEnv: [...#EnvPart]

// Host environment variable passthrough for task environments.
// HOME cannot be passed through explicitly; set hermetic to false to inherit
// the caller's environment, including HOME.
// Forwards a host process env var into the task environment.
// The optional `name` field specifies which host var to read;
// when omitted the Rust executor uses the env map key.
#EnvPassthrough: {
	cuenvPassthrough: true
	name?:            string & !~"(?i)^HOME$"
	// A passthrough is not a scoped value: without this, adding the marker
	// of #Scoped would let it unify with both.
	cuenvScopedVar?: _|_
}

// What a consumer's `env` entry may hold: a value of its own, a secret, a
// host passthrough, or a #Scoped value. Most entries pull a variable of `vars`
// by name, `NAME: vars.NAME`.
#EnvironmentVariable: string | int | bool | #Secret | #InterpolatedEnv | #EnvPassthrough | #Scoped
