package schema

// =============================================================================
// Scoped values: one variable, one value per environment or context
// =============================================================================
//
// `vars` is a dictionary. Nothing in it reaches a process by itself: a task,
// script, service, `exec` command, `shell` or the infrastructure engine names
// what it needs in its own `env`, `NPM_TOKEN: vars.NPM_TOKEN`.
//
// A variable with different values for different environments is a #Scoped
// value with a `default` and specifics. A key names a declared environment
// (`environments`) or a context (`contexts`); `-e NAME` and the active
// contexts choose the value at run time:
//
//	vars: API_URL: schema.#Scoped & {
//		default:    "http://localhost:3000"
//		production: "https://api.example.com"
//	}
//
// The value is the one under the active context's key, else the one under the
// selected environment's key, else `default`. A value with none of them is not
// delivered, so a variable that exists only in production needs no `default`.
// Two active contexts that both have a key are an error, as they are for
// `env.context` today.
//
// The `cuenvScopedVar` field marks the struct; it keeps #Scoped from also
// matching the open #Secret type in the #EnvironmentVariable disjunction.

// What a #Scoped key may hold. A #Scoped does not nest. A host passthrough is
// accepted for the fields that read one (state credentials); `vars` rejects
// it when cuenv loads the project.
#ScopedValue: string | int | bool | #Secret | #InterpolatedEnv | #EnvPassthrough

#Scoped: {
	cuenvScopedVar: true
	default?:       #ScopedValue
	// The fields that make a struct a secret (`resolver`), an environment
	// variable with policies (`value`, `policies`), a host passthrough or an
	// output reference (`cuenv...`) are not keys: such a struct is not a
	// scoped value, and must not unify with this type.
	[!~"^(default|value|policies|resolver|cuenv.*)$"]: #ScopedValue
}

// What `vars` holds.
#Var: #ScopedValue | #Scoped
