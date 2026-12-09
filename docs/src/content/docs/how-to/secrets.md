---
title: Secrets
description: Secure secret management with cuenv
---

A plaintext `.env` checked into a sibling branch, or a database password pasted
straight into a CI YAML pipeline, is a leak waiting to happen. cuenv replaces
both with a single typed reference — `op://Development/Postgres/password` — that
resolves at runtime and is redacted from any output it routes. The reference is
identical everywhere; only the authentication differs: `op signin` or
Application Default Credentials on your laptop, a service-account token in CI.

cuenv resolves secrets at runtime. Secret values stay out of `env.cue`,
generated CI workflows, and generated files. Output routed through cuenv is
redacted before it reaches the terminal. Redaction fails closed: if the secret
registry is ever left in an inconsistent state by an internal panic, cuenv
masks every subsequent output line in full rather than risk printing a secret.

The current user-facing secret types are:

- `schema.#OnePasswordRef` for 1Password references.
- `schema.#InfisicalSecret` for Infisical REST API references.
- `schema.#AwsSecret` for AWS Secrets Manager references.
- `schema.#GcpSecret` for Google Cloud Secret Manager references.
- `schema.#ExecSecret` for custom command-backed providers.

1Password, Infisical, AWS and GCP references are read through
[SecretSpec](https://secretspec.dev), inside the cuenv process: cuenv keeps its
own redaction, batching, cache-key fingerprints and resolver policies, and
SecretSpec talks to the store. See [How these providers are read](#how-these-providers-are-read)
for what that changes.

`schema.#VaultSecret` is present in the schema but has no runtime resolver
registered. It is **schema-only** today — see
[HashiCorp Vault (schema-only)](#hashicorp-vault-schema-only) below and the
[schema status page](/reference/schema/status/) for the authoritative status.

## 1Password

Use `schema.#OnePasswordRef` when the secret already lives in 1Password:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "my-project"

    env: {
        DATABASE_PASSWORD: schema.#OnePasswordRef & {
            ref: "op://Development/Postgres/password"
        }

        API_KEY: schema.#OnePasswordRef & {
            ref: "op://Development/API/key"
        }
    }
}
```

cuenv reads 1Password secrets through the 1Password CLI (`op`) when it is on
`PATH`. When `OP_SERVICE_ACCOUNT_TOKEN` is set and there is no `op`, it reads
them through the 1Password WASM SDK instead, which `cuenv secrets setup
onepassword` downloads (batched, no CLI needed). A reference is
`op://vault/item/field` or `op://vault/item/section/field`; `?attribute=`
references are read with `op read` directly.

For local development, sign in with the 1Password CLI before loading the
environment:

```bash
op signin
cuenv env print
```

For CI, provide the `OP_SERVICE_ACCOUNT_TOKEN` environment variable from the CI
secret store and resolve the cuenv environment with the production environment
selected:

```bash
cuenv exec -e production -- printenv API_KEY
```

1Password has no dedicated example directory; the snippet above is complete on
its own.

## Infisical

Use `schema.#InfisicalSecret` when the secret already lives in Infisical:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "my-project"

    env: {
        environment: production: {
            DATABASE_URL: schema.#InfisicalSecret & {
                projectId:   "00000000-0000-0000-0000-000000000000"
                environment: "prod"
                secretName:  "DATABASE_URL"
            }

            API_KEY: schema.#InfisicalSecret & {
                projectId:   "00000000-0000-0000-0000-000000000000"
                environment: "prod"
                secretName:  "API_KEY"
                secretPath:  "/backend"
            }
        }
    }
}
```

For local development, set either Universal Auth credentials:

```bash
export INFISICAL_CLIENT_ID=...
export INFISICAL_CLIENT_SECRET=...
cuenv env print
```

or an existing access token:

```bash
export INFISICAL_TOKEN=...
cuenv env print
```

`INFISICAL_API_URL` (or `INFISICAL_DOMAIN`) can point at another Infisical
region or a self-hosted instance. A secret can also set `apiUrl` directly, as a
bare origin such as `https://eu.infisical.com`. `cuenv secrets setup infisical`
performs an authentication-environment preflight with the same rules the
resolver uses; it does not download files or contact the API.

