// want: vars."1FOO": field not allowed
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

vars: "1FOO": "value"
