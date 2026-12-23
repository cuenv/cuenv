// want: incompatible list lengths
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

// A job with no tasks runs nothing.
ci: pipelines: check: {
	mode: "expanded"
	jobs: quick: tasks: []
	tasks: [jobs.quick]
}
