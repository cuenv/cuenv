package showcase

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
	name: "checkout-api"
}

let _t = tasks

environments: {
	staging:    {}
	production: {}
}

vars: {
	NODE_ENV: schema.#Scoped & {
		default:    "development"
		staging:    "staging"
		production: "production"
	}

	HOST: schema.#Scoped & {
		default:    "127.0.0.1"
		staging:    "staging.checkout.example.com"
		production: "checkout.example.com"
	}
	PORT: schema.#Scoped & {
		default:    "8080"
		staging:    "443"
		production: "443"
	}
	URL: schema.#Scoped & {
		default:    "http://127.0.0.1:8080"
		staging:    "https://staging.checkout.example.com"
		production: "https://checkout.example.com"
	}

	// Resolved at runtime and redacted from output. The value never lands in
	// env.cue, generated files, or your shell history.
	DATABASE_PASSWORD: schema.#Scoped & {
		staging: schema.#OnePasswordRef & {
			ref: "op://Engineering/checkout-staging-db/password"
		}
		production: schema.#OnePasswordRef & {
			ref: "op://Engineering/checkout-prod-db/password"
		}
	}
	STRIPE_API_KEY: schema.#Scoped & {
		production: schema.#AwsSecret & {
			secretId: "prod/stripe"
			jsonKey:  "api_key"
		}
	}
}

tasks: {
	// The three children run in parallel.
	check: schema.#TaskGroup & {
		type:  "group"
		lint:  schema.#Task & {command: "npm", args: ["run", "lint"]}
		types: schema.#Task & {command: "npm", args: ["run", "typecheck"]}
		test:  schema.#Task & {command: "npm", args: ["test"]}
	}

	// Waits for `check`. Cached: only re-runs when its inputs change.
	build: schema.#Task & {
		command:   "npm"
		args:      ["run", "build"]
		dependsOn: [check]
		inputs:    ["src/**", "package.json"]
		outputs:   ["dist/**"]
		cache: mode: "read-write"
		// The task receives what it names, and nothing else.
		env: {
			NODE_ENV: vars.NODE_ENV
			URL:      vars.URL
		}
	}
}

ci: {
	// Explicit opt-in: no workflow is generated without a provider.
	providers: ["github"]

	pipelines: {
		// Every pull request: run the build (and `check` before it).
		pr: {
			tasks: [_t.build]
			when: pullRequest: true
		}

		// Pushes to main: same tasks, with production secrets resolved.
		release: {
			environment: "production"
			tasks:       [_t.build]
			when: branch: "main"
		}
	}
}
