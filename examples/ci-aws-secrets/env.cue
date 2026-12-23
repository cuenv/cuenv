package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

let _t = tasks

name: "ci-aws-secrets"

// AWS Secrets Manager references that exist only in production.
// The runtime resolver uses the AWS CLI's standard credential chain.
environments: production: {}

vars: {
	API_TOKEN: schema.#Scoped & {
		production: schema.#AwsSecret & {
			secretId: "prod/api-token"
		}
	}
	DATABASE_PASSWORD: schema.#Scoped & {
		production: schema.#AwsSecret & {
			secretId: "prod/database"
			jsonKey:  "password"
		}
	}
}

tasks: deploy: schema.#Task & {
	command: "echo"
	args:    ["Deploying with secrets from AWS Secrets Manager"]
	inputs:  ["env.cue"]
	env: {
		API_TOKEN:         vars.API_TOKEN
		DATABASE_PASSWORD: vars.DATABASE_PASSWORD
	}
}

ci: pipelines: deploy: {
	environment: "production"
	tasks:       [_t.deploy]
	when: branch: "main"
}
