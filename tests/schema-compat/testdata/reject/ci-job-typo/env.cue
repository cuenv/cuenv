// want: field not allowed
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

let _t = tasks

// `timeout` is not a field of a job: it is `timeoutMinutes`.
ci: pipelines: check: {
	mode: "expanded"
	jobs: quick: {
		tasks: [_t.fmt]
		timeout: 10
	}
	tasks: [jobs.quick]
}

tasks: fmt: schema.#Task & {command: "echo"}
