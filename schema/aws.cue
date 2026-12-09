package schema

// AWS Secrets Manager secret
#AwsSecret: #Secret & {
	resolver: "aws"
	secretId: string // ARN or secret name

	// Optional version specifiers. A secret that sets either is read with the
	// AWS CLI (the SecretSpec awssm provider cannot pin a version).
	versionId?:    string
	versionStage?: string

	// Extract a specific field from JSON secrets
	jsonKey?: string
}
