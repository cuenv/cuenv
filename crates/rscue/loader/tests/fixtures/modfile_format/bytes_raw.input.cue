module: "test.example/root"
language: version: "v0.18.0"
custom: a: {b: 'ab\x00\xff', utf8: '\xc3\xbf', octal: '\377', newline: '\xff\n\x80', truncated: '\xe2\x82', replacement: '\ufffd'}
