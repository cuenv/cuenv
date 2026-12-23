package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "pipeline-basics"

let _t = tasks

ci: {
	providers: ["github"]
	pipelines: {
		default: {
			mode: "expanded"
			tasks: [_t.build, _t.test]
		}
		nightly: {
			mode: "thin"
			tasks: [_t.test]
		}
	}
}

tasks: {
	build: schema.#Task & {command: "echo", args: ["build"], hermetic: false}
	test: schema.#Task & {command: "echo", args: ["test"], hermetic: false, dependsOn: [_t.build]}
}
