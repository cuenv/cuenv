// want: `env` was removed in 1.0
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

env: FOO: "x"
