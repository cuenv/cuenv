module: "x.example/deep/path@v2"
language: version: "v0.18.0"
deps: {
	"a.example@v1": {
		v:       "v1.1.0"
		default: true
	}
	"a.example@v2": v:       "v2.3.11"
	"foo.example/bar@v2": v: "v2.1.1"
}
custom: "other.example/tool": {
	long_field_name: ""
	x1:              "'single'"
}
