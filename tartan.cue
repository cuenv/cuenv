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

// Every branch and tag pushed to Tartan is pushed on to GitHub with a deploy key Tartan makes.
// Not forced: a branch GitHub has moved past is reported as diverged, never overwritten.
mirrors: github: url: "git@github.com:cuenv/cuenv.git"
