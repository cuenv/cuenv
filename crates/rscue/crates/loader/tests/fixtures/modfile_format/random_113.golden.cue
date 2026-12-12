module: "example.com/m"
language: version: "v0.18.0"
deps: {
	"a.example@v0": {
		v:       "v0.2.10"
		default: true
	}
	"b.example/x@v0": v: "v0.0.6"
	"foo.example/bar@v0": {
		v:       "v0.3.6"
		default: true
	}
	"foo.example/bar@v1": v:                 "v1.1.7"
	"z.example/very/long/module/path@v1": v: "v1.1.9"
}
custom: "other.example/tool": {
	"#def": [[[], 1000]]
	b: [
		false,
		{v: false}, [],
		"\u0001",
		"",
		{
			null:         [1e+2]
			v:            'é'
			"with space": null
		}, {
			"_hidden":    -1
			v:            [5, -1, false, 'b\x00y', 12345678901234567890]
			"with space": {}
			x: "_hidden": 0
			x1: "back\\slash"
		},
		false,
		[
			"""
				multi
				line
				""",
			"q\"uote",
		],
		false,
		[
			{
				long_field_name: "\u2028"
				null:            12345678901234567890
				x:               1e+2
			}, ['bytes', true], {$dollar: "q\"uote"},
			null,
			15,
			true,
			[false, false, "#{hash}", null, 'b\x00y', 1000, 'é', null, 'é', 'bytes', null, "'single'"],
			false,
			"tab\there",
			[null, 1e+2], [
				"é",
				false,
				"tab\there",
				1e+2,
				null,
				null,
				false,
				"x",
				false,
				'bytes',
				"\\(not interp)",
				'bytes',
				null,
				"x",
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				'bytes',
				"#{hash}",
				'é',
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				"\u0001",
				'b\x00y',
				"q\"uote",
				"\u0001",
				false,
				false,
				'bytes',
				"hello world",
				'bytes',
				'é',
				null,
				"hello world",
				"""
					multi
					line

					""",
				"tab\there",
				"x",
				"x",
				1e+3,
				"""
					multi
					line
					""",
				"back\\slash",
				"",
				-1,
			],
			'é'
		], {
			UPPER: true
			b:     ["back\\slash", "x", false]
			if:    ['é', 'b\x00y', 12345678901234567890, "#{hash}", null]
		},
		"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
		{},
		1,
		{},
		1,
		'bytes',
		[
			null,
			"""
				multi
				line

				""",
			{
				"":              -7
				"#def":          "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
				b:               5
				if:              -7
				long_field_name: "'single'"
			},
			1e+3,
			"\\(not interp)"
		],
		"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
		"",
		{},
		null,
		{name: 1.5}, {
			$dollar: "x"
			for:     [false]
		}, {
			a: [null]
			for: "with space": 1
		}, [
			["back\\slash", "x", 1.5, "q\"uote", true, 'b\x00y', true, 'bytes', "q\"uote", 0, 1, null],
			"\\(not interp)",
		],
		-1,
		'b\x00y',
		"tab\there",
		{name: UPPER: "'single'"}, [], [
			[false, null, null, 'é', 12345678901234567890, false, "back\\slash", 'b\x00y', -2.5e-8, 42, 0, true],
		],
		'b\x00y',
		{
			long_field_name: [
				'b\x00y',
				'bytes',
				12345678901234567890,
				false,
				null,
				1,
				false,
				"back\\slash",
				"""
					multi
					line
					""",
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				-1,
				42,
			]
			name: null
			"needs-quote": [
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				1e+2,
				-7,
				false,
				"\u2028",
			]
			true: "\u0001"
			x:    "\u2028"
		},
		'bytes',
		"x",
		'é',
		null,
		"#{hash}"
	]
}
