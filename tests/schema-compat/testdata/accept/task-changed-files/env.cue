package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "task-changed-files"

tasks: {
	// The files a run changed, among the task's inputs and matching the filter.
	lint: schema.#Task & {
		command: "eslint"
		inputs: ["src/**/*.ts"]
		args: ["--max-warnings=0", schema.#ChangedFiles & {filter: ["src/**/*.ts"]}]
	}
	// Without a filter every changed input is listed.
	format: schema.#Task & {
		command: "prettier"
		inputs: ["src/**/*", "README.md"]
		args: ["--write", schema.#ChangedFiles]
	}
}
