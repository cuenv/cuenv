// The contexts and state example of docs/src/content/docs/how-to/migrate-to-1-0.md,
// as `cuenv migrate env` writes it.
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "accept"

contexts: {
	plan:  schema.#When & {infrastructure: "plan"}
	apply: schema.#When & {infrastructure: "apply|import|destroy"}
}

vars: {
	CLOUDFLARE_API_TOKEN: schema.#Scoped & {
		plan:  schema.#OnePasswordRef & {ref: "op://eng/cloudflare/read-only"}
		apply: schema.#OnePasswordRef & {ref: "op://eng/cloudflare/read-write"}
	}
}

infrastructure: state: s3: {
	bucket:   "shop-state"
	region:   "auto"
	endpoint: "https://0123456789abcdef.r2.cloudflarestorage.com"
	accessKeyId: schema.#Scoped & {
		default: schema.#OnePasswordRef & {ref: "op://eng/state/read-only-id"}
		apply:   schema.#OnePasswordRef & {ref: "op://eng/state/read-write-id"}
	}
	secretAccessKey: schema.#Scoped & {
		default: schema.#OnePasswordRef & {ref: "op://eng/state/read-only-key"}
		apply:   schema.#OnePasswordRef & {ref: "op://eng/state/read-write-key"}
	}
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
infrastructure: {
	env: {
		CLOUDFLARE_API_TOKEN: vars.CLOUDFLARE_API_TOKEN
	}
}
