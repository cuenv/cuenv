package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "hook"

// Variables of the project. The shell receives the ones it names in `shell`
// after the hooks complete; a task receives the ones it names in its own `env`.
vars: {
	CUENV_TEST:   "loaded_successfully"
	API_ENDPOINT: "http://localhost:8080/api"
	DEBUG_MODE:   "true"
	PROJECT_NAME: "hook-example"
}

shell: env: {
	CUENV_TEST:   vars.CUENV_TEST
	API_ENDPOINT: vars.API_ENDPOINT
	DEBUG_MODE:   vars.DEBUG_MODE
	PROJECT_NAME: vars.PROJECT_NAME
}

// Hooks to execute when entering this directory
hooks: onEnter: notify: { command: "echo", args: ["Environment configured"] }

// Task definitions for the environment
tasks: {
	verify_env: schema.#Task & {
		command: "sh"
		args: ["-c", "echo CUENV_TEST=$CUENV_TEST API_ENDPOINT=$API_ENDPOINT"]
		env: {
			CUENV_TEST:   vars.CUENV_TEST
			API_ENDPOINT: vars.API_ENDPOINT
		}
	}

	show_env: schema.#Task & {
		command: "sh"
		args: ["-c", "env | grep CUENV"]
		env: CUENV_TEST: vars.CUENV_TEST
	}
}
