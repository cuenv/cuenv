module: "x.example/deep/path@v2"
language: version: "v0.18.0"
deps: "a.example@v2": v: "v2.1.7"
custom: {
	"a.example": {
		b:             "q\"uote"
		"needs-quote": "hello world"
		v:             1e+2
		"with space": [
			[[], {
				"":           false
				"#def":       null
				name:         false
				true:         15
				"with space": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
			}], [],
			'bytes',
			null,
			[], {},
			null,
			{
				v: []
				x: {
					"": "\u0001"
					if: null
				}
			}, [],
			"q\"uote",
			[{name: true}, 'bytes', {x: false}, "'single'", 'bytes'], [
				15,
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				{
					"": 'b\x00y'
					a:  'é'
					ü:  'b\x00y'
				},
				-2.5e-8,
				-1
			], {
				a: false
				"needs-quote": {
					$dollar:       -7
					"needs-quote": 1e+2
					v:             "é"
				}
			}, [
				null,
				{
					$dollar:      "é"
					"with space": "é"
				}, [true, 1e+2, "tab\there", "'single'", true], ['é'],
				"'single'",
				true,
				16,
				[], ["é"], [""], [null, "q\"uote"],
				"""
					multi
					line
					"""
			], [{}, true, "\\(not interp)", [], 0.000001], {
				for:           "x"
				"needs-quote": "'single'"
			}, {},
			"q\"uote",
			"""
				multi
				line

				""",
			[true, ["'single'", "\u2028", false, "x", 'bytes'], "#{hash}"], [],
			1e+2,
			"",
			{}, {a: {}},
			-1,
			0,
			{}, [-1, {"needs-quote": 12345678901234567890}], {
				"": [
					42,
					"#{hash}",
					"'single'",
					"'single'",
					"x",
					true,
					1,
					0,
					"#{hash}",
					"\\(not interp)",
					true,
					"hello world",
					'bytes',
					1e+2,
					"\u2028",
					false,
					"\\(not interp)",
					'b\x00y',
					-1,
					"#{hash}",
					null,
					"x",
					'b\x00y',
					true,
					true,
					"",
					"""
						multi
						line

						""",
					true,
					'bytes',
					'é',
					-7,
					'b\x00y',
					"\\(not interp)",
					5,
					null,
					1,
					"\u0001",
					"\u0001",
					null,
					"q\"uote",
				]
				"#def": true: -7
				long_field_name: [null, "'single'", "q\"uote", 'bytes', 'bytes']
				null:            0
				ü:               'bytes'
			},
			true,
			'é',
			0.000001,
			42,
			"\\(not interp)",
			{
				"#def": ["back\\slash"]
				"_hidden": {
					a:             null
					"needs-quote": "\\(not interp)"
				}
				b:   "é"
				for: ["é"]
				x1:  ["\u0001", -1]
			},
			"""
				multi
				line

				""",
			{
				"#def": null: "tab\there"
				"_hidden": null
				a:         [-1, 'bytes']
				b:         1.5
				v: [
					"'single'",
					"""
						multi
						line

						""",
					"q\"uote",
					false,
					null,
					'b\x00y',
					"\\(not interp)",
					"#{hash}",
					1,
					1,
					-7,
					'é',
					true,
					0,
					5,
					false,
					"",
					-2.5e-8,
					null,
					0.000001,
					false,
					16,
					true,
					"\u0001",
					"tab\there",
					"tab\there",
					"\u0001",
					"'single'",
					'é',
					-7,
					false,
					"""
						multi
						line
						""",
					'é',
					"""
						multi
						line

						""",
					42,
					42,
					false,
					"""
						multi
						line

						""",
					"hello world",
					"back\\slash",
				]
			},
			'é',
			"x"
		]
		ü: for: 1e+3
	}
	"other.example/tool": "needs-quote": -1
}
