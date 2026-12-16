module: "test.example/root"
language: version: "v0.18.0"
custom: a: {raw: #"""
é \n \#u0061
text
"""#, hex: '\x41', octal: '\101'}
