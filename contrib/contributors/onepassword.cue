package contributors

import "github.com/cuenv/cuenv/schema"

// #OnePassword checks the 1Password CLI (`op`) before secrets are resolved. It
// installs nothing: the runner must already provide `op`.
//
// Active when:
// - Pipeline environment contains 1Password secret references
//   (resolver="onepassword" or "op://" URIs)
//
// Injects tasks:
// - cuenv:contributor:1password.setup: Checks that `op` is installed and, with
//   OP_SERVICE_ACCOUNT_TOKEN, that the token works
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
