module: "test.example/root"
language: version: "v0.18.0"
custom: a: {
	b: 'ab\x00\xff'
	newline: '''
		\xff
		\x80
		'''
	octal:       '\xff'
	replacement: '�'
	truncated:   '\xe2\x82'
	utf8:        'ÿ'
}
