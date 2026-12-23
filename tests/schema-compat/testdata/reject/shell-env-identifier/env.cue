// want: shell.env."9BAR": field not allowed
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

shell: env: "9BAR": "value"
