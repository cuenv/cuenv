package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "task-cleanup"

tasks: {
	dbUp: schema.#Task & {command: "db-up"}
	dbDown: schema.#Task & {command: "db-down"}

	// `dbDown` runs once `test` has ended, whether it passed, failed or was
	// stopped, so the database never outlives the run.
	test: schema.#Task & {
		command: "test"
		dependsOn: [tasks.dbUp]
		cleanup: [tasks.dbDown]
	}
}
