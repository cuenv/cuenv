// The context and environment example of docs/src/content/docs/how-to/migrate-to-1-0.md,
// as `cuenv migrate env` writes it.
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "accept"

contexts: {
	plan:   schema.#When & {infrastructure: "plan"}
	deploy: schema.#When & {infrastructure: null}
}

vars: {
	DEPLOY_TOKEN: schema.#Scoped & {
		plan: schema.#OnePasswordRef & {ref: "op://eng/deploy/read-only"}
	}
	DEPLOY_TOKEN_DEPLOY: schema.#Scoped & {
		production: schema.#OnePasswordRef & {ref: "op://eng/deploy/production"}
	}
}
environments: {production: {}}

tasks: ship: schema.#Task & {
	command: "wrangler"
	args:    ["deploy"]
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
tasks: {
	ship: env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN_DEPLOY
	}
}
shell: {
	env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN_DEPLOY
	}
}
