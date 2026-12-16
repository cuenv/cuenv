module: "example.com/m"
language: version: "v0.9.0"
source: kind:      "self"
deps: {
	"b.example/x@v1": {
		v:       "v1.2.7"
		default: true
	}
	"z.example/very/long/module/path@v2": v: "v2.2.0"
}
