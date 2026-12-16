module: "example.com/a@v0"
language: version: "v0.18.0"
custom: x: {
    scalar: { 123 }
    repeated: { 1, 1 }
    list: { [1] }
    repeatedList: { [1], [1] }
    nested: { { 1 } }
    optional: { true, ignored?: 2 }
    hidden: { null, _ignored: 2 }
}
