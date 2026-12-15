module: "example.com/m"
language: version: "v0.9.0"
deps: {
	"a.example@v2": v:   "v2.3.12"
	"b.example/x@v2": v: "v2.3.3"
	"foo.example/bar@v0": {
		v:       "v0.0.11"
		default: true
	}
	"z.example/very/long/module/path@v2": v: "v2.3.5"
}
