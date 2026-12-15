module: "example.com/m@v0"
language: version: "v0.9.0"
deps: "a.example@v1": v: "v1.3.10"
custom: {
	legacy: a: {
		long_field_name: []
		null: {
			for: [
				true,
				"""
					multi
					line
					""",
				"hello world",
			]
			"with space": [-7]
			ü:            []
		}
	}
	"x.example": {}
}