A secret reads the `shared` secret named `secretName` in the folder
`secretPath`, at `version` when one is set. `type: "personal"`,
`expandSecretReferences: false` and `includeImports: false` are read with the
native Infisical resolver, which supports them.

### Infisical authentication

cuenv reads three kinds of Infisical credentials from its environment:

| Method | Variables | What cuenv does |
| --- | --- | --- |
| Universal Auth | `INFISICAL_CLIENT_ID`, `INFISICAL_CLIENT_SECRET` | Calls `/api/v1/auth/universal-auth/login` |
| OIDC Auth | `INFISICAL_MACHINE_IDENTITY_ID`, `INFISICAL_JWT` | Calls `/api/v1/auth/oidc-auth/login` with the identity ID and the JWT |
| Access token | `INFISICAL_TOKEN` | Uses the token as is |

`INFISICAL_JWT_FILE` can name a file holding the JWT instead of
`INFISICAL_JWT`, for a workload that has a projected token file. cuenv never
fetches the JWT itself: something outside cuenv (the `#InfisicalOidc`
contributor on GitHub Actions, or your own script on another CI system) puts it
in the environment. `INFISICAL_ORGANIZATION_SLUG` is read by the native Infisical
resolver, which logs in to that sub-organization.

cuenv chooses the method like this:

1. A half-configured login is an error: `INFISICAL_CLIENT_ID` without
   `INFISICAL_CLIENT_SECRET` (or the reverse), or `INFISICAL_MACHINE_IDENTITY_ID`
   without `INFISICAL_JWT` (or the reverse). This holds even when another
   method is complete.
2. Complete Universal Auth and complete OIDC Auth together is an error; cuenv
   does not guess which machine identity you meant.
3. Complete Universal Auth together with `INFISICAL_TOKEN` logs in with
   Universal Auth and ignores the token, as before. The native Infisical
   resolver serves this case.
4. Complete OIDC Auth logs in, and `INFISICAL_TOKEN` is ignored.
5. Otherwise `INFISICAL_TOKEN` is used.
6. With none of them, resolution fails and names all three options.

`INFISICAL_JWT` is the JWT variable SecretSpec's Infisical provider reads, and
the one the `#InfisicalOidc` contributor exports after `cuenv sync ci`. The
earlier `INFISICAL_AUTH_JWT` keeps working: while it is set, cuenv reads the
secret with its native Infisical resolver, which accepts either name. Rename it
when convenient to move those reads onto SecretSpec.

Upgrading from a release without OIDC Auth: `INFISICAL_MACHINE_IDENTITY_ID`
now selects OIDC Auth. If it is set in cuenv's environment while you log in
with Universal Auth or `INFISICAL_TOKEN`, Infisical references now fail with
"INFISICAL_MACHINE_IDENTITY_ID is set but INFISICAL_JWT is not" (rule 1).
Remove the variable from that environment, or switch to OIDC Auth.

The access token a login returns is kept for the life of the process, per
Infisical project and endpoint, and registered for redaction. `INFISICAL_CLIENT_ID`, `INFISICAL_CLIENT_SECRET`,
`INFISICAL_MACHINE_IDENTITY_ID`, `INFISICAL_JWT` and `INFISICAL_TOKEN` are
redacted from cuenv output and withheld from infrastructure provider processes
unless the project passes them explicitly.

### Infisical in GitHub Actions with OIDC

