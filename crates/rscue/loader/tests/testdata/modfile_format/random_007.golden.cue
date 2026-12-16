module: "x.example/deep/path@v2"
language: version: "v0.9.0"
deps: {
	"a.example@v1": {
		v:       "v1.2.9"
		default: true
	}
	"b.example/x@v2": {
		v:       "v2.0.6"
		default: true
	}
}
custom: "other.example/tool": {
	name: 42
	true: 1
}
