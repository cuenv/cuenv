#Task: {command!: string}
#Group: {type: "group", tasks: [...(#Task | #Group | #Sequence)]}
#Sequence: [...(#Task | #Group | #Sequence)]
#List: {head: int, tail?: #List}
#Cycle: {next: #Cycle}
_cycle: #Cycle

result: {
	pipeline: (#Task | #Group | #Sequence) & [
		{command: "echo first"},
		{command: "echo \(pipeline[0].command)"},
	]
	recursive: #List & {head: 1, tail: {head: 2}}
	cycleRejected: _cycle == _|_
}
