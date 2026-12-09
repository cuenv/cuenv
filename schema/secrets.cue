package schema

// Base secret type with resolver
// The aws, gcp, onepassword and infisical resolvers read their store through
// SecretSpec:
// - AWS: AWS SDK standard credential and region chain
// - GCP: Application Default Credentials (no GOOGLE_OAUTH_ACCESS_TOKEN)
// - 1Password: OP_SERVICE_ACCOUNT_TOKEN without an `op` CLI → the WASM SDK
//   (`cuenv secrets setup onepassword`), otherwise the `op` CLI
// - Vault: schema only; no resolver is registered yet
// - Infisical: Universal Auth, OIDC Auth (INFISICAL_MACHINE_IDENTITY_ID + INFISICAL_JWT) or INFISICAL_TOKEN
//
// `value` and `policies` are reserved for #EnvironmentVariableWithPolicies,
// and `cuenvPassthrough` for #EnvPassthrough. Forbidding them here keeps
// `{value: ..., policies: [...]}` and `{cuenvPassthrough: true}` from also
// matching this open type, which would make the #EnvironmentVariable
// disjunction ambiguous and leave the variable unresolved.
#Secret: {
	resolver: "aws" | "gcp" | "onepassword" | "vault" | "infisical" | "exec"
	value?:            _|_
	policies?:         _|_
	cuenvPassthrough?: _|_
	...
}

// Exec resolver (legacy/custom commands)
#ExecSecret: #Secret & {
	resolver: "exec"
	command:  string
	args?: [...string]
}
