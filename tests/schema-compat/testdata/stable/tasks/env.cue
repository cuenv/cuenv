package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "tasks"

let _t = tasks

tasks: {
	build: schema.#Task & {
		command:     "cargo"
		args: ["build", "--release"]
		description: "Build the binary"
		labels: ["build"]
		inputs: ["Cargo.toml", "src/**"]
		outputs: ["target/release/app"]
		env: RUST_LOG: "info"
		timeout: "30m"
		retry: {attempts: 2, delay: "5s"}
		cache: mode: "read-write"
	}
	test: schema.#Task & {
		command:   "cargo"
		args: ["test"]
		dependsOn: [_t.build]
		continueOnError: false
	}
	lint: schema.#Task & {
		scriptShell: "bash"
		params: {
			positional: [{description: "Files to lint", required: false}]
			fix: {description: "Fix what can be fixed", type: "bool", short: "f"}
		}
		script: """
			set -eu
			echo lint
			"""
	}
	deploy: schema.#Task & {
		command:   "echo"
		args: ["deploy"]
		hermetic:  false
		dependsOn: [_t.checks]
	}

	// A group runs its members in parallel, or one after another.
	checks: schema.#TaskGroup & {
		type:           "group"
		maxConcurrency: 2
		fmt:            schema.#Task & {command: "echo", args: ["fmt"], hermetic: false}
		clippy:         schema.#Task & {command: "echo", args: ["clippy"], hermetic: false}
	}

	// A sequence is a list of tasks, or of other sequences.
	release: [_t.build, _t.test, _t.deploy]
}
