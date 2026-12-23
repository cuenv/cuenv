package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "task-locks"

// Tasks that name the same lock never run at the same time, whether they run
// in one `cuenv task` invocation or in two terminals. The lock is taken after
// the task's cache lookup misses, and released once its outputs are recorded.
tasks: {
	// The children of a group run in parallel; the lock is what keeps these
	// two apart. `cuenv task refresh` runs them one after the other.
	refresh: schema.#TaskGroup & {
		type: "group"
		migrate: schema.#Task & {
			command: "sh"
			args: ["-c", "echo migrating; sleep 2; echo migrated"]
			lock: name: "dev-db"
		}
		seed: schema.#Task & {
			command: "sh"
			args: ["-c", "echo seeding; sleep 2; echo seeded"]
			// Give up if the lock is still taken after a minute.
			lock: {name: "dev-db", timeout: "1m"}
		}
	}
}
