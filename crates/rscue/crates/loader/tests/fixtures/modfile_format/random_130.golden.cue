module: "example.com/m"
language: version: "v0.18.0"
source: kind:      "git"
deps: {
	"a.example@v0": v:   "v0.1.0"
	"b.example/x@v0": v: "v0.2.0"
	"foo.example/bar@v1": {
		v:       "v1.1.10"
		default: true
	}
	"foo.example/bar@v2": v:                 "v2.2.4"
	"z.example/very/long/module/path@v2": v: "v2.3.4"
}
