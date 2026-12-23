package cuenvgithub

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "cuenv-github-infrastructure"

env: {
	// GitHub's side of cuenv/cuenv. The provider reads GITHUB_TOKEN, which
	// must be able to administer the repository (settings and deploy keys).
	// Infrastructure commands get it from the `gh` login of whoever runs
	// them, so no token is stored anywhere. The policy lets only those
	// commands read it: tasks and `exec` never see it.
	GITHUB_TOKEN: {
		value: schema.#ExecSecret & {command: "gh", args: ["auth", "token"]}
		policies: [{allowInfrastructure: ["plan", "apply", "import", "destroy", "state-list", "state-pull", "unlock"]}]
	}
}

tasks: pulls: {
	type: "group"

	// Fails while GitHub still takes pull requests. Reads public repository
	// data, so it needs no administrator token.
	check: schema.#Task & {
		hermetic: false
		script: """
			#!/usr/bin/env bash
			set -euo pipefail
			if [ "$(gh api repos/cuenv/cuenv --jq .has_pull_requests)" = "false" ]; then
				echo "pull requests are off on GitHub"
			else
				echo "pull requests are still on for cuenv/cuenv on GitHub: run 'cuenv task pulls.disable'" >&2
				exit 1
			fi
			"""
	}

	// The GitHub Terraform provider has no `has_pull_requests` argument yet
	// (integrations/terraform-provider-github#3198), so this one setting is
	// not part of `infrastructure`. Run it once, after the deploy key works.
	disable: schema.#Task & {
		hermetic: false
		script: """
			#!/usr/bin/env bash
			set -euo pipefail
			gh api --method PATCH repos/cuenv/cuenv -F has_pull_requests=false --silent
			echo "pull requests are off on GitHub"
			"""
	}
}
