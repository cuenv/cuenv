package tartan

// How Tartan hosts this repository.

// Pull requests land branches on main, and nothing else moves it: a push is refused. People who
// administer the forge may still push, so that a mistake here can be fixed. Fast-forward keeps
// commits as they are, for catching up with ones that were merged on GitHub.
extensions: "pulls.tartan.rawkode.academy": {
	version: "0.3.0"
	settings: {
		protected: ["main"]
		strategies: ["rebase", "squash", "fast_forward"]
	}
}

// Main, and the tags on it, are copied to GitHub after every push. Not forced: when GitHub's main
// has commits this one lacks, the copy is refused and reported, never overwritten. The deploy key
// is in the repository's Settings. It goes by the name "github", so keep that.
extensions: "mirrors.tartan.rawkode.academy": {
	version: "0.1.0"
	settings: mirrors: github: {
		url:  "git@github.com:cuenv/cuenv.git"
		push: "fast-forward"
	}
}
