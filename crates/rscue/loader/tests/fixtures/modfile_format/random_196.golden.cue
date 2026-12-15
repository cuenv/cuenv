module: "x.example/deep/path@v2"
language: version: "v0.18.0"
deps: {
	"a.example@v0": v: "v0.1.0"
	"a.example@v1": v: "v1.0.8"
	"b.example/x@v0": {
		v:       "v0.0.3"
		default: true
	}
	"foo.example/bar@v0": v: "v0.1.7"
}
