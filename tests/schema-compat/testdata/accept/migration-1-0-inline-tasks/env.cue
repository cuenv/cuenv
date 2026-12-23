// The inline pipeline task example of docs/src/content/docs/how-to/migrate-to-1-0.md,
// as `cuenv migrate env` writes it after the task is named in the project.
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

let _t = tasks

name: "accept"

vars: {
	DEPLOY_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/deploy/token"}
}

tasks: {
	build: schema.#Task & {
		command: "bun"
		args:    ["run", "build"]
	}
	deploy: schema.#Task & {
		command:   "wrangler"
		args:      ["deploy"]
		dependsOn: [build]
	}
}

ci: {
	providers: ["github"]
	pipelines: release: {
		when: branch: "main"
		tasks: [
			_t.build,
			_t.deploy,
		]
	}
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
tasks: {
	build: env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN
	}
	deploy: env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN
	}
}
shell: {
	env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN
	}
}
