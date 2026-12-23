package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "task-locks"

tasks: {
	// Two tasks that share one resource name never run at once.
	migrate: schema.#Task & {
		command: "migrate"
		lock: name: "dev-db"
	}
	seed: schema.#Task & {
		command: "seed"
		// A waiting task can give up after its own time limit.
		lock: {name: "dev-db", timeout: "30s"}
	}
}
