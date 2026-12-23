package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

let _t = tasks

name: "ci-infisical"

// Infisical REST API secret references that exist only in production.
// A task that pulls them triggers the Infisical contributor to inject
// setup/preflight steps.
environments: production: {}

vars: {
	API_TOKEN: schema.#Scoped & {
		production: schema.#InfisicalSecret & {
			projectId:   "00000000-0000-0000-0000-000000000000"
			environment: "prod"
			secretName:  "API_TOKEN"
		}
	}
	DEPLOY_KEY: schema.#Scoped & {
		production: schema.#InfisicalSecret & {
			projectId:   "00000000-0000-0000-0000-000000000000"
			environment: "prod"
			secretName:  "DEPLOY_KEY"
			secretPath:  "/deploy"
		}
	}
}

tasks: deploy: schema.#Task & {
	command: "echo"
	args:    ["Deploying with secrets from Infisical"]
	inputs:  ["env.cue"]
	env: {
		API_TOKEN:  vars.API_TOKEN
		DEPLOY_KEY: vars.DEPLOY_KEY
	}
}

ci: pipelines: deploy: {
	environment: "production"
	tasks:       [_t.deploy]
	when: branch: "main"
}
