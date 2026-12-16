module: "example.com/m"
language: version: "v0.18.0"
source: kind:      "git"
deps: {
	"a.example@v2": v:                       "v2.1.2"
	"z.example/very/long/module/path@v2": v: "v2.3.0"
}
custom: legacy: true: """
	multi
	line
	"""
