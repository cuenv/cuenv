package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "accept"

vars: {
	FOO:        "x"
	FOO_1:      "y"
	"_LEADING": "z"
	BAR_2:      schema.#Scoped & {default: "z"}
}

shell: env: {
	FOO:        vars.FOO
	"_LEADING": vars."_LEADING"
}
