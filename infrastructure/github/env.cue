package cuenvgithub

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "cuenv-github-infrastructure"

env: {
	// GitHub's side of cuenv/cuenv. The provider reads GITHUB_TOKEN, which
	// must be able to administer the repository (settings and deploy keys).
	// Infrastructure commands get it from the `gh` login of whoever runs
	// them, so no token is stored anywhere. The policy lets only plan, apply
	// and import read it: tasks and `exec` never see it, and neither does
	// `destroy`. A variable the policy denies is removed before any secret is
	// resolved and from the environment the provider inherits, so
	// `cuenv i destroy` reaches GitHub without a token and cannot touch this
	// repository, whatever `gh` is logged in as. Remove "destroy" from this
	// list only to tear the repository down on purpose.
	GITHUB_TOKEN: {
		value: schema.#ExecSecret & {command: "gh", args: ["auth", "token"]}
		policies: [{allowInfrastructure: ["plan", "apply", "import"]}]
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
	// not part of `infrastructure`. It goes off LAST: after the mirror key is
	// on GitHub, the apply has run, and a commit from Tartan has reached
	// GitHub's main. Give that commit's full id, so this cannot run early:
	//
	//   TARTAN_MIRRORED_COMMIT=<sha> cuenv task pulls.disable
	disable: schema.#Task & {
		hermetic: false
		script: """
			#!/usr/bin/env bash
			set -euo pipefail
			sha="${TARTAN_MIRRORED_COMMIT:-}"
			if ! [[ "$sha" =~ ^[0-9a-f]{40}$ ]]; then
				echo "set TARTAN_MIRRORED_COMMIT to the full id of a commit Tartan pushed to GitHub's main" >&2
				exit 1
			fi
			status=$(gh api "repos/cuenv/cuenv/compare/$sha...main" --jq .status)
			if [ "$status" != "identical" ] && [ "$status" != "ahead" ]; then
				echo "$sha is not on GitHub's main (compare says: $status): the mirror has not delivered it" >&2
				exit 1
			fi
			gh api --method PATCH repos/cuenv/cuenv -F has_pull_requests=false --silent
			echo "pull requests are off on GitHub"
			"""
	}
}
