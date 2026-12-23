package cuenvdev

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "cuenv-dev-infrastructure"

environments: production: {}

vars: {
	CLOUDFLARE_ACCOUNT_ID: "0aeb879de8e3cdde5fb3d413025222ce"

	// The same Cloudflare token the docs deploy uses, widened for the
	// Workers custom domain and DNS. Only the infrastructure engine pulls it
	// here; the docs tasks pull theirs in the root env.cue.
	CLOUDFLARE_API_TOKEN: schema.#Scoped & {
		production: schema.#OnePasswordRef & {ref: "op://cuenv-github/cloudflare/password"}
	}
}
