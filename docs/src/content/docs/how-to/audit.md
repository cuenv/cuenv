---
title: Audit a project
description: See everything a cuenv project can run, and which secrets reach it, before you trust it
---

Cloning someone else's cuenv project and running a command inside it is not
risk-free: a task could run any command, a hook could run on its own once
approved, and an `exec` secret resolver runs a program of its own choosing.
`cuenv audit` answers, without running any of it: what can this project run,
and what secrets reach it?

```bash
cuenv audit
```

With no path, this audits every project the module declares. Pass a path to
audit one:

```bash
cuenv audit services/api
```

Add `--json` (or the global `-o json`) for a machine-readable report.

## What it reports

For each project:

- **`vars`**, and who receives each one.** Every entry in `vars`, its value
  (a literal, a host passthrough, an interpolation, or a secret's resolver
  and reference — never the resolved secret itself), and which tasks,
  services, the shell, `exec` commands, or infrastructure actually pull it
  into their own `env`. A `vars` entry nothing pulls is listed with nothing
  under "reached by".
- **Tasks, services and hooks**, and what each one launches: a command and
  its arguments, an inline script (by its first line, line count and a
  `sha256:` digest, not its full body), or a file under a `scriptDirs`
  directory.
- **Whether hooks are approved.** The same check `cuenv allow`/hook execution
  itself uses, so a CI environment shows hooks as approved there too, since
  that is also where they run unapproved.
- **Secret resolvers that run a program** (`exec`, `onepassword`, which runs
  the `op` CLI internally), wherever one appears: a `vars` entry (including
  inside a `#Scoped` value's per-environment or per-context keys), a
  consumer's own `env`, or anywhere inside `infrastructure`.
- **Secrets set directly on a consumer's own `env`**, never tied to a `vars`
  entry by name (a task, service, `exec` command, the shell, or
  infrastructure's own `env`), with their consumer, resolver and reference.
  Left out, these would give false confidence: they reach the consumer the
  same way a `vars`-sourced secret does.
- **Secrets found anywhere inside `infrastructure`**: state credentials
  (`state.s3.accessKeyId`, and the like), and any provider, resource, data
  source or write-only argument that is a `#Secret`, by its location — a
  structural scan, since a `#Secret` always carries a `resolver` field
  wherever it appears.
- **Infrastructure providers** `cuenv.lock` pins, with their version — the
  whole module's lock, since generated provider types are not scoped to one
  project.
- **The runtime** the project activates (a Nix flake, devenv, a container
  image, or an OCI-based tool runtime), if it declares one.
- **How the remote cache authenticates**, if the project declares one: the
  environment variable or header it names, or the credential-helper program
  it runs — never the credential's value, since CUE never holds that either.
- **`scriptDirs` files**, by name and a `sha256:` content digest, so a change
  is visible without printing the file.
- **What cuenv does on its own**: resyncing `scripts.gen.cue`, codegen
  outputs, or `.rules.cue`-generated files. Never starting an infrastructure
  provider — ordinary commands only check that generated provider types are
  current, they never fetch or run one.
- **What it cannot show**, in the report itself, not only here: release and
  publish commands (not part of a project's own CUE), and tasks a CI
  contributor injects after this evaluation runs (`cuenv:contributor:*`,
  applied by `ContributorEngine` or the CI compiler); when the project
  declares `formatters` or `codegen`, that it cannot show which formatter
  runs on what, or which generators `codegen` runs and what they write.

A project whose own imported provider types are missing or stale is listed
as **not evaluated**, with the providers that need `cuenv sync`, instead of
being evaluated. `cuenv audit` exits non-zero when any project in scope was
not evaluated, so a script never reads a partial result as a clean one.

## What it never does

`cuenv audit` only reads: `cuenv.lock`, the project's CUE, the hook-approval
file, and any `scriptDirs` listing. It never resolves a secret, starts a
service or hook, runs a task, or fetches or starts an infrastructure
provider — the same guarantee PR 906 gave every ordinary command.

## Known gaps

- Release and publish commands, and CI pipeline contributors, cannot be
  shown (see "what it cannot show" above) — these are reported in the
  command's own output, not silently dropped.
- Formatters and codegen are reported as configured, but not what they do.

## See Also

- [Secrets](/how-to/secrets/) - secret resolver types and redaction
- [Typed environments](/how-to/typed-environments/) - `vars` and scoped values
- [Manage infrastructure](/how-to/infrastructure/) - providers, plan and apply
