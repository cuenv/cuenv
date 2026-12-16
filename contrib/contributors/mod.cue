// Package contributors provides built-in contributors for CI pipelines.
//
// Contributors inject tasks into the DAG based on activation conditions.
// The ContributorEngine applies these contributors before task execution,
// both for CLI (`cuenv task`) and CI (`cuenv ci`) paths.
//
// Workspace Contributors (auto-detect from lockfiles):
//   - #BunWorkspace: Installs Bun dependencies (auto-detects bun.lock)
//   - #NpmWorkspace: Installs npm dependencies (auto-detects package-lock.json)
//
// Runtime Contributors:
//   - #Nix: Installs upstream Nix
//   - #Cuenv: Installs or builds cuenv (multiple modes: release, git, nix, homebrew)
//   - #OnePassword: Installs (GitHub) and checks the 1Password `op` CLI and service account token
//   - #Infisical: Validates Infisical REST API credentials for secret resolution
//
// Opt-in Contributors (not in #DefaultContributors):
//   - #InfisicalOidc: Exports a GitHub OIDC token so cuenv logs in to Infisical
//   - #InfisicalSecretsAction: Runs Infisical/secrets-action with OIDC
//
// GitHub-Specific Contributors:
//   - #Cachix: Configures Cachix for Nix binary caching
//   - #Hestia: Configures Hestia for GitHub Actions-backed Nix binary caching
//   - #NamespaceCache: Configures Namespace nscloud-cache for Nix store caching
//   - #GhModels: Installs GitHub Models CLI extension
//   - #TrustedPublishing: Enables OIDC-based crates.io authentication
//   - #CueRegistryTrustedPublishing: Enables OIDC-based CUE Registry authentication
//
// Usage:
//
//	import "github.com/cuenv/cuenv/contrib/contributors"
//
//	ci: contributors: [
//	    contributors.#Nix,
//	    contributors.#Cuenv,
//	    contributors.#BunWorkspace,
//	    contributors.#NpmWorkspace,
//	    contributors.#OnePassword,
//	    contributors.#Infisical,
//	    contributors.#Cachix,
//	    contributors.#Hestia,
//	    contributors.#NamespaceCache,
//	    contributors.#GhModels,
//	    contributors.#TrustedPublishing,
//	]
//
// Or use the default set:
//
//	ci: contributors: contributors.#DefaultContributors
package contributors

import (
	"list"

	"github.com/cuenv/cuenv/schema"
)

// #WorkspaceContributors contains workspace-related contributors.
// These detect package managers from lockfiles and inject install tasks.
#WorkspaceContributors: [...schema.#Contributor] & [
	#BunWorkspace,
	#NpmWorkspace,
]

// #CoreContributors contains the core (provider-agnostic) contributors.
// These are always evaluated regardless of the CI provider.
#CoreContributors: [...schema.#Contributor] & [
	#Nix,
	#Cuenv,
	#OnePassword,
	#Infisical,
]

// #GitHubContributors contains GitHub-specific contributors.
// These are only evaluated when using GitHub Actions as the CI provider.
#GitHubContributors: [...schema.#Contributor] & [
	#Cachix,
	#Hestia,
	#NamespaceCache,
	#GhModels,
	#TrustedPublishing,
	#CueRegistryTrustedPublishing,
]

// #DefaultContributors contains all default contributors.
// Combines workspace, core, and GitHub-specific contributors.
#DefaultContributors: [...schema.#Contributor] & list.Concat([#WorkspaceContributors, #CoreContributors, #GitHubContributors])
