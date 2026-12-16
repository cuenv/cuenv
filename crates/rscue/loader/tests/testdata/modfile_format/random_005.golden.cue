module: "example.com/m@v0"
language: version: "v0.18.0"
source: kind:      "self"
custom: {
	"a.example": {
		UPPER: [16, ["#{hash}", 12345678901234567890, "", {true: 12345678901234567890}, 1e+3]]
		for:   "tab\there"
		null:  15
	}
	"x.example": x: 'bytes'
}
