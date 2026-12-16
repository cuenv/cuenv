module: "x.example/deep/path@v2"
language: version: "v0.12.0"
deps: {
	"b.example/x@v2": v: "v2.3.9"
	"foo.example/bar@v1": {
		v:       "v1.2.1"
		default: true
	}
}
custom: legacy: {
	"":            'é'
	b:             "\\(not interp)"
	if:            true
	"needs-quote": "hello world"
	null:          {}
}
