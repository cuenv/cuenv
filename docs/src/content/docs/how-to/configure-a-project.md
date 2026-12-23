---
title: Configuration
description: Guide to configuring a cuenv project
---

Configure cuenv for your projects using CUE's constraint-based configuration language.

## Configuration Files

cuenv uses CUE files for configuration, following a hierarchical structure that allows for composition and inheritance.

### Configuration Layout

cuenv projects should use `package cuenv`. Every `.cue` file in that package participates automatically—there is no fixed file ordering or special filename. Other CUE packages may live beside cuenv configuration for unrelated tooling, but cuenv workspace discovery ignores them and only evaluates matching `env.cue` entry points.

Workspace discovery visits the directories CUE's `./...` pattern loads. It leaves out the module's `cue.mod` directory (including packages vendored under `cue.mod/pkg`), directories whose name starts with `.` or `_`, `testdata` directories, nested CUE modules (any directory with its own `cue.mod`), and directories the repository's `.gitignore` files ignore (build output such as `target/` or `node_modules/`). The module-wide CUE evaluation leaves out the same ignored directories, so CUE files there are never loaded. An `env.cue` in one of those is never a project of your module: import a vendored package to use its values, and run cuenv inside a nested module to work with its projects.

Common organization patterns include:

- Keeping an `env.cue` entry point that imports `schema.#Project`
- Splitting large sections into files such as `tasks.cue` or directories like `.cuenv/`
- Importing shared packages from elsewhere in your CUE module (for example `import "github.com/myorg/common"`)

### Schema Compatibility

cuenv projects use the normal CUE module dependency entry for the cuenv schema:

```cue
deps: "github.com/cuenv/cuenv@v1": v: "v1.0.0"
```

`language.version` remains the CUE language version and should not be used for
cuenv compatibility.

When a cuenv command operates on a CUE module, it reads the cuenv schema
dependency if present. If the schema dependency version differs from the running
CLI version, cuenv prints a warning and continues. `cuenv sync` never updates
`cue.mod/module.cue`; use `cue mod get github.com/cuenv/cuenv@<version>` to
change the schema dependency.

#### Moving from the 0.x schema to 1.0

The cuenv module is published as `github.com/cuenv/cuenv@v1` from 1.0 on, and
as `github.com/cuenv/cuenv@v0` before that: CUE ties a module's major version to
its path, so 1.0.0 cannot be published under the old path. Your imports do not
change (`import "github.com/cuenv/cuenv/schema"` resolves through `deps`). Edit
one line in `cue.mod/module.cue`:

```cue
// before
deps: "github.com/cuenv/cuenv@v0": v: "v0.94.0"
// after
deps: "github.com/cuenv/cuenv@v1": v: "v1.0.0"
```

`cue mod get github.com/cuenv/cuenv@v1` adds the `@v1` entry **next to** the
`@v0` one instead of replacing it. With two majors and no default, plain
`cue export` then fails with "cannot find module providing package". Delete the
`@v0` line, or mark the `@v1` entry `default: true` while you move packages over
one at a time. `cue mod tidy` does not remove it for you. The 0.x versions stay
in the registry, so a repository that has not moved keeps working; cuenv prints
its schema-version warning until it does.

### CUE Releases and Language Versions

Use CUE v0.18 or later with `language.version` set to `v0.18.0` or later.
The compatibility check publishes the working schema to a test registry and
evaluates each example as a consumer module.
[Schema compatibility check](https://github.com/cuenv/cuenv/blob/main/scripts/check-schema-compat.sh)

CUE checks top-level fields in files that embed `schema.#Project` or
`rules.#DirectoryRules`. It also checks entries in the `tasks`, `services`
and `images` maps. For an existing module, run `cue mod upgrade v0.18.0` to
migrate prefix aliases and review the rewritten embeddings. Keep
`schema.#Project` and `rules.#DirectoryRules` as closed definitions to
retain validation. A shared base uses `schema.#Base...` so that descendant
projects can declare their own fields.

### Basic Structure

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
  name: "my-project"
}

// Environment variables: declared once, delivered only to the consumers
// that name them.
vars: {
    NODE_ENV:  "development"
    PORT:      8080
    LOG_LEVEL: "info"
}

