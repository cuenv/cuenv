module: "example.com/m@v0"
language: version: "v0.12.0"
deps: {
	"a.example@v2": v: "v2.0.10"
	"foo.example/bar@v0": {
		v:       "v0.0.0"
		default: true
	}
	"foo.example/bar@v1": v: "v1.0.1"
}
custom: "other.example/tool": ü: 15
