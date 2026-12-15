module: "example.com/m@v0"
language: version: "v0.9.0"
source: kind:      "git"
deps: {
	"a.example@v0": v: "v0.0.2"
	"a.example@v1": v: "v1.0.1"
	"a.example@v2": {
		v:       "v2.0.8"
		default: true
	}
	"z.example/very/long/module/path@v0": {
		v:       "v0.2.9"
		default: true
	}
	"z.example/very/long/module/path@v2": v: "v2.3.3"
}
custom: {
	legacy: name: v: "\u0001"
	"other.example/tool": {
		$dollar: [
			"back\\slash",
			null,
			[
				[
					-7,
					1e+3,
					"\\(not interp)",
					1000,
					'é',
					'bytes',
					"""
						multi
						line

						""",
					15,
					'é',
					false,
					"tab\there",
					true,
					'bytes',
					-7,
					"é",
					-1,
					5,
					12345678901234567890,
					'é',
					null,
					"q\"uote",
					false,
					16,
					1e+2,
					null,
					"",
					true,
					null,
					true,
					"hello world",
					"""
						multi
						line
						""",
					false,
					"back\\slash",
					"\u2028",
					-1,
					'bytes',
					null,
					false,
					0.000001,
					0.000001,
				],
				"\u2028",
			], {
				"#def": 15
				a:      "tab\there"
				for:    null
				long_field_name: null: "#{hash}"
				v: {}
			},
			0,
			[
				"""
					multi
					line

					""",
			], [{
				true: 42
			}, [
				false,
				false,
				1e+2,
				"\u0001",
				"back\\slash",
				'b\x00y',
				12345678901234567890,
				"hello world",
				12345678901234567890,
				'bytes',
				1e+2,
				true,
				"",
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				12345678901234567890,
				"#{hash}",
				"\u2028",
				null,
				42,
				1,
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				1,
				0.000001,
				"\u0001",
				"\\(not interp)",
				'é',
				1,
				-2.5e-8,
				'bytes',
				false,
				"",
				null,
				null,
				"#{hash}",
				null,
				1e+2,
				"#{hash}",
				"\u2028",
				"'single'",
				null,
			]], {
				"": null: 1
				if: false
				ü: {
					$dollar: null
					UPPER:   1000
					a:       0.000001
					if:      ""
					ü:       false
				}
			},
			"\u0001",
			true,
			[], [
				1,
				['b\x00y', 'bytes'], {
					long_field_name: 0.000001
					v:               1e+3
				},
				null,
				[
					"""
						multi
						line
						""",
				]
			]
		]
		b: true: 16
		"needs-quote": {}
		null:          'é'
		true: {
			name: {
				v: -7
				ü: x: "hello world"
			}
			"needs-quote": false
			true: [
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				["'single'", "q\"uote", "é", false, 'b\x00y'],
			]
		}
	}
}
