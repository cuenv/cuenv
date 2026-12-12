module: "x.example/deep/path@v2"
language: version: "v0.9.0"
custom: {
	legacy: long_field_name: [
		{
			$dollar:         ["", true, false]
			long_field_name: "\\(not interp)"
			name:            [-7, 5, true]
			"with space":    ['é']
			ü:               "\u0001"
		}, {
			a: [
				1e+2,
				"""
					multi
					line
					""",
			]
		},
		42,
		null,
		[[
			"hello world",
			null,
			-7,
		], [
			'bytes',
			"#{hash}",
			true,
			'b\x00y',
			null,
			true,
			"x",
			"'single'",
			"\\(not interp)",
			'é',
			1e+2,
			"",
			'b\x00y',
			'é',
			1e+2,
			'bytes',
			null,
			"tab\there",
			"q\"uote",
			null,
			"é",
			"\u2028",
			-1,
			"q\"uote",
			true,
			"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
			'b\x00y',
			1,
			42,
			true,
			"q\"uote",
			"q\"uote",
			"",
			0,
			"é",
			1e+2,
			"q\"uote",
			false,
			"tab\there",
			null,
		]],
		-1,
		false,
		[],
		15,
		"\u2028",
		'bytes',
		{
			if: "é"
			ü: v: null
		}
	]
	"x.example": ü: null
}
