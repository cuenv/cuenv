package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "hook-delayed"

// Variables of the project. The shell receives the ones it names in `shell`
// after the hooks complete; a task receives the ones it names in its own `env`.
vars: {
	NODE_ENV:     "development"
	DATABASE_URL: "postgresql://localhost:5432/testdb"
	REDIS_URL:    "redis://localhost:6379"
	SERVICE_PORT: "3000"
	WORKERS:      "4"
}

shell: env: {
	NODE_ENV:     vars.NODE_ENV
	DATABASE_URL: vars.DATABASE_URL
	REDIS_URL:    vars.REDIS_URL
	SERVICE_PORT: vars.SERVICE_PORT
	WORKERS:      vars.WORKERS
}

// Hooks to execute when entering this directory (with delay)
hooks: {
	onEnter: {
		start: {
			order:   1
			command: "echo"
			args: ["Starting development services..."]
		}
		wait: {
			order:   2
			command: "sleep"
			args: ["2"]  // Simulate docker-compose up or similar
		}
		ready: {
			order:   3
			command: "echo"
			args: ["Services ready on ports 5432, 6379, 3000"]
		}
	}
}

// Task definitions for the environment
tasks: {
	status: schema.#Task & {
		description: "Check service status"
		command:     "sh"
		args: ["-c", "echo Database: $DATABASE_URL, Redis: $REDIS_URL, Port: $SERVICE_PORT"]
		env: {
			DATABASE_URL: vars.DATABASE_URL
			REDIS_URL:    vars.REDIS_URL
			SERVICE_PORT: vars.SERVICE_PORT
		}
	}

	verify_all: schema.#Task & {
		description: "Verify all environment variables"
		command:     "sh"
		args: ["-c", "env | grep -E 'NODE_ENV|DATABASE_URL|REDIS_URL|SERVICE_PORT|WORKERS'"]
		env: {
			NODE_ENV:     vars.NODE_ENV
			DATABASE_URL: vars.DATABASE_URL
			REDIS_URL:    vars.REDIS_URL
			SERVICE_PORT: vars.SERVICE_PORT
			WORKERS:      vars.WORKERS
		}
	}
}