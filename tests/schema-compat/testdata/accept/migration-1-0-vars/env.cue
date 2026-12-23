// The "after" example of docs/src/content/docs/how-to/migrate-to-1-0.md, as
// `cuenv migrate env` writes it.
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "accept"

vars: {
	NPM_REGISTRY: "https://registry.npmjs.org"
	API_URL: schema.#Scoped & {
		default:    "http://localhost:3000"
		production: "https://api.shop.dev"
	}
	NPM_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/npm/token"}
}
environments: {production: {}}

tasks: {
	build: schema.#Task & {
		command: "bun"
		args:    ["run", "build"]
	}
	publish: schema.#Task & {
		command:   "npm"
		args:      ["publish"]
		dependsOn: [build]
	}
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
let _pulls1 = {
	API_URL:      vars.API_URL
	NPM_REGISTRY: vars.NPM_REGISTRY
}
tasks: {
	build: env: _pulls1
	publish: env: {
		API_URL:      vars.API_URL
		NPM_REGISTRY: vars.NPM_REGISTRY
		NPM_TOKEN:    vars.NPM_TOKEN
	}
}
shell: {
	env: _pulls1
}
