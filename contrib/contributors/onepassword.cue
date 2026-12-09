package contributors

import "github.com/cuenv/cuenv/schema"

// #OnePassword checks that the 1Password CLI (`op`) is available for secret
// resolution; cuenv reads 1Password secrets through `op`, so the runner must
// have it installed.
//
// Active when:
// - Pipeline environment contains 1Password secret references
//   (resolver="onepassword" or "op://" URIs)
//
// Injects tasks:
// - cuenv:contributor:1password.setup: Fails early when `op` is not installed
//
// Usage:
//
//	import "github.com/cuenv/cuenv/contrib/contributors"
//
//	ci: contributors: [contributors.#OnePassword]
#OnePassword: schema.#Contributor & {
	id: "1password"
	when: secretsProvider: ["onepassword"]
	tasks: [{
		id:       "1password.setup"
		label:    "Setup 1Password"
		priority: 20
		shell:    false
		dependsOn: ["cuenv.setup"]
		command: "cuenv"
		args: ["secrets", "setup", "onepassword"]
		env: OP_SERVICE_ACCOUNT_TOKEN: "${OP_SERVICE_ACCOUNT_TOKEN}"
	}]
}
