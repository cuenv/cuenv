module: "x.example/deep/path@v2"
language: version: "v0.18.0"
source: kind:      "self"
deps: {
	"a.example@v1": v:                       "v1.0.4"
	"z.example/very/long/module/path@v1": v: "v1.0.4"
	"z.example/very/long/module/path@v2": v: "v2.1.6"
}
custom: "a.example": v: """
	multi
	line
	"""