// Task definitions
tasks: {
    install: schema.#Task & {
        description: "Install dependencies"
        command:     "bun"
        args:        ["install"]
    }

    build: schema.#Task & {
        description: "Build the project"
        command:     "bun"
        args:        ["run", "build"]
        dependsOn:   [install]
        env: {
            NODE_ENV:  vars.NODE_ENV
            LOG_LEVEL: vars.LOG_LEVEL
        }
    }
}
```

## Environment Configuration

### Declaring Variables

Declare variables in `vars`, then pull each into the consumers that need it
(see [Environment variables](/how-to/typed-environments/)). Every value must be
concrete, because plain `cue export` has to work: a regular field never holds a
constraint, so put the constraint in a definition and unify it with the value.

```cue
#Port: int & >=1 & <=65535

vars: {
    NODE_ENV:     "development"
    SERVICE_NAME: "my-service"
    PORT:         #Port & 8080
    WORKER_COUNT: "4"
    DEBUG:        true
}
```

### Different Values per Environment

A variable that differs by environment is a `schema.#Scoped` value with a
`default` and a value for each declared environment:

```cue
environments: {staging: {}, production: {}}

vars: DATABASE_URL: schema.#Scoped & {
    default:    "postgresql://localhost/myapp_dev"
    staging:    "postgresql://staging.internal/myapp"
    production: "postgresql://prod.internal/myapp"
}
```

Select one with `-e`: `cuenv -e production task deploy`.

### Composition

Compose variables from shared definitions:

```cue
#BaseVars: {
    LOG_LEVEL:    "info" | "debug" | "warn" | "error"
    SERVICE_NAME: string
}

vars: #BaseVars & {
    LOG_LEVEL:    "debug"
    SERVICE_NAME: "my-service"
    DATABASE_URL: "postgresql://localhost/myapp_dev"
}
```

### Conditional Configuration

Use CUE's conditional logic for dynamic configuration:

```cue
package cuenv

// Configuration based on environment
let env = "development"  // or from external source

if env == "development" {
    database: {
        host: "localhost"
        port: 5432
    }
}
```

## Task Configuration

### Basic Tasks

```cue
tasks: {
    lint: schema.#Task & {
        description: "Run linter"
        command: "cargo"
        args: ["clippy", "--", "-D", "warnings"]
    }

    test: schema.#Task & {
        description: "Run tests"
        command: "cargo"
        args: ["test"]
        env: {
            // A value of the task's own; it is not in `vars`.
            RUST_LOG: "debug"
        }
    }

    build: schema.#Task & {
        description: "Build project"
        command: "cargo"
        args: ["build", "--release"]
        dependsOn: [lint, test]
    }
}
```

### Task Dependencies

Define complex dependency graphs:

```cue
tasks: {
    // Parallel tasks (no dependencies)
    "lint:rust": schema.#Task & {
        command: "cargo"
        args: ["clippy"]
    }

    "lint:js": schema.#Task & {
        command: "eslint"
        args: ["."]
    }

    // Sequential dependency
    test: schema.#Task & {
        command: "cargo"
        args: ["test"]
        dependsOn: [tasks."lint:rust", tasks."lint:js"]  // Waits for both
    }
}
```

### Task Environment Inheritance

```cue
// Shared task environment
#TaskEnv: {
    RUST_LOG: "info"
    PATH: "$PATH:/usr/local/bin"
}

tasks: {
    build: #TaskEnv & {
        command: "cargo build"
        environment: {
            CARGO_TARGET_DIR: "target"
        }
    }

    test: #TaskEnv & {
        command: "cargo test"
        environment: {
            RUST_LOG: "debug"  // Override shared value
        }
    }
}
```

## Schema Definitions

### Custom Schemas

Define reusable configuration schemas:

```cue
// Schema definitions
#DatabaseConfig: {
    host:     string
    port:     int & >0 & <65536
    database: string
    username: string
    password: string  // Should be loaded from secrets
    ssl:      bool | *true
}

#ServiceConfig: {
    name:        string & =~"^[a-zA-Z][a-zA-Z0-9-]*$"
    port:        int & >1024
    replicas:    int & >0 | *3
    environment: [string]: string | number | bool
    database:    #DatabaseConfig
}

// Apply schema to configuration
service: #ServiceConfig & {
    name: "api-server"
    port: 8080
    database: {
        host:     "postgres.local"
        port:     5432
        database: "myapp"
        username: "app_user"
        password: "$DATABASE_PASSWORD"  // From secret
    }
}
```

### Validation Rules

Add custom validation constraints:

