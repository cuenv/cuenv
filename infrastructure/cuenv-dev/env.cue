package cuenvdev

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "cuenv-dev-infrastructure"

env: {
	CLOUDFLARE_ACCOUNT_ID: "0aeb879de8e3cdde5fb3d413025222ce"

	environment: production: {
		// The same Cloudflare token the docs deploy uses, widened for the
		// Workers custom domain and DNS. Only infrastructure commands read
		// it here; the docs tasks keep their own allowlist in the root env.cue.
		CLOUDFLARE_API_TOKEN: {
			value: schema.#OnePasswordRef & {ref: "op://cuenv-github/cloudflare/password"}
			policies: [{allowInfrastructure: ["plan", "apply", "import", "destroy", "state-list", "state-pull", "unlock"]}]
		}
	}
}
