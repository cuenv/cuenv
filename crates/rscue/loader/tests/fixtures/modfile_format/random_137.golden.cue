module: "example.com/m@v0"
language: version: "v0.18.0"
source: kind:      "self"
deps: {
	"foo.example/bar@v0": {
		v:       "v0.3.3"
		default: true
	}
	"z.example/very/long/module/path@v2": v: "v2.0.8"
}
