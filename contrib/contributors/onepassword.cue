package contributors

import "github.com/cuenv/cuenv/schema"

// #OnePassword makes the 1Password CLI (`op`) available and checks it before
// secrets are resolved. cuenv reads every 1Password secret with `op`.
// On GitHub Actions the install task runs 1password/install-cli-action; other
// providers must supply `op` themselves.
//
// Active when:
// - Pipeline environment contains 1Password secret references
//   (resolver="onepassword" or "op://" URIs)
//
// Injects tasks:
// - cuenv:contributor:1password.install: Installs `op` (GitHub Actions only)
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
		id:       "1password.install"
		label:    "Install 1Password CLI"
		priority: 19
		// Depends on cuenv like the setup task: jobs that do not install cuenv
		// (direct execution) hold no 1Password token and need no `op` either.
		dependsOn: ["cuenv.setup"]
		// 1password/install-cli-action v4.1.0
		provider: github: uses: "1password/install-cli-action@1a3160d5e9de1ae0803eaa08a88746f5ae3daa50"
	}, {
		id:       "1password.setup"
		label:    "Setup 1Password"
		priority: 20
		shell:    false
		dependsOn: ["cuenv.setup", "1password.install"]
		command: "cuenv"
		args: ["secrets", "setup", "onepassword"]
		env: OP_SERVICE_ACCOUNT_TOKEN: "${OP_SERVICE_ACCOUNT_TOKEN}"
	}]
}
