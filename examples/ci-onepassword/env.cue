package examples

import (
	"github.com/cuenv/cuenv/schema"
	c "github.com/cuenv/cuenv/contrib/contributors"
)

schema.#Project

let _t = tasks

name: "ci-onepassword"

// 1Password secret references that exist only in production.
// A task that pulls them triggers the OnePasswordContributor to inject
// setup steps.
environments: production: {}

vars: {
	API_TOKEN: schema.#Scoped & {production: schema.#OnePasswordRef & {ref: "op://vault/api/token"}}
	DEPLOY_KEY: schema.#Scoped & {production: schema.#OnePasswordRef & {ref: "op://vault/deploy/key"}}
}

tasks: {
	deploy: schema.#Task & {
		command: "echo"
		args: ["Deploying with secrets from 1Password"]
		inputs: ["env.cue"]
		env: {
			API_TOKEN:  vars.API_TOKEN
			DEPLOY_KEY: vars.DEPLOY_KEY
		}
	}
}

ci: {
	providers: ["github"]
	contributors: [c.#Cuenv, c.#OnePassword]
	pipelines: {
		deploy: {
			environment: "production"
			tasks: [_t.deploy]
			when: branch: "main"
		}
	}
}
