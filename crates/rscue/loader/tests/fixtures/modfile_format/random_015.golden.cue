module: "x.example/deep/path@v2"
language: version: "v0.18.0"
source: kind:      "git"
deps: {
	"a.example@v1": {
		v:       "v1.1.5"
		default: true
	}
	"foo.example/bar@v0": v: "v0.0.1"
}
custom: "a.example": {}
