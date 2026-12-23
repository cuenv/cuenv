package cuenvgithub

import (
	"github.com/cuenv/cuenv/schema"
	"registry.terraform.io/integrations/github:github_provider"
	github_repository "registry.terraform.io/integrations/github/resources/github_repository"
	github_repository_deploy_key "registry.terraform.io/integrations/github/resources/github_repository_deploy_key"
)

// GitHub's side of cuenv/cuenv, now that Tartan (https://code.rawkode.dev) is
// where the repository lives. GitHub keeps a read-only copy: Tartan's Mirrors
// extension pushes main and its tags there with the deploy key below, GitHub
// Actions still builds and releases from that copy, and nothing else may
// change it: no issues, no pull requests.
//
// Pull requests cannot be turned off here, because the GitHub provider has no
// argument for it yet. `cuenv task pulls.disable` does that one thing.
//
// The repository and its settings exist already. Adopt the repository once,
// before the first plan (the identifier is the repository's name):
//
//   cuenv i import repository cuenv -p infrastructure/github
//
// The plan then shows only what this file changes: issues off and the deploy
// key. Do not apply it before the key is the real one (see `_tartanMirrorKey`).
_repository: "cuenv"

// The public half of the key Tartan's Mirrors extension pushes with, the one
// named "github" in the repository's Settings on Tartan. NOT FILLED IN: the
// Tartan project has to supply it (its mirror status shows the deploy key).
// With this placeholder GitHub refuses the key, so the deploy key fails and
// the repository (which waits for it) is left alone.
_tartanMirrorKey: "REPLACE-WITH-THE-PUBLIC-KEY-OF-TARTANS-GITHUB-MIRROR"

infrastructure: {
	// The cuenv-state R2 bucket, shared with cuenv.dev and Rawkode Academy.
	// State is keyed by this CUE module and project, so it lives under
	// github.com/cuenv/cuenv/.
	state: s3: {
		bucket:   "cuenv-state"
		region:   "auto"
		endpoint: "https://0aeb879de8e3cdde5fb3d413025222ce.r2.cloudflarestorage.com"
		accessKeyId: schema.#OnePasswordRef & {ref: "op://sa.rawkode.academy/cuenv-state/username"}
		secretAccessKey: schema.#OnePasswordRef & {ref: "op://sa.rawkode.academy/cuenv-state/password"}
	}

	// The owner comes from the token's account; the repository is named in
	// full, so the provider needs nothing else.
	providers: github: github_provider.#Provider & {configuration: owner: "cuenv"}

	resources: {
		// Every setting is the one the repository has today, read from the
		// GitHub API on 2026-12-23, except `has_issues`. Issues are off
		// because Tartan has no issue tracker: file them nowhere on GitHub.
		repository: github_repository.#Resource & {
			// Lock down only once the mirror can push.
			dependsOn: ["mirror_key"]
			configuration: {
				name:         _repository
				homepage_url: "https://cuenv.dev"
				visibility:   "public"

				has_issues:      false
				has_projects:    false
				has_wiki:        false
				has_discussions: false
				has_downloads:   false

				allow_merge_commit:  true
				allow_squash_merge:  true
				allow_rebase_merge:  true
				allow_auto_merge:    true
				allow_update_branch: true

				delete_branch_on_merge:      true
				merge_commit_title:          "PR_TITLE"
				merge_commit_message:        "PR_BODY"
				squash_merge_commit_title:   "PR_TITLE"
				squash_merge_commit_message: "PR_BODY"
				web_commit_signoff_required: false

				// `cuenv i destroy` must never delete the repository: archive it.
				archive_on_destroy: true
			}
		}

		// Lets Tartan push main and tags. Read-write: the mirror pushes.
		mirror_key: github_repository_deploy_key.#Resource & {
			configuration: {
				repository: _repository
				title:      "Tartan mirror (github)"
				key:        _tartanMirrorKey
				read_only:  false
			}
		}
	}
}
