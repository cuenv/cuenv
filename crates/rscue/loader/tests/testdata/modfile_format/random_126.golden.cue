module: "example.com/m"
language: version: "v0.12.0"
source: kind:      "git"
deps: {
	"foo.example/bar@v1": v: "v1.1.8"
	"foo.example/bar@v2": {
		v:       "v2.2.4"
		default: true
	}
	"z.example/very/long/module/path@v2": v: "v2.0.3"
}