```cue
#Config: {
    // Version must follow semantic versioning
    version: string & =~"^[0-9]+\\.[0-9]+\\.[0-9]+$"

    // Port must be available (runtime check)
    port: int & >1024 & <65536

    // Environment must be valid
    env: "development" | "staging" | "production"

    // Features can only be enabled in certain environments
    if env == "production" {
        debug: false
        profiling: false
    }
}
```

## Secret Management

### Secret References

cuenv resolves secrets at runtime. Use `schema.#OnePasswordRef` for 1Password,
`schema.#InfisicalSecret` for Infisical, `schema.#AwsSecret` for AWS Secrets
Manager, `schema.#GcpSecret` for Google Cloud Secret Manager, and
`schema.#ExecSecret` for custom command-backed providers. The Vault schema type
exists, but its default runtime resolver is not registered yet.

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
  name: "my-project"
}

vars: {
    // 1Password secret reference
    DATABASE_PASSWORD: schema.#OnePasswordRef & {
        ref: "op://vault-name/item-name/password"
    }

    // Custom exec-based resolver
    API_KEY: schema.#ExecSecret & {
        command: "my-secret-tool"
        args:    ["get", "api-key"]
    }

    // AWS Secrets Manager reference
    AWS_API_TOKEN: schema.#AwsSecret & {
        secretId: "prod/api-token"
    }
}

// A secret is resolved only for a consumer that pulls it.
tasks: deploy: schema.#Task & {
    command: "./deploy.sh"
    env: DATABASE_PASSWORD: vars.DATABASE_PASSWORD
}
```

See the [Secrets documentation](/how-to/secrets/) for more details on secret providers.

## Advanced Features

### Modular Configuration

Split configuration across multiple files:

**cuenv.cue**

```cue
package config

import (
    "github.com/myorg/myproject/environments"
    "github.com/myorg/myproject/tasks"
)

project: {
    name: "myproject"
    version: "1.0.0"
}

// Include other modules
environment: environments.development
tasks: tasks.common
```

**environments/development.cue**

```cue
package environments

development: {
    NODE_ENV: "development"
    DEBUG: true
    DATABASE_URL: "postgresql://localhost/myapp_dev"
}
```

### Template Functions

Use CUE's built-in functions for dynamic values:

```cue
import "strings"

config: {
    // String manipulation
    serviceName: strings.ToLower("My-Service-Name")  // "my-service-name"

    // Environment-based configuration
    logLevel: {
        if environment.DEBUG {
            "debug"
        }
        if !environment.DEBUG {
            "info"
        }
    }

    // Computed values
    serverAddress: "http://localhost:\(environment.PORT)"
}
```

## Configuration Validation

### Built-in Validation

cuenv automatically validates configuration against schemas when tasks are run.

```bash
# List the declared variables and who pulls them
cuenv env print

# Print what one task receives
cuenv env print --task deploy
```

`env print --task` resolves secrets and redacts registered secret values in its
output. Treat the remaining environment values as sensitive too.

### CUE Constraints

Express value checks as CUE constraints:

```cue
#ServerPort: int & >=1 & <=65535
vars: PORT: #ServerPort & 8080
```

These constraints validate configuration values. To check network
availability, define and run a task that performs the check.

## Best Practices

### Organization

- Keep configuration files small and focused
- Use meaningful names for fields and values
- Group related configuration together
- Document complex constraints with comments

### Security

- Never commit secrets to version control
- Use secret references instead of plain text values
- Validate secret access patterns
- Rotate secrets regularly

### Maintainability

- Use schemas to enforce consistency
- Use CUE's composition features
- Keep environment differences minimal
- Test configuration changes

## See Also

- [Typed Environments](/how-to/typed-environments/) - Environment management patterns
- [Task Orchestration](/how-to/run-tasks/) - Task definition and execution
- [Secret Management](/how-to/secrets/) - Secure secret handling
- [Examples](/reference/examples/) - Common configuration patterns

## Project display names and groups

Use a shared base to group related projects. For example, in `projects/rawkode.academy/env.cue` write

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Base...

group: *"Rawkode Academy" | string
```

In `projects/rawkode.academy/website/env.cue`, give the project a short display name.

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

name:        "rawkode-academy-website"
displayName: "Website"
```

The default lets a subtree choose a different group. Use a plain string for a fixed group.
Both labels are optional. `cuenv info` shows **Rawkode Academy / Website (rawkode-academy-website)**.
Its JSON output includes `displayName` and `group` when set. Task references and CI still use the unique `name`.
