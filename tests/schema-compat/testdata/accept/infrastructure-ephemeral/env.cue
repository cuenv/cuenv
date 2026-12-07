package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "ephemeral-resources"

infrastructure: {
	state: turso: url: "http://127.0.0.1:8080"
	providers: fake: {source: "example/fake", version: "1.0.0"}
	// An ephemeral output is a concrete reference like any other: this exports
	// with plain `cue export` exactly as a run evaluates it.
	ephemeral: {
		base: {type: "fake_ephemeral_key", outputs: value: type: "string", configuration: name: "root"}
		derived: {
			type: "fake_ephemeral_key"
			outputs: value: type: "string"
			configuration: name: infrastructure.ephemeral.base.outputs.value
		}
	}
	resources: consumer: {
		type: "fake_write_only"
		configuration: {
			value_wo: schema.#Sha256 & {of: infrastructure.ephemeral.derived.outputs.value}
			value_wo_version: 1
		}
	}
}
