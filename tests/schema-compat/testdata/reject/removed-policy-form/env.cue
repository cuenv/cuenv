// want: vars.TOKEN
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

vars: TOKEN: {value: "x", policies: [{allowTasks: ["deploy"]}]}
