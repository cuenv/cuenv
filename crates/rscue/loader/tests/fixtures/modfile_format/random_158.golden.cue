module: "x.example/deep/path@v2"
language: version: "v0.12.0"
deps: "z.example/very/long/module/path@v0": {
	v:       "v0.3.0"
	default: true
}
custom: legacy: {
	name: 1
	null: "\u2028"
	ü: """
		multi
		line

		"""
}
