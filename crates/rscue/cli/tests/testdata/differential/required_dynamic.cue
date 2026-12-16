many: {
	for k in ["a", "b"] {
		(k)!: 123
	}
}
result: many.a == _|_ && many.b == _|_
