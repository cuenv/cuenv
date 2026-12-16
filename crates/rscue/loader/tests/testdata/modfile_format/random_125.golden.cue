module: "example.com/m"
language: version: "v0.12.0"
source: kind:      "self"
custom: {
	"a.example": {
		if: 0
		long_field_name: [
			"""
				multi
				line
				""",
			{}, {"needs-quote": 0}, [{
				b: """
					multi
					line

					"""
			}, {
				if: "hello world"
			}, [
				"""
					multi
					line

					""",
				true,
				42,
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				"tab\there",
				"x",
				"é",
				"\\(not interp)",
				1,
				"x",
				1.5,
				0,
				1.5,
				'bytes',
				'bytes',
				"q\"uote",
				-7,
				"x",
				1.5,
				'é',
				42,
				"""
					multi
					line

					""",
				"é",
				null,
				"'single'",
				-7,
				"tab\there",
				-1,
				"\\(not interp)",
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				"""
					multi
					line

					""",
				"q\"uote",
				true,
				"\u2028",
				"q\"uote",
				true,
				-7,
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				"",
				0,
			], [
				"é",
			], {
				"":            true
				if:            null
				"needs-quote": "#{hash}"
				v:             'é'
				ü:             "'single'"
			}],
			"q\"uote"
		]
	}
	"other.example/tool": {
		$dollar: a: {}
		x: [{
			"_hidden": null
			null:      "é"
			ü:         [42, 5]
		}, {
			UPPER: "#{hash}"
			for:   [-7, "q\"uote", 1.5]
			x1:    {}
		}, [
			{}, {}, {
				"":    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
				UPPER: "back\\slash"
				true:  'bytes'
			}, [
				"x",
				42,
				0.000001,
				null,
				"x",
				null,
				null,
				true,
				"""
					multi
					line

					""",
				"""
					multi
					line

					""",
				"#{hash}",
				"é",
			],
			"'single'"
		]]
		ü: 'é'
	}
}
