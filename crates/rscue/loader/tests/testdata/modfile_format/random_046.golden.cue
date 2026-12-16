module: "x.example/deep/path@v2"
language: version: "v0.18.0"
source: kind:      "git"
deps: {
	"a.example@v1": v: "v1.3.10"
	"a.example@v2": {
		v:       "v2.2.5"
		default: true
	}
	"foo.example/bar@v1": {
		v:       "v1.0.1"
		default: true
	}
}
