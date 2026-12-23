package showcase

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
	name: "checkout-api"
}

// Names `-e` may select, and a scoped value may key.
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
}

// Pick an environment with `cuenv exec -e production -- node server.js`.
exec: node: env: {
	NODE_ENV: vars.NODE_ENV
	HOST:     vars.HOST
	PORT:     vars.PORT
	URL:      vars.URL
}
