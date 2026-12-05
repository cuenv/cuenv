package schema

// #Formatters configures language-specific code formatters.
// Each formatter can specify file patterns and tool-specific options.
#Formatters: {
	rust?: #RustFormatter
	nix?:  #NixFormatter
	go?:   #GoFormatter
	cue?:  #CueFormatter
}

// #RustFormatter configures rustfmt for Rust files.
#RustFormatter: {
	// Whether this formatter is enabled (default: true)
	enabled: bool | *true

	// Glob patterns for files to format (default: ["*.rs"])
	includes: [...string] | *["*.rs"]

	// Rust edition for formatting rules
	edition?: "2018" | "2021" | "2024"

	// rustfmt options passed as `--config key=value,...`, in key order. Use
	// this for options rustfmt's configuration file does not accept on the
	// stable toolchain, such as `imports_granularity: "Module"`.
	config?: [string]: string
}

// #NixFormatter configures Nix file formatting.
#NixFormatter: {
	// Whether this formatter is enabled (default: true)
	enabled: bool | *true

	// Glob patterns for files to format (default: ["*.nix"])
	includes: [...string] | *["*.nix"]

	// Which Nix formatter tool to use
	tool: "nixfmt" | "alejandra" | *"nixfmt"
}

// #GoFormatter configures gofmt for Go files.
#GoFormatter: {
	// Whether this formatter is enabled (default: true)
	enabled: bool | *true

	// Glob patterns for files to format (default: ["*.go"])
	includes: [...string] | *["*.go"]
}

// #CueFormatter configures cue fmt for CUE files.
#CueFormatter: {
	// Whether this formatter is enabled (default: true)
	enabled: bool | *true

	// Glob patterns for files to format (default: ["*.cue"])
	includes: [...string] | *["*.cue"]
}
