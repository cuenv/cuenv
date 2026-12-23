package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "task-basic"

vars: {
	NAME: "Jack O'Neill"
}

// `cuenv exec -- printenv NAME` receives what `exec.printenv` names.
exec: printenv: env: NAME: vars.NAME

tasks: {
	// Simple Task with explicit #Task type
	interpolate: schema.#Task & {
		command: "echo"
		args: ["Hello ", vars.NAME, "!"]
	}

	propagate: schema.#Task & {
		command: "printenv"
		// Good test-case to ensure the variable the task pulls is available
		// at execution.
		args: ["NAME"]
		env: NAME: vars.NAME
	}

	// Task Sequence - steps run in order
	greetAll: schema.#TaskSequence & [
		schema.#Task & {
			command: "echo"
			args: ["Hello 1 ", vars.NAME, "!"]
		},
		schema.#Task & {
			command: "echo"
			args: ["Hello 2 ", vars.NAME, "!"]
		},
	]

	// Task Group - children run in parallel
	greetIndividual: schema.#TaskGroup & {
		type: "group"
		jack: schema.#Task & {
			command: "echo"
			args: ["Hello Jack"]
		}
		tealc: schema.#Task & {
			command: "echo"
			args: ["Hello Teal'c"]
		}
	}

	// Script task with an explicit scriptShell
	shellExample: schema.#Task & {
		script: """
			echo "Hello from Bash"
			"""
		scriptShell: "bash"
		shellOptions: {
			errexit: true
		}
	}
}
