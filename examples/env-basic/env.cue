package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "env-basic"

// `vars` declares variables. Nothing in it reaches a process by itself: a
// task, `cuenv exec` command or the shell names what it needs in its own `env`.
vars: {
	// Basic Types
	DATABASE_URL: "postgres://localhost/mydb"
	DEBUG:        true
	PORT:         3000

	// Interpolation
	BASE_URL:     "https://api.example.com"
	API_ENDPOINT: "\(BASE_URL)/v1"
}

// `cuenv exec -- psql` receives these two, `cuenv env print --exec psql`
// shows them.
exec: psql: env: {
	DATABASE_URL: vars.DATABASE_URL
	PORT:         vars.PORT
}

// The interactive shell receives what `shell.env` names.
shell: env: DEBUG: vars.DEBUG

tasks: serve: schema.#Task & {
	command: "printenv"
	args: ["API_ENDPOINT", "PORT"]
	env: {
		API_ENDPOINT: vars.API_ENDPOINT
		PORT:         vars.PORT
	}
}