Both patterns below authenticate as an Infisical machine identity with
[OIDC Auth](https://infisical.com/docs/documentation/platform/identities/oidc-auth/github)
configured for GitHub (discovery URL and issuer
`https://token.actions.githubusercontent.com`, plus the subject, audiences and
claims you want to allow). No Infisical
credential is stored in GitHub; store the identity ID as the
`INFISICAL_MACHINE_IDENTITY_ID` repository secret (or pass it literally, it is
not a credential on its own). Both contributors are GitHub-only and are not
part of `#DefaultContributors`.

**Pattern A: cuenv resolves the secrets (`#InfisicalOidc`).** Keep your
`#InfisicalSecret` references and add the contributor:

```cue
package cuenv

import (
	"list"
	"github.com/cuenv/cuenv/schema"
	xContributors "github.com/cuenv/cuenv/contrib/contributors"
)

schema.#Project & {
	let _t = tasks

	name: "my-project"

	env: environment: production: {
		DATABASE_URL: schema.#InfisicalSecret & {
			projectId:   "00000000-0000-0000-0000-000000000000"
			environment: "prod"
			secretName:  "DATABASE_URL"
		}
	}

	tasks: deploy: schema.#Task & {command: "./deploy.sh"}

	ci: {
		providers: ["github"]
		contributors: list.Concat([
			xContributors.#DefaultContributors,
			[xContributors.#InfisicalOidc & {
				// Optional: must be an audience the identity allows. Empty (the
				// default) keeps GitHub's default audience, the owner's URL.
				#audience: "https://github.com/my-org"
				// Optional: defaults to the INFISICAL_MACHINE_IDENTITY_ID secret.
				// #identityId: "${{ vars.INFISICAL_IDENTITY_ID }}"
			}],
		])
		pipelines: deploy: {
			environment: "production"
			tasks: [_t.deploy]
		}
	}
}
```

The generated job gets `id-token: write` and a step, after cuenv is installed
and before `cuenv secrets setup infisical` and `cuenv ci`, that requests the
job's ID token, masks it with `::add-mask::` and writes `INFISICAL_JWT`
and `INFISICAL_MACHINE_IDENTITY_ID` to `$GITHUB_ENV` (with a random heredoc
delimiter; the step fails, without printing the value, if either contains a
line break). Like anything in `$GITHUB_ENV`, the JWT is readable by every later
step of the job, including third-party actions, until it expires. cuenv then
logs in with OIDC Auth and resolves only the references the selected
environment declares, with policies and redaction as for any other secret. Do
not also set the `INFISICAL_CLIENT_ID` and `INFISICAL_CLIENT_SECRET` repository
secrets: two complete login methods is an error.

GitHub ID tokens are short-lived (minutes), while `cuenv ci` resolves each
task's secrets when the task starts. So when OIDC Auth is configured and the
pipeline's environment references Infisical secrets, `cuenv ci` logs in once
before running any task, and reuses that access token for the rest of the run;
a failed login stops the run before any task executes. cuenv never logs in a
second time with the same JWT: if Infisical rejects the access token (HTTP 401)
or it expires during the run, resolution fails and asks for a longer TTL. Set
the identity's Access Token TTL (`access_token_ttl`) to cover the whole run.
(`cuenv task` and `cuenv exec` resolve their environment once, up front.) See
[`examples/ci-infisical-oidc`](https://github.com/cuenv/cuenv/tree/main/examples/ci-infisical-oidc).

**Pattern B: Infisical's action fetches the secrets
(`#InfisicalSecretsAction`).** The contributor runs
[`Infisical/secrets-action`](https://github.com/Infisical/secrets-action) with
`method: oidc`, which exports every secret in the folder as a job environment
variable (and masks it in the GitHub log). Tasks read the ones they need with
`#EnvPassthrough`:

```cue
package cuenv

import (
	"github.com/cuenv/cuenv/schema"
	xContributors "github.com/cuenv/cuenv/contrib/contributors"
)

schema.#Project & {
	let _t = tasks

	name: "my-project"

	tasks: deploy: schema.#Task & {
		command: "./deploy.sh"
		env: DATABASE_URL: schema.#EnvPassthrough
	}

	ci: {
		providers: ["github"]
		contributors: [
			xContributors.#Cuenv,
			xContributors.#InfisicalSecretsAction & {
				#project: slug: "my-project" // or #project: id: "..."
				#envSlug:    "prod"
				#secretPath: "/deploy"     // default "/"
				// #domain: "https://eu.infisical.com" // default app.infisical.com
				// #tasks: ["deploy"]                  // only these jobs
			},
		]
		pipelines: deploy: tasks: [_t.deploy]
	}
}
```

The trade-off: with Pattern B, cuenv never sees an Infisical reference, so it
cannot scope a secret to the environment or task that declares it, cannot apply
`policies` (they wrap environment values, and `#EnvPassthrough` is task-level
only), and does not register the values for its own redaction (GitHub's log
masking still applies). Every later step of the job, including third-party
actions, can read every exported secret. Pattern B suits projects that already use the
action or need its features (recursive folders, file export); Pattern A keeps
secret access declared and checked in `env.cue`. See
[`examples/ci-infisical-action`](https://github.com/cuenv/cuenv/tree/main/examples/ci-infisical-action).

**See also:** the runnable [`examples/ci-infisical`](https://github.com/cuenv/cuenv/tree/main/examples/ci-infisical)
fixture wires these references into a CI pipeline.

## AWS Secrets Manager

Use `schema.#AwsSecret` when the secret already lives in AWS Secrets Manager:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "my-project"

    env: {
        environment: production: {
            API_TOKEN: schema.#AwsSecret & {
                secretId: "prod/api-token"
            }

            DATABASE_PASSWORD: schema.#AwsSecret & {
                secretId: "prod/database"
                jsonKey:  "password"
            }
        }
    }
}
```

The AWS resolver uses the AWS SDK, so authentication and region selection follow
the standard AWS provider chain: `AWS_*` environment variables, shared config and
credential files, profiles, and instance/task roles. The AWS CLI is needed only for `versionId`/`versionStage`.
`jsonKey` extracts a field from JSON `SecretString` values. A secret that sets
`versionId` or `versionStage` is read with the native resolver, which runs
`aws secretsmanager get-secret-value` and so needs the AWS CLI.

**See also:** the runnable [`examples/ci-aws-secrets`](https://github.com/cuenv/cuenv/tree/main/examples/ci-aws-secrets)
fixture shows these references resolved inside a production CI pipeline.

## Google Cloud Secret Manager

Use `schema.#GcpSecret` when the secret already lives in Google Cloud Secret
Manager:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "my-project"

    env: {
        environment: production: {
            DATABASE_URL: schema.#GcpSecret & {
                project: "my-gcp-project"
                secret:  "database-url"
            }

            API_KEY: schema.#GcpSecret & {
                project: "my-gcp-project"
                secret:  "api-key"
                version: "5"
            }
        }
    }
}
```

Authenticate with Application Default Credentials before loading the
environment:

```bash
gcloud auth application-default login
cuenv env print
```

For CI or service accounts, set `GOOGLE_APPLICATION_CREDENTIALS` to the service
account JSON file path, or run on a platform with a metadata server. The
resolver uses Application Default Credentials and reads Secret Manager over
HTTPS; the `gcloud` CLI is not needed. A project number, `apiUrl`, or
`GOOGLE_OAUTH_ACCESS_TOKEN` in the host environment makes cuenv read that secret
with its native resolver, which supports all three.

**See also:** the runnable [`examples/ci-gcp-secret`](https://github.com/cuenv/cuenv/tree/main/examples/ci-gcp-secret)
fixture shows these references resolved inside a production CI pipeline.

## How these providers are read

The 1Password, Infisical, AWS and GCP resolvers translate a cuenv reference into
a SecretSpec provider and read it in the cuenv process. What that means in
practice:

- cuenv keeps redaction, batching, `cache_key` fingerprints, resolver policies
  and the reference types above; only the code that talks to the store moved.
- SecretSpec providers read the host environment themselves. If a task reserves
  a variable of that provider (for example `AWS_PROFILE` or `OP_*`) and the
  host also sets it, cuenv reads that secret with its native resolver, which
  removes the reserved names from what it spawns, instead of using the host's
  value.
- A setting SecretSpec cannot express is read by the native resolver, so it
  keeps working: AWS `versionId`/`versionStage` (needs the `aws` CLI), GCP
  `apiUrl`, a project number and `GOOGLE_OAUTH_ACCESS_TOKEN`, Infisical
  `type: "personal"`, `expandSecretReferences: false`, `includeImports: false`,
  `INFISICAL_ORGANIZATION_SLUG` and `INFISICAL_AUTH_JWT`, and 1Password
  `?attribute=` references (through `op read`).
- 1Password reads go through the `op` CLI when it is installed. A service
  account with no `op` is read through cuenv's native WASM SDK resolver. This
  fallback goes away once SecretSpec reads 1Password through the SDK itself.
- An error from a store can carry the store's own message; the secret value is
  never part of one.

## HashiCorp Vault (schema-only)

`schema.#VaultSecret` exists in the schema with `path`, `key`, and `mount`
fields (`mount` defaults to `"secret"`), but **no runtime resolver is
registered**, so it is **schema-only**: it will not resolve today. The
[schema status page](/reference/schema/status/) records `#VaultSecret` as
schema-only until a resolver is added. Do not rely on the following shape
resolving at runtime yet:

