---
title: Environment variables
description: Declare variables once and pull each into the consumers that need it
---

cuenv treats environment variables as typed configuration. A project declares
its variables once, in `vars`, and every consumer names the ones it needs. A
variable that nothing names reaches no process, so a secret never leaks into a
task, script or shell that did not ask for it.

:::note
This is the 1.0 model. The top-level `env` block, `env.environment`,
`env.context` and `{value, policies}` were removed, and a project that still
declares one fails evaluation with the rewrite to make. `cuenv migrate env`
rewrites a project.
:::

## Declare variables

`vars` is a dictionary. Its keys are uppercase identifiers (`^[A-Z_][A-Z0-9_]*$`)
and its values are what an environment variable can be: a string, number or
boolean, an interpolated string, a [secret](/how-to/secrets/), or a
[scoped value](#different-values-per-environment).

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "api"

vars: {
	HOST:         "0.0.0.0"
	PORT:         3000
	DEBUG:        true
	BASE_URL:     "https://api.example.com"
	API_ENDPOINT: "\(BASE_URL)/v1"
	DB_PASSWORD:  schema.#ExecSecret & {command: "pass", args: ["show", "db"]}
}
```

Nothing above is delivered anywhere yet. Every value must be concrete, because
plain `cue export` has to work on the project: put a constraint in a
definition and keep the regular field concrete.

## Pull variables into a consumer

A consumer names what it needs in its own `env`, `NAME: vars.NAME`:

```cue
tasks: serve: schema.#Task & {
	command: "bun"
	args: ["start"]
	env: {
		PORT:         vars.PORT
		API_ENDPOINT: vars.API_ENDPOINT
		DB_PASSWORD:  vars.DB_PASSWORD
	}
}
```

| Consumer                        | Where it names variables                           |
| ------------------------------- | -------------------------------------------------- |
| A task or a script              | `tasks.<name>.env`, `scripts.<name>.env`           |
| A script directory              | `scriptDirs."<dir>".env`                           |
| A service                       | `services.<name>.env`                              |
| `cuenv exec -- COMMAND`         | `exec.<command>.env`, keyed by the command as typed |
| The interactive shell           | `shell.env`                                        |
| The infrastructure engine       | `infrastructure.env`                               |

The name on the left is the variable the process sees, so a consumer can
rename: `TOKEN: vars.NPM_TOKEN`. A consumer may also write a literal of its
own, `LOG_LEVEL: "debug"`, which `vars` never sees. Hermetic tasks start from an
empty environment, so a task that needs `PATH` pulls it like anything else.

A task can forward a variable of the process that runs cuenv with
`schema.#EnvPassthrough`, `SSH_AUTH_SOCK: {cuenvPassthrough: true}`. That form exists
only in a task's `env`; `vars` takes a value, a secret, an interpolated string
or a scoped value.

`cuenv exec` keys its entry by the command exactly as written:
`exec: terraform: env: {...}` matches `cuenv exec -- terraform plan` and does not
match `/usr/bin/terraform`. A command with no entry receives only the runtime
environment.

## Different values per environment

A variable that differs between environments is a `schema.#Scoped` value: a
`default` and a value for each environment or context that differs.

```cue
environments: production: {}

vars: {
	API_URL: schema.#Scoped & {
		default:    "http://localhost:3000"
		production: "https://api.example.com"
	}
}
```

`environments` declares the names `-e` accepts. A key of a scoped value must be
a declared environment or a [context](/how-to/contexts/); anything else fails
`cue export`, so a typo cannot silently never match.

The value is the first of these that exists:

1. The key of the active [context](/how-to/contexts/).
2. The key of the environment selected with `-e NAME`.
3. `default`.

A variable with none of them is not delivered, so a variable that exists only
in production needs no `default`. Two active contexts that both have a key are
an error rather than a guess. `-e NAME` must name a declared environment.

```bash
cuenv task deploy             # API_URL is the default
cuenv task -e production deploy
```

Services (`cuenv up`) select scoped values by environment only: they do not
read contexts.

## Check what a consumer receives

With no flag, `cuenv env print` lists each declared variable, its kind, and
which consumers pull it. It prints no value, so it is safe to paste:

```bash
$ cuenv env print
API_ENDPOINT [plain]: task serve
BASE_URL [plain]: not pulled
DB_PASSWORD [secret]: task serve
PORT [plain]: task serve, exec psql
```

Name a consumer to print what it receives, with secrets redacted:

```bash
cuenv env print --task serve
cuenv env print --exec psql
cuenv env print --shell
cuenv env print --env production --task deploy
```

## Composition

Definitions in a shared package compose with `vars` like any CUE value, and
every field stays concrete:

```cue
// shared/schema.cue
package shared

#BaseVars: {
	LOG_LEVEL: *"info" | "debug" | "warn" | "error"
}
```

```cue
// env.cue
package cuenv

import "github.com/myorg/myrepo/shared"

vars: shared.#BaseVars & {
	SERVICE_NAME: "auth-service"
}
```

## Secrets

Secrets are values of `vars` like any other, resolved only for a consumer that
pulls them and redacted from all output. The [secret management guide](/how-to/secrets/)
covers the built-in resolvers: command-backed secrets, 1Password and Infisical.
