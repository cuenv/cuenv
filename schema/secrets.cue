package schema

// Base secret type with resolver
// Mode is auto-negotiated based on environment variables:
// - AWS: AWS CLI standard credential and region chain
// - GCP: HTTPS API; token from GOOGLE_OAUTH_ACCESS_TOKEN, otherwise gcloud ADC
// - 1Password: `op` CLI (OP_SERVICE_ACCOUNT_TOKEN in CI, a signed-in session locally)
// - Vault: schema only; no resolver is registered yet
// - Infisical: Universal Auth, OIDC Auth (identity ID + JWT) or INFISICAL_TOKEN → HTTP
//
// `cuenvPassthrough` is reserved for #EnvPassthrough and `cuenvScopedVar` for
// #Scoped. Forbidding them here keeps `{cuenvPassthrough: true}` and a scoped
// value from also matching this open type, which would make the
// #EnvironmentVariable disjunction ambiguous and leave the variable
// unresolved. `value` and `policies` belonged to the policy form removed in
// 1.0 and stay forbidden, so that form is rejected rather than read as a
// secret.
#Secret: {
	resolver: "aws" | "gcp" | "onepassword" | "vault" | "infisical" | "exec"
	value?:            _|_
	policies?:         _|_
	cuenvPassthrough?: _|_
	cuenvScopedVar?:   _|_
	...
}

// Exec resolver (legacy/custom commands)
#ExecSecret: #Secret & {
	resolver: "exec"
	command:  string
	args?: [...string]
}
