package examples

import (
	"github.com/cuenv/cuenv/schema"
	c "github.com/cuenv/cuenv/contrib/contributors"
)

schema.#Project

let _t = tasks

name: "ci-jobs"

// `quick` runs fmt and lint as two steps of one job, so the checkout and the
// cuenv setup are paid for once. `test` waits for the whole job.
ci: {
	providers:    ["github"]
	contributors: [c.#Cuenv]
	pipelines: check: {
		mode: "expanded"
		jobs: quick: {
			tasks:          [_t.fmt, _t.lint]
			timeoutMinutes: 10
		}
		tasks: [jobs.quick, _t.test]
	}
}

tasks: {
	fmt: schema.#Task & {
		command: "echo"
		args:    ["format"]
		inputs:  ["env.cue"]
	}
	lint: schema.#Task & {
		command:   "echo"
		args:      ["lint"]
		inputs:    ["env.cue"]
		dependsOn: [_t.fmt]
	}
	test: schema.#Task & {
		command:   "echo"
		args:      ["test"]
		inputs:    ["env.cue"]
		dependsOn: [_t.lint]
	}
}
