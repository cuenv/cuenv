package schema

#Hooks: {
	onEnter?: [string]: #Hook
	onExit?: [string]:  #Hook
	prePush?: [string]: #Hook
}

#Hook: #ExecHook

#ExecHook: {
	order?:     int | *100
	propagate?: bool | *false
	command!:   string
	args?: [...string]
	dir?: string | *"."
	// Informational for prePush hooks: they always run and receive the pushed
	// files in CUENV_CHANGED_FILES.
	inputs?: [...string]
	// Evaluate stdout as a shell script and capture the resulting
	// environment. A hook whose output cannot be evaluated is reported as
	// failed even when the process exits 0.
	source?: bool
}
