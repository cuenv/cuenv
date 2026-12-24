package cuenvgithub

import (
	"github.com/cuenv/cuenv/schema"
	"registry.terraform.io/integrations/github:github_provider"
	github_repository "registry.terraform.io/integrations/github/resources/github_repository"
	github_repository_deploy_key "registry.terraform.io/integrations/github/resources/github_repository_deploy_key"
)

// GitHub's side of cuenv/cuenv, now that Tartan is where the repository lives.
// GitHub keeps a read-only copy: Tartan's Mirrors extension pushes main and its
// tags there with the deploy key below, GitHub Actions still builds and
// releases from that copy, and nothing else may change it: no issues, no pull
// requests.
//
// Order: import the issues to Tartan, apply this project (the deploy key first,
// then the repository), let Tartan push a commit to GitHub, and only then turn
// pull requests off. The provider has no argument for pull requests yet, so
// `cuenv task pulls.disable` does that one thing, and refuses until it is given
// a commit that has reached GitHub's main.
//
// The repository and its settings exist already. Adopt the repository once,
// before the first plan: the address is the resource's type and name, the
// identifier is the repository's name, and the package is this project's.
//
//   cuenv i import github_repository.repository cuenv \
//     -p infrastructure/github --package cuenvgithub
//
// The plan then shows only what this file changes: issues off, the deploy
// key, and `archive_on_destroy` (the provider cannot read that one back, so
// the imported record lacks it until the first apply). Until that apply, a
// destroy would delete the repository instead of archiving it. It cannot
// happen: `destroy` gets no token and the provider cannot sign in on its own
// (see env.cue), so it is refused whatever state the record is in. Before the
// plan can run, put the mirror's public key in the environment (see
// `_tartanMirrorKey`).
_repository: "cuenv"

// Where the repository lives on Tartan, in one place: Tartan's renames and
// moves have no redirects at first, so a move means changing this line (and
// `cuenv sync` for anything generated from it). It only names the deploy key.
_tartanRepository: "cuenv/monorepo"
_tartanHost:       "code.rawkode.dev"

// The public key Tartan's Mirrors extension pushes with: the mirror named
// "github", shown in the repository's Settings on Tartan. Tartan keeps the key
// through a rename or move of the repository, but deleting and recreating the
// repository, uninstalling Mirrors or renaming the mirror makes a new key, and
// then the deploy key here has to change with it. There is no URL to read it
// from yet, so it is passed in:
//
//   TARTAN_MIRROR_PUBLIC_KEY='ssh-ed25519 AAAA...' \
//     cuenv i plan -p infrastructure/github --package cuenvgithub
//
// It is a secret of the command kind so that nothing runs without it: if the
// variable is empty, unset or not an SSH public key, resolving it fails and the
// command stops. cuenv shows only the exit status; the check is in the command.
// (The check was run as a shell script for an empty, unset and "null" value; a
// valid key was run through the engine against a stand-in GitHub API.)
_tartanMirrorKey: schema.#ExecSecret & {
	command: "sh"
	args: ["-c", """
		key="${TARTAN_MIRROR_PUBLIC_KEY:-}"
		case "$key" in
		ssh-* | ecdsa-* | sk-*) printf '%s' "$key" ;;
		*) echo 'TARTAN_MIRROR_PUBLIC_KEY must be the public key of the Tartan mirror named github' >&2; exit 1 ;;
		esac
		"""]
}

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

	// The provider runs with nothing from the caller's environment but what
	// env.cue passes it. Without this it would also inherit GH_TOKEN and the
	// GITHUB_APP_* variables, other ways for it to sign in to GitHub that no
	// policy governs.
	providerEnvironment: "isolated"

	// The owner is named here, so the provider needs nothing else.
	providers: github: github_provider.#Provider & {configuration: owner: "cuenv"}

	resources: {
		// Every setting is the one the repository has today, read from the
		// GitHub API on 2026-12-23, except two. `has_issues` is off: issues live
		// on Tartan (its Issues extension, with the GitHub issues imported
		// first, so import them before applying this). `description` is new, so
		// that anyone who lands on GitHub learns where the code lives.
		repository: github_repository.#Resource & {
			// Lock down only once the mirror can push.
			dependsOn: ["mirror_key"]
			configuration: {
				name:         _repository
				description:  "Read-only copy of \(_tartanHost)/\(_tartanRepository). Issues and pull requests are on Tartan."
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

				// If destroy ever does reach this resource, archive the repository
				// rather than delete it. Without this the provider deletes it;
				// GitHub's API cannot unarchive, so this is the lesser harm.
				archive_on_destroy: true
			}
		}

		// Lets Tartan push main and tags. Read-write: the mirror pushes.
		mirror_key: github_repository_deploy_key.#Resource & {
			configuration: {
				repository: _repository
				title:      "Tartan mirror of \(_tartanHost)/\(_tartanRepository)"
				key:        _tartanMirrorKey
				read_only:  false
			}
		}
	}
}
