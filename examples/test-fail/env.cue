package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "test-fail"

vars: SHOULD_NOT_LOAD: "this_should_not_be_set"

shell: env: SHOULD_NOT_LOAD: vars.SHOULD_NOT_LOAD

hooks: {
    onEnter: fail: {
        command: "sh"
        args: ["-c", "exit 1"]
    }
}
