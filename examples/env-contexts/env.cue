package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "env-contexts"

// A context is a filter over an invocation. cuenv decides which contexts are
// active each time it resolves an environment. A string is a regular
// expression that must match the whole value.
contexts: {
	plan: schema.#When & {infrastructure: "plan"}
	apply: schema.#When & {infrastructure: "apply|import|destroy"}
	local: schema.#When & {ci: null}
}

// A scoped value has a `default` and a value for each environment or context
// that differs. A key that is not a declared environment or context fails
// `cue export`.
environments: production: {}

vars: {
	REGION: "eu-west-1"

	// The same name carries a different value for each context.
	API_TOKEN: schema.#Scoped & {
		plan:  "read-only"
		apply: "read-write"
	}
	EDITOR_HINT: schema.#Scoped & {
		local: "running on a workstation"
	}
	DEPLOY_HOST: schema.#Scoped & {
		default:    "localhost"
		production: "deploy.example.com"
	}
}

// What the infrastructure engine receives; `cuenv infrastructure plan` gets
// the read-only token, `apply` the read-write one.
infrastructure: {
	state: turso: url: "http://127.0.0.1:8080"
	env: {
		REGION:    vars.REGION
		API_TOKEN: vars.API_TOKEN
	}
}

shell: env: EDITOR_HINT: vars.EDITOR_HINT

tasks: {
	build: schema.#Task & {
		command: "sh"
		args: ["-c", "echo build sees DEPLOY_HOST=${DEPLOY_HOST:-unset}"]
	}
	"deploy": schema.#Task & {
		command: "sh"
		args: ["-c", "echo deploy sees DEPLOY_HOST=${DEPLOY_HOST:-unset}"]
		env: DEPLOY_HOST: vars.DEPLOY_HOST
		dependsOn: [build]
	}
}
