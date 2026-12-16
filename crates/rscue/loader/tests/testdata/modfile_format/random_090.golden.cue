module: "example.com/m@v0"
language: version: "v0.9.0"
custom: {
	"other.example/tool": {
		"": [
			'é',
			false,
			42,
			5,
			{
				if:            {}
				name:          "'single'"
				"needs-quote": [true, false]
				v:             "'single'"
				ü:             'é'
			}
		]
		"_hidden": {
			$dollar: {}
			a: [{
				"#def":          0
				UPPER:           'é'
				long_field_name: null
				x:               'b\x00y'
				x1:              true
			}]
			for: [
				1,
				[true, 1.5],
				1000,
				{"with space": 'bytes'}, [
					"q\"uote",
					false,
					"""
						multi
						line

						""",
					"""
						multi
						line
						""",
					true,
					"back\\slash",
					1000,
					false,
					true,
					"""
						multi
						line
						""",
					42,
					"""
						multi
						line

						""",
				], ["x", 'b\x00y', true],
				0.000001,
				1.5,
				{
					name: 1e+2
					null: """
						multi
						line

						"""
				},
				1,
				{
					$dollar:   "q\"uote"
					"_hidden": "#{hash}"
					for:       "\u0001"
				},
				42,
				{
					"_hidden": """
						multi
						line

						"""
					long_field_name: 'bytes'
					"needs-quote":   "\u0001"
				},
				'bytes',
				{
					"": 'é'
					a:  true
				}, {true: "\\(not interp)"}, ["\u2028"], {ü: -2.5e-8},
				"#{hash}",
				1,
				[1, "x"],
				"#{hash}",
				["\u0001", 'b\x00y'],
				false,
				{
					true:         "\u2028"
					"with space": false
				},
				"""
					multi
					line

					""",
				'é',
				['é', 1000, "#{hash}", "\u2028", 'b\x00y'],
				null,
				{
					$dollar: """
						multi
						line

						"""
					if: -1
					v:  null
					x1: "back\\slash"
					ü:  true
				},
				'é',
				null,
				"q\"uote",
				[], [],
				"q\"uote",
				[1e+2], {
					b:            -7
					if:           ""
					name:         'é'
					"with space": 'é'
					ü:            'bytes'
				},
				false,
				[1e+2, -7, 5, 12345678901234567890, 'é', 'é', 0.000001, 'bytes', "é", false, 'b\x00y', 16]
			]
			name: "é"
			v: [
				true,
				[],
				false,
				{},
				"hello world",
				1,
				"é",
				[true, 'é', -1, 'b\x00y', 'b\x00y'], {
					b:    null
					true: "hello world"
					v:    null
				},
				0.000001,
				{}, [false],
				12345678901234567890,
				"hello world",
				"back\\slash",
				"""
					multi
					line

					""",
				{}, [""], [null],
				1.5,
				"\u2028",
				{
					UPPER: "q\"uote"
					name:  "'single'"
				},
				"",
				"#{hash}",
				true,
				null,
				true,
				"'single'",
				false,
				"hello world",
				-1,
				[
					"\u2028",
					"""
						multi
						line
						""",
					true,
					"\\(not interp)",
					'bytes',
					12345678901234567890,
					-1,
					1,
					false,
					false,
					"\u2028",
					"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				], {},
				null,
				{
					"_hidden":       "hello world"
					long_field_name: "x"
					"needs-quote":   'é'
					v:               "x"
					"with space":    false
				}, {x: "\u2028"}, {},
				"q\"uote",
				[0], [true]
			]
		}
		name: null
	}
	"x.example": name: for: 0
}
