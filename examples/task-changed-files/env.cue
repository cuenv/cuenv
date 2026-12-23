package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "task-changed-files"

// A task can take the files a run changed as its arguments, one argument per
// file, so a tool that judges one file at a time touches only what changed.
//
//   cuenv task check               # every file the filter matches
//   cuenv task check --affected --from origin/main
//                                  # only those that differ from the base
//
// When none of the files changed the task is skipped; most tools given no
// files would check everything.
tasks: check: schema.#Task & {
	command: "echo"
	inputs: ["src/**/*.ts", "README.md"]
	args: [
		"checking:",
		schema.#ChangedFiles & {filter: ["src/**/*.ts"]},
	]
}
