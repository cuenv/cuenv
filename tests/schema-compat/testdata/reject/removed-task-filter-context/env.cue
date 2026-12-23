// want: contexts.deploy.name: field not allowed
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

// A context filters facts of an invocation; the task filter is gone.
contexts: deploy: schema.#When & {name: "deploy.*"}
