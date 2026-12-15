module: "example.com/m"
language: version: "v0.18.0"
deps: {
	"a.example@v0": {
		v:       "v0.0.8"
		default: true
	}
	"b.example/x@v0": v:                     "v0.1.11"
	"foo.example/bar@v0": v:                 "v0.0.6"
	"foo.example/bar@v1": v:                 "v1.0.1"
	"z.example/very/long/module/path@v0": v: "v0.2.7"
	"z.example/very/long/module/path@v1": v: "v1.1.7"
}
custom: {
	legacy: name: true
	"other.example/tool": UPPER: [
		{}, ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", [null, -2.5e-8, "hello world"]],
	]
}
