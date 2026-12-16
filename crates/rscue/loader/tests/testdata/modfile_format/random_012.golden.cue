module: "example.com/m"
language: version: "v0.12.0"
deps: {
	"a.example@v1": v: "v1.0.2"
	"b.example/x@v2": {
		v:       "v2.3.12"
		default: true
	}
	"foo.example/bar@v0": v:                 "v0.0.9"
	"z.example/very/long/module/path@v0": v: "v0.2.11"
	"z.example/very/long/module/path@v2": v: "v2.1.8"
}
custom: {
	legacy: {
		$dollar:      {}
		UPPER:        "hello world"
		true:         -1
		"with space": null
		x: [
			1e+2,
			{
				name: [
					"\\(not interp)",
					false,
					"'single'",
					"back\\slash",
					5,
					"\u0001",
					null,
					1e+2,
					'bytes',
					'bytes',
					1,
					'é',
					"q\"uote",
					16,
					12345678901234567890,
					false,
					"tab\there",
					'b\x00y',
					"\u2028",
					0,
					0,
					12345678901234567890,
					"""
						multi
						line
						""",
					"\\(not interp)",
					"""
						multi
						line

						""",
					'bytes',
					null,
					null,
					'é',
					'é',
					-7,
					"q\"uote",
					null,
					"""
						multi
						line
						""",
					1e+2,
					"\u0001",
					"""
						multi
						line

						""",
					false,
					1000,
					null,
				]
				"needs-quote": 12345678901234567890
			}, [
				{
					"": """
						multi
						line
						"""
				},
				-1,
			],
			null,
			[
				"é",
				{"": "back\\slash"},
				'b\x00y',
				{
					"":  "\u2028"
					b:   null
					for: null
					if: """
						multi
						line

						"""
					null: 42
				},
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
			]
		]
	}
	"other.example/tool": {}
}
