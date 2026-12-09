package schema

// AWS Secrets Manager secret
#AwsSecret: #Secret & {
	resolver: "aws"
	secretId: string // ARN or secret name

	// Optional version specifiers. The SecretSpec awssm provider cannot read a
	// pinned version: a secret that sets either fails to resolve.
	versionId?:    string
	versionStage?: string

	// Extract a specific field from JSON secrets
	jsonKey?: string
}
