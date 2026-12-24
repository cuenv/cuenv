package showcase

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
	name: "checkout-api"
}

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

// A secret reaches only the consumers that name it.
exec: node: env: {
	NODE_ENV:          vars.NODE_ENV
	HOST:              vars.HOST
	PORT:              vars.PORT
	URL:               vars.URL
	DATABASE_PASSWORD: vars.DATABASE_PASSWORD
	STRIPE_API_KEY:    vars.STRIPE_API_KEY
}
