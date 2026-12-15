module: "example.com/m"
language: version: "v0.9.0"
deps: {
	"a.example@v1": v: "v1.2.10"
	"z.example/very/long/module/path@v1": {
		v:       "v1.0.12"
		default: true
	}
}
custom: {
	"other.example/tool": {
		a: {
			"with space": 1e+2
			x: [
				[], {if: "\u0001"},
				"#{hash}",
				[
					0.000001,
					"\\(not interp)",
					15,
					"#{hash}",
					null,
					"back\\slash",
					"""
						multi
						line
						""",
					'b\x00y',
					"'single'",
					-1,
					"\u0001",
					1000,
				],
				"""
					multi
					line

					""",
				true,
				{
					if: null
					x:  -7
				},
				'é',
				{
					"": """
						multi
						line
						"""
					"needs-quote": null
					v:             0.000001
				}, {
					$dollar: """
						multi
						line

						"""
					for:          'b\x00y'
					"with space": 'b\x00y'
				}, {b: "\\(not interp)"}, {
					a:            'é'
					null:         "back\\slash"
					"with space": "\u2028"
				}
			]
		}
		null: {
			if: true
			"needs-quote": """
				multi
				line
				"""
			v: [["q\"uote", true], 'é', 0, {}, ""]
		}
		true: {
			"#def": name: {}
			a: null:      "\u2028"
		}
		"with space": "q\"uote"
		x: {
			"":      "tab\there"
			$dollar: 'bytes'
			for:     16
			null: {
				long_field_name: null: 0
				null: 'b\x00y'
			}
			x: [
				null,
				[
					'bytes',
					0,
					"""
						multi
						line
						""",
				],
				"x",
				'bytes',
				['é', "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"], [],
				"q\"uote",
				{
					b:               16
					if:              "back\\slash"
					long_field_name: 42
				},
				'é',
				'é',
				15,
				12345678901234567890,
				{},
				"\u2028",
				[null],
				1,
				[
					"""
						multi
						line

						""",
					"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
					'é',
					"é",
					"'single'",
				], [true, "\u0001"], {"_hidden": 'é'},
				'bytes',
				{
					$dollar: null
					null:    'bytes'
					x1:      null
				}, [false], {},
				'é',
				"""
					multi
					line
					""",
				null,
				42,
				"#{hash}",
				{
					"_hidden":     1.5
					b:             'b\x00y'
					"needs-quote": "hello world"
					null: """
						multi
						line

						"""
					x: 42
				},
				null,
				["\u0001"], {},
				1e+2,
				"é",
				{for: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
				1,
				[
					'b\x00y',
					-2.5e-8,
					"""
						multi
						line
						""",
				],
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				{
					"#def": """
						multi
						line

						"""
					b:             false
					for:           "\\(not interp)"
					"needs-quote": 1e+3
					true:          false
				}, {
					"":        "hello world"
					"_hidden": "hello world"
					long_field_name: """
						multi
						line
						"""
					"needs-quote": "\u2028"
					true: """
						multi
						line
						"""
				}
			]
		}
	}
	"x.example": long_field_name: {}
}
