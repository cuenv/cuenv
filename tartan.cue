package tartan

// How Tartan hosts this repository.

image: "assets/icon.svg"

// Issues, each with a `type`: the same four as the rest of the forge.
extensions: "issues.tartan.rawkode.academy": {
	id:      "issues.tartan.rawkode.academy"
	version: "0.13.0"
	settings: properties: {
		type: {
			name:    "type"
			kind:    "select"
			label:   "Type"
			options: ["idea", "feature", "bug", "task"]
			labels: {
				idea:    "Idea"
				feature: "Feature"
				bug:     "Bug"
				task:    "Task"
			}
		}
		// The labels used by the issues on GitHub. An import leaves out all of an issue's labels
		// when one of them isn't an option here.
		labels: {
			name:    "labels"
			kind:    "multiselect"
			label:   "Labels"
			options: ["bug", "documentation", "enhancement", "Possible security concern"]
		}
	}
}

// Pull requests land branches on main, and nothing else moves it: a push is refused. People who
// administer the forge may still push, so that a mistake here can be fixed. Fast-forward keeps
// commits as they are, for catching up with ones that were merged on GitHub. Required `checks`
// stay unset until tartan/monorepo PR #15 allowlists this repository for native CI.
extensions: "pulls.tartan.rawkode.academy": {
	version: "0.6.0"
	settings: {
		protected:  ["main"]
		strategies: ["rebase", "squash", "fast_forward"]
	}
}

// Builds shows every run of this repository's Tartan CI pipelines, and reports failing scheduled
// runs (advisories, fuzz) to Issues.
extensions: "cuenv-build.tartan.rawkode.academy": {
	version: "0.8.0"
	settings: scheduleIssues: true
}

// Reviews follows branch tips; Delivery follows Issues and Reviews. No approval rules are set
// here so pushes and pull requests proceed normally.
extensions: "reviews.tartan.rawkode.academy": {
	version:  "0.2.0"
	settings: {}
}
extensions: "delivery.tartan.rawkode.academy": {
	version:  "0.1.3"
	settings: {}
}

// Releases use bare semver tags (e.g. `0.94.0`), with no `v` prefix.
extensions: "releases.tartan.rawkode.academy": {
	version: "0.2.0"
	settings: tag: "{version}"
}

// Secretless egress environments for Tartan pipelines that fetch outside the default allowlist.
extensions: "environments.tartan.rawkode.academy": {
	version: "0.3.0"
	settings: environments: {
		"sync-check": {
			branches: ["*"]
			hosts: [
				"cuenv.cachix.org",
				"registry.terraform.io",
				"releases.hashicorp.com",
				"proxy.golang.org",
				"sum.golang.org",
				"storage.googleapis.com",
			]
		}
		fuzz: hosts: ["sh.rustup.rs"]
	}
}

// Architecture decision records live under docs/src/content/docs/decisions/adrs and use
// `approvers:` rather than MADR's `decision-makers:`.
extensions: "adr.tartan.rawkode.academy": {
	version: "0.1.0"
	settings: {
		path:         "docs/src/content/docs/decisions/adrs"
		requireOwner: false
	}
}

// Main, and the tags on it, are copied to GitHub after every push. Not forced: when GitHub's main
// has commits this one lacks, the copy is refused and reported, never overwritten. The deploy key
// is in the repository's Settings. It goes by the name "github", so keep that.
extensions: "mirrors.tartan.rawkode.academy": {
	version: "0.2.0"
	settings: mirrors: github: {
		url:  "git@github.com:cuenv/cuenv.git"
		push: "fast-forward"
	}
}
