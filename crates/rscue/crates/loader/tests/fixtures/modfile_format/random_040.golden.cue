module: "example.com/m"
language: version: "v0.18.0"
deps: {
	"a.example@v2": {
		v:       "v2.1.5"
		default: true
	}
	"foo.example/bar@v0": v:                 "v0.0.6"
	"foo.example/bar@v1": v:                 "v1.2.11"
	"foo.example/bar@v2": v:                 "v2.0.2"
	"z.example/very/long/module/path@v2": v: "v2.1.8"
}