```cue
// schema-only: validates, but does NOT resolve at runtime today
DATABASE_PASSWORD: schema.#VaultSecret & {
    path:  "myapp/config"
    key:   "db_password"
    mount: "secret"
}
```

Until a resolver lands, read Vault secrets through `schema.#ExecSecret` running
the `vault` CLI, which is fully supported:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "my-project"

    env: {
        DATABASE_PASSWORD: schema.#ExecSecret & {
            command: "vault"
            args: ["kv", "get", "-mount=secret", "-field=db_password", "myapp/config"]
        }
    }
}
```

The `vault` CLI authenticates from the standard Vault environment
(`VAULT_ADDR`, `VAULT_TOKEN`, or a configured auth method).

## Custom Command Secrets

Use `schema.#ExecSecret` for any provider that has a CLI:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "my-project"

    env: {
        DATABASE_PASSWORD: schema.#ExecSecret & {
            command: "op"
            args: ["read", "op://Development/Postgres/password"]
        }
    }
}
```

The command must print the secret value to stdout. cuenv treats the resulting
value as a secret and redacts it from task output routed through the cuenv event
system.

## Interpolated Secrets

Sometimes a secret is only part of a larger value — a `DATABASE_URL` that
embeds a password, for example. Instead of storing the whole assembled URL in
your secret store, build it from parts with `schema.#InterpolatedEnv`: an array
where each `schema.#EnvPart` is either a literal string or a `schema.#Secret`.
This is a **Stable** capability defined in `schema/env.cue`.

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "my-project"

    env: {
        DATABASE_URL: [
            "postgres://app:",
            schema.#OnePasswordRef & {ref: "op://Development/Postgres/password"},
            "@db.internal:5432/app",
        ]
    }
}
```

At runtime cuenv resolves each `#Secret` part, then concatenates all the parts —
literals and resolved secrets — into the final value. Because a resolved secret
participates, the **entire assembled value is treated as a secret and redacted**
from output routed through cuenv. Any resolver type can appear as a part, so you
can mix `#AwsSecret`, `#GcpSecret`, `#ExecSecret`, and literal connection
parameters in the same string.

