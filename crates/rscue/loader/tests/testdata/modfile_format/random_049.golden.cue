module: "example.com/m"
language: version: "v0.18.0"
deps: {
	"a.example@v0": v: "v0.3.12"
	"a.example@v2": {
		v:       "v2.1.5"
		default: true
	}
	"foo.example/bar@v0": v:                 "v0.0.1"
	"foo.example/bar@v1": v:                 "v1.0.1"
	"z.example/very/long/module/path@v0": v: "v0.2.2"
	"z.example/very/long/module/path@v2": v: "v2.3.6"
}
custom: "other.example/tool": {
	b: """
		multi
		line

		"""
	if: true
}
