package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "task-cleanup"

// A task can name `cleanup` tasks that run after it has finished, whether it
// passed, failed, timed out or was interrupted. Here a scratch database is
// started before the tests and removed after them, even when they fail:
//
//   cuenv task test           # up, test, down
//   cuenv task test-failing   # up, the failing test, and still down
tasks: {
	dbUp: schema.#Task & {
		command: "sh"
		args: ["-c", "echo starting the database"]
	}
	dbDown: schema.#Task & {
		command: "sh"
		args: ["-c", "echo removing the database"]
	}
	test: schema.#Task & {
		command: "sh"
		args: ["-c", "echo running the tests"]
		dependsOn: [tasks.dbUp]
		cleanup: [tasks.dbDown]
	}
	"test-failing": schema.#Task & {
		command: "sh"
		args: ["-c", "echo the tests fail; exit 1"]
		dependsOn: [tasks.dbUp]
		cleanup: [tasks.dbDown]
	}
}