See [Environments](/how-to/typed-environments/) for how interpolated values fit
alongside plain and constrained environment variables.

## Task-Local Secrets

Prefer task-local secret scope when only one task needs the value:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "deployable"

    tasks: {
        deploy: schema.#Task & {
            command: "bash"
            args: ["scripts/deploy.sh"]
            inputs: ["scripts/deploy.sh"]
            env: {
                DEPLOY_TOKEN: schema.#InfisicalSecret & {
                    projectId:   "00000000-0000-0000-0000-000000000000"
                    environment: "prod"
                    secretName:  "DEPLOY_TOKEN"
                }
            }
        }
    }
}
```

Task-local runtime secrets are resolved at execution time. They are not a good
fit for reusable task-result cache entries, so cache eligibility can be skipped
when a task has runtime `env` values.

## CI-Provided Values

When CI already provides a secret as an environment variable, pass it through
instead of resolving it again:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
    name: "ci-project"

    tasks: {
        publish: schema.#Task & {
            command: "cargo"
            args: ["publish"]
            inputs: ["Cargo.toml", "src/**"]
            env: {
                CARGO_REGISTRY_TOKEN: schema.#EnvPassthrough
            }
        }
    }
}
```

If the host variable has a different name, set `name`:

```cue
tasks: publish: env: {
    GH_TOKEN: schema.#EnvPassthrough & {name: "GITHUB_TOKEN"}
}
```

## Check Access

Use the same path that will run the task:

```bash
cuenv env print
cuenv exec -e production -- printenv DATABASE_PASSWORD
cuenv task deploy
```

If a secret fails to resolve, test the underlying command or reference directly
first, then rerun the cuenv command with `-L debug`.

## See Also

- [Schema status](/reference/schema/status/) - current secret resolver support
- [Typed environments](/how-to/typed-environments/) - environment value shapes
- [Run tasks](/how-to/run-tasks/) - task execution and cache behavior
