module: "example.com/m"
language: version: "v0.9.0"
deps: {
	"b.example/x@v1": v: "v1.0.9"
	"b.example/x@v2": {
		v:       "v2.1.9"
		default: true
	}
	"foo.example/bar@v1": v: "v1.1.10"
	"foo.example/bar@v2": v: "v2.3.12"
	"z.example/very/long/module/path@v0": {
		v:       "v0.0.3"
		default: true
	}
}
