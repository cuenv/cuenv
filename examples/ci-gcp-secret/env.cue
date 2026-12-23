package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

let _t = tasks

name: "ci-gcp-secret"

// Google Cloud Secret Manager references that exist only in production.
environments: production: {}

vars: {
	API_TOKEN: schema.#Scoped & {
		production: schema.#GcpSecret & {
			project: "my-gcp-project"
			secret:  "api-token"
		}
	}
	DEPLOY_KEY: schema.#Scoped & {
		production: schema.#GcpSecret & {
			project: "my-gcp-project"
			secret:  "deploy-key"
			version: "5"
		}
	}
}

tasks: deploy: schema.#Task & {
	command: "echo"
	args:    ["Deploying with secrets from Google Cloud Secret Manager"]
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
