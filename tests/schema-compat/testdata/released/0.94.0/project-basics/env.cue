package compat

import "github.com/cuenv/cuenv/schema"

// What every project declares: a name and its tasks. A stable fixture uses
// only stable definitions (docs/src/content/docs/reference/stability.md).
schema.#Project

name:        "project-basics"
displayName: "Project basics"

tasks: hello: schema.#Task & {
	command:     "echo"
	args: ["hello"]
	description: "Say hello"
}
