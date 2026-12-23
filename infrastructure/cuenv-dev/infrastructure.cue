package cuenvdev

import (
	"github.com/cuenv/cuenv/schema"
	"registry.terraform.io/cloudflare/cloudflare:cloudflare_provider"
	workers_custom_domain "registry.terraform.io/cloudflare/cloudflare/resources/cloudflare_workers_custom_domain"
)

// What serves cuenv.dev. The Worker's code is deployed by `docs.deploy`
// (wrangler uploads the static assets, which Terraform has no resource for);
// this project owns the Workers custom domain that routes the zone apex to
// that Worker. The apex's proxied AAAA record (100::) is created and owned by
// the custom domain, so it is not declared here.
//
// The zone and the custom domain already exist. Adopt the domain once:
//
//   cuenv i import domain d1b2e23fa5bfa710c9a4e7a51f6dfb034df757dc \
//     -p infrastructure/cuenv-dev
//
// (`cuenv i plan` then reports no changes.)
_account: vars.CLOUDFLARE_ACCOUNT_ID

infrastructure: {
	// What the providers and state commands receive from `vars`.
	env: {
		CLOUDFLARE_ACCOUNT_ID: vars.CLOUDFLARE_ACCOUNT_ID
		CLOUDFLARE_API_TOKEN:  vars.CLOUDFLARE_API_TOKEN
	}

	// The cuenv-state R2 bucket, shared with Rawkode Academy. State is keyed
	// by this CUE module and project, so it lives under
	// github.com/cuenv/cuenv/.
	state: s3: {
		bucket:   "cuenv-state"
		region:   "auto"
		endpoint: "https://0aeb879de8e3cdde5fb3d413025222ce.r2.cloudflarestorage.com"
		accessKeyId: schema.#OnePasswordRef & {ref: "op://sa.rawkode.academy/cuenv-state/username"}
		secretAccessKey: schema.#OnePasswordRef & {ref: "op://sa.rawkode.academy/cuenv-state/password"}
	}

	providers: cloudflare: cloudflare_provider.#Provider

	resources: domain: workers_custom_domain.#Resource & {
		configuration: {
			account_id:  _account
			hostname:    "cuenv.dev"
			service:     "cuenv-website"
			zone_id:     "d806b0b992c723b6f32582f482b68123"
			environment: "production"
		}
	}
}
