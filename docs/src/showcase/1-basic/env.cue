package showcase

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
	name: "checkout-api"
}

// `vars` declares variables. Nothing in it reaches a process by itself:
// `cuenv exec`, a task or the shell names what it needs.
vars: {
	// Only these values are accepted. A typo like "prodction" fails
	// evaluation instead of surfacing at 2am.
	NODE_ENV: "development" | "staging" | "production" | *"development"

	HOST: "127.0.0.1"
	PORT: "8080"

	// Interpolation: derived from the values above.
	URL: "http://\(HOST):\(PORT)"
}

// `cuenv exec -- node server.js` receives these four.
exec: node: env: {
	NODE_ENV: vars.NODE_ENV
	HOST:     vars.HOST
	PORT:     vars.PORT
	URL:      vars.URL
}
