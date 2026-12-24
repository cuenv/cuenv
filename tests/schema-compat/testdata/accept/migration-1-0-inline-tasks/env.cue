// The inline pipeline task example of docs/src/content/docs/how-to/migrate-to-1-0.md,
// as `cuenv migrate env` leaves it once the inline task pulls its own variable.
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

let _t = tasks

name: "accept"

vars: {
	DEPLOY_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/deploy/token"}
}

tasks: build: schema.#Task & {
	command: "bun"
	args:    ["run", "build"]
}

ci: {
	providers: ["github"]
	pipelines: release: {
		when: branch: "main"
		tasks: [
			_t.build,
			schema.#Task & {
				description: "deploy"
				command:     "wrangler"
				args:        ["deploy"]
				env: DEPLOY_TOKEN: vars.DEPLOY_TOKEN
				dependsOn: [_t.build]
			},
		]
	}
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
tasks: {
	build: env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN
	}
}
shell: {
	env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN
	}
}
