module: "example.com/m"
language: version: "v0.18.0"
deps: {
	"a.example@v0": v: "v0.2.9"
	"a.example@v1": v: "v1.3.9"
}
custom: "x.example": {
	"": 1
	a: name: 12345678901234567890
	if:            "x"
	"needs-quote": []
	true: if: 1e+2
}
