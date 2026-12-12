module: "example.com/m"
language: version: "v0.12.0"
deps: {
	"b.example/x@v0": {
		v:       "v0.3.4"
		default: true
	}
	"b.example/x@v2": v:                     "v2.2.1"
	"z.example/very/long/module/path@v1": v: "v1.3.12"
}
