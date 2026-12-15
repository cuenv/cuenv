package example

#IntOrString: matchN(1, [int, string])
#Choice: matchN(1, [{http!: int}, {name!: string}])

result: {
    ports: [#IntOrString & 8080, "http" & #IntOrString]
    choice: #Choice & {http: 80}
    overlap: matchN(>=1, [int, number]) & 42
    flag: bool & matchN(1, [true, false]) & true
    negative: matchN(0, [string, >0]) & -1
    nested: matchN(1, [[int], [string]]) & ["x"]
    untouched: matchN(1, [{extra: 1}]) & {}
}
