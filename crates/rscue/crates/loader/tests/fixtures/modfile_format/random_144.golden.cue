module: "example.com/m"
language: version: "v0.12.0"
deps: {
	"foo.example/bar@v2": {
		v:       "v2.3.10"
		default: true
	}
	"z.example/very/long/module/path@v0": v: "v0.1.9"
	"z.example/very/long/module/path@v1": v: "v1.3.9"
}
