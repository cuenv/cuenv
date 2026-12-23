package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "vars-and-scoped"

environments: {
	staging:    {}
	production: {}
}

// `vars` delivers nothing by itself: a task names what it needs.
vars: {
	REGISTRY: "https://registry.example.com"
	API_URL: schema.#Scoped & {
		default:    "http://localhost:3000"
		staging:    "https://staging.example.com"
		production: "https://api.example.com"
	}
}

tasks: publish: schema.#Task & {
	command: "echo"
	args: ["publish"]
	hermetic: false
	env: {
		REGISTRY: vars.REGISTRY
		API_URL:  vars.API_URL
		LITERAL:  "kept"
	}
}
