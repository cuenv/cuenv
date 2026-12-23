package schema

// Infisical REST API secret reference.
#InfisicalSecret: #Secret & {
	resolver:    "infisical"
	projectId:   string
	environment: string
	secretName:  string

	// Optional read controls
	secretPath?:             string | *"/"
	type?:                   "shared" | "personal" | *"shared"
	version?:                int
	expandSecretReferences?: bool | *true
	includeImports?:         bool | *true

	// Optional Infisical API base URL. Defaults to INFISICAL_API_URL or
	// https://us.infisical.com at runtime.
	apiUrl?: string

	// Machine identity a Tartan job logs in as. The forge signs a token that
	// names the job (repository, ref, project, pipeline), with the API URL as
	// its audience, and Infisical decides from its claims. Ignored outside a
	// Tartan job.
	identityId?: string
}
