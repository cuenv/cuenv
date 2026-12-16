module: "x.example/deep/path@v2"
language: version: "v0.18.0"
source: kind:      "self"
deps: {
	"b.example/x@v0": v: "v0.0.8"
	"b.example/x@v2": {
		v:       "v2.0.1"
		default: true
	}
	"foo.example/bar@v1": {
		v:       "v1.0.9"
		default: true
	}
}
custom: "a.example": b: {
	name: true
	x:    15
	ü:    ['b\x00y']
}
