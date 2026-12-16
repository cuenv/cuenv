module: "x.example/deep/path@v2"
language: version: "v0.18.0"
deps: {
	"z.example/very/long/module/path@v0": v: "v0.3.10"
	"z.example/very/long/module/path@v1": v: "v1.3.11"
}
custom: legacy: {
	"#def": """
		multi
		line

		"""
	v: -1
}
