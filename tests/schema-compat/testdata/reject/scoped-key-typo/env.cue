// want: `prodution` is not a declared environment or context
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

environments: production: {}
vars: URL: schema.#Scoped & {default: "d", prodution: "p"}
