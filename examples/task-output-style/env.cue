package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "task-output-style"

tasks: {
	// Printed together when the task ends, so parallel tasks never interleave.
	build: schema.#Task & {
		command:     "echo"
		args:        ["compiling"]
		hermetic:    false
		outputStyle: "buffer"
	}

	// Silent unless it fails: a CI log with forty passing tasks and one
	// failure shows only the failure.
	lint: schema.#Task & {
		command:     "echo"
		args:        ["no warnings"]
		hermetic:    false
		outputStyle: "onFailure"
	}

	// Streams as it runs, the default.
	test: schema.#Task & {
		command:  "echo"
		args:     ["running tests"]
		hermetic: false
	}
}
