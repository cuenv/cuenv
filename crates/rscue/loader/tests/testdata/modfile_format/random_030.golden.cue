module: "example.com/m@v0"
language: version: "v0.9.0"
deps: {
	"a.example@v0": v: "v0.3.0"
	"a.example@v2": v: "v2.1.8"
	"foo.example/bar@v1": {
		v:       "v1.2.5"
		default: true
	}
	"z.example/very/long/module/path@v0": v: "v0.1.9"
}
