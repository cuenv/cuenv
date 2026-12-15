module: "foo.com"
language: version: "v0.9.0"
custom: legacy: {
	b: '\xff'
	e: {}
	l: [1, "two", [3], {x: null}]
	m: """
		multi
		line
		"""
	r: "raw\\n"
	s: """
		a
		b\t"q" é
		"""
	u: "😀"
}
