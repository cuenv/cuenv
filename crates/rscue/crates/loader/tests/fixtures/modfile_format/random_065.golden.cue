module: "example.com/m"
language: version: "v0.9.0"
deps: {
	"a.example@v0": v: "v0.1.7"
	"foo.example/bar@v2": {
		v:       "v2.1.7"
		default: true
	}
	"z.example/very/long/module/path@v0": v: "v0.2.3"
}
