module: "x.example/deep/path@v2"
language: version: "v0.9.0"
custom: "x.example": {
	name:          []
	"needs-quote": 'é'
	true: [
		null,
		[["'single'", 0, false, 'é', -2.5e-8, "#{hash}", 'b\x00y', 1e+3, "q\"uote", "", "q\"uote", true], {}, 'é'], [
			[
				"q\"uote",
				false,
				null,
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				null,
				"é",
				"\u0001",
				null,
				null,
				'b\x00y',
				-2.5e-8,
				-1,
			], {
				$dollar:      null
				"_hidden":    'bytes'
				if:           "\u0001"
				"with space": 'b\x00y'
				x:            true
			}, [], [false],
			null
		],
		false,
		[true],
		"\u2028",
		false,
		{},
		null,
		true,
		true,
		"back\\slash"
	]
}
