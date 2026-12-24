---
title: Contexts
description: Select variable values from the facts of an invocation
---

A context gives a variable a value only for some invocations: an infrastructure
plan, a deploy task, a pull request, a workstation. cuenv decides which contexts
are active each time it resolves an environment, so there is no flag to pass.

Use an [environment](/how-to/typed-environments/#different-values-per-environment)
when you choose the target yourself (`-e production`). Use a context when the
invocation decides.

## Define a context

A context is a filter over the facts of an invocation:

```cue
contexts: {
    plan:        schema.#When & {infrastructure: "plan"}
    apply:       schema.#When & {infrastructure: "apply|import|destroy"}
    pullRequest: schema.#When & {ci: event: "pull_request"}
    local:       schema.#When & {ci: null}
}
```

`#When` matches the facts of an invocation: what is being run, where, and by
whom. A filter is data, so `cue export` shows your contexts like any other
field. Fields you leave out match anything, and a filter must name at least one
fact: an empty one is an error.

### Strings match the whole value

A string in a filter is a regular expression that must match the whole value.
A string without regular expression characters therefore matches exactly
itself:

| Filter        | Matches                          |
| ------------- | -------------------------------- |
| `"bun"`       | `bun`, and not `bunx`            |
| `"bun.*"`     | anything that starts with `bun`  |
| `"bun\|bunx"` | `bun` or `bunx`                  |

This differs from CUE's `=~`, which matches anywhere in the value. Escape a
character you mean literally: `"g\\+\\+"` for `g++`. CUE's own constraint
operators (`=~`, `!=`, `|` between values) cannot be used in a filter: they are
not data, and `cue export` rejects them. cuenv rejects them as well: a filter that is not fully concrete fails evaluation instead of being read as a filter that matches everything.

## The facts

| Fact             | Value                                                             |
| ---------------- | ----------------------------------------------------------------- |
| `consumer`       | `"task"`, `"exec"`, `"infrastructure"` or `"shell"`               |
| `exec`           | The program `cuenv exec` runs, as written, otherwise `null`       |
| `infrastructure` | The infrastructure action, otherwise `null`                       |
| `ci`             | `null` outside CI, otherwise `{provider, event, ref, actor}`      |
| `user`           | `{name, email}` from the repository's git configuration           |
| `host`           | `{os, arch, name}`                                                |
| `vcs`            | `{branch}`                                                        |

A fact that does not apply, or that cuenv could not detect, is `null`, and
`null` in a filter matches exactly that. `ci.provider` is `"github"`,
`"gitlab"`, `"buildkite"` or `"unknown"`; `event`, `ref` and `actor` are the
provider's own names (on GitHub, `GITHUB_EVENT_NAME`, `GITHUB_REF` and
`GITHUB_ACTOR`). `ref` is the full ref on GitHub (`refs/heads/main`) and the
branch or tag name on GitLab and Buildkite. `exec` is the program exactly as
it is written on the command line, so `terraform` does not match
`/usr/bin/terraform`; it is also the key of `exec.<command>`.

A string for `consumer` or `infrastructure` must match at least one of the
fact's values, so `infrastructure: "aply"` is an error.

## Give a variable a value per context

A context is a key of a [`#Scoped`](/how-to/typed-environments/#different-values-per-environment)
value, next to `default` and the declared environments:

```cue
vars: {
    REGION: "eu-west-1"

    CLOUDFLARE_API_TOKEN: schema.#Scoped & {
        plan:  _readOnly & {secretName: "CLOUDFLARE_READ_ONLY_TOKEN"}
        apply: _readWrite & {secretName: "CLOUDFLARE_READ_WRITE_TOKEN"}
    }
}

infrastructure: env: {
    REGION:               vars.REGION
    CLOUDFLARE_API_TOKEN: vars.CLOUDFLARE_API_TOKEN
}
```

`cuenv infrastructure plan` receives the read-only token, `apply` the read-write
one, and no consumer that does not pull the variable receives either. A secret
under a context that is not active is never resolved.

A consumer gets the value under the key of the active context, else the key of
the selected environment, else `default`; with none of them the variable is not
delivered. Two rules keep the result unambiguous. cuenv reports a violation
whenever it resolves the variable, not only in the invocation that would hit it:

- A key must name a declared environment or a declared context. A typo fails
  `cue export`.
- Two contexts that are both keys of one value must be exclusive, and cuenv has
  to be able to prove it. It can when they need different consumers, when one
  needs a fact to be `null` and the other needs a value, and when they name the
  same fact with values that cannot both match. `plan` and `apply` are
  exclusive; `plan` and `local` are not. Two strings are exclusive when no value
  can match both: `"release-1"` and `"release-2"` are, and so are `"a.*"` and
  `"b.*"`, but `"a.*"` and `".*b"` are not (`ab` matches both). An expression
  too large to analyse is treated as not proved.

## Contexts do not grant access

:::caution
Every fact is reported by the machine running cuenv. Anyone who can edit
`env.cue`, set a git email, or export `GITHUB_EVENT_NAME` can make a context
match.
:::

A context chooses which credential an invocation asks for. Whether it may have
it is for the secrets backend to enforce, from claims it can verify: for GitHub
Actions, an OIDC identity bound to the repository, ref, environment and event.
Give the read-only and read-write secrets separate identities there. Do not key
a privileged credential on `user`. A variable reaches only the consumers that
name it in their own `env`.

## Where contexts apply

`cuenv task`, `cuenv exec`, `cuenv infrastructure`, `cuenv env print` and
`cuenv ci` select context values. `cuenv task` and `cuenv ci` decide the
contexts for each task they run, and resolve a context's secrets only once a
task needs them. CI jobs log in to the secret providers of every context, since
the generator does not predict which will be active.

The shell integration (`cuenv export` and shell hooks) selects the contexts
active for the `shell` consumer, which is what `cuenv env print --shell`
shows. As for every shell variable, secrets are left out.

Services (`cuenv up`) select scoped values by environment only. They do not
read contexts, so a value keyed by a context alone is absent there.

## State credentials

Infrastructure state takes scoped values too, so a plan can read the state with
a key that cannot write it:

```cue
infrastructure: state: s3: {
	bucket: "acme-cuenv-state"
	region: "auto"

	// The weakest credentials are the default; `apply` replaces them.
	accessKeyId: schema.#Scoped & {
		default: _readOnly & {secretName: "STATE_READ_ONLY_ACCESS_KEY_ID"}
		apply:   _readWrite & {secretName: "STATE_ACCESS_KEY_ID"}
	}
	secretAccessKey: schema.#Scoped & {
		default: _readOnly & {secretName: "STATE_READ_ONLY_SECRET_ACCESS_KEY"}
		apply:   _readWrite & {secretName: "STATE_SECRET_ACCESS_KEY"}
	}
}
```

Every other invocation, `state` subcommands among them, uses the `default`
credentials: the `infrastructure` fact names each action (`"state-list"`,
`"state-pull"`, `"unlock"` and so on), so a context can select those as well.
`infrastructure.state.s3.context` was removed in 1.0.
