module: "example.com/m@v0"
language: version: "v0.18.0"
deps: {
	"a.example@v2": v:   "v2.2.2"
	"b.example/x@v1": v: "v1.1.9"
	"foo.example/bar@v0": {
		v:       "v0.3.2"
		default: true
	}
	"foo.example/bar@v2": v:                 "v2.0.9"
	"z.example/very/long/module/path@v1": v: "v1.3.8"
}
