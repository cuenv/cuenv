package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "infra-token-via-open-definition"

// Regression for a passthrough infrastructure state token reached through an
// open definition (e.g. `infrastructure: someImportedDef & {state: {...}}`).
// #InfrastructureStateToken's passthrough arm once lacked the same
// `cuenvScopedVar?: _|_` reservation #Secret and #EnvPassthrough carry, so
// the open struct let the passthrough value also match #Scoped: rscue's
// closedness handling let both disjunction arms' fields merge instead of
// rejecting the ambiguity, reporting the token's own field names
// (`cuenvPassthrough`, `name`) as "not a declared environment or context".
#Wrap: {...}

infrastructure: #Wrap & {
	state: turso: {
		url:   "http://127.0.0.1:8080"
		token: {cuenvPassthrough: true, name: "TURSO_TOKEN"}
	}
}
