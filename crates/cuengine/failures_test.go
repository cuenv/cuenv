package main

import (
	"encoding/json"
	"strings"
	"testing"
)

func writeTwoErrorModule(t *testing.T) string {
	t.Helper()
	return writeCueModule(t, map[string]string{
		"broken/values.cue": packageSource("#Config: close({size: int, name: string})\n" +
			"config: #Config & {sise: 1, nmae: \"x\"}"),
	})
}

func TestInstanceFailures_ReportEveryErrorWithItsPosition(t *testing.T) {
	// A plain %v of a CUE error list prints only its first error and no
	// positions; both misspelled fields must be named, with file and line.
	moduleRoot := writeTwoErrorModule(t)
	strict := evaluation{
		moduleRoot:       moduleRoot,
		recursive:        true,
		packageName:      packageNamed(testPackageName),
		instanceFailures: InstanceFailuresFail,
	}
	bridgeError := strict.failure(t)
	assertContains(t, bridgeError.Message,
		"1 instance(s) could not be evaluated",
		"broken: config.",
		"config.sise: field not allowed",
		"config.nmae: field not allowed",
		"./broken/values.cue:4:",
	)
	if strings.Contains(bridgeError.Message, moduleRoot) {
		t.Errorf("positions should be relative to the module root: %s", bridgeError.Message)
	}
	if bridgeError.Hint != nil {
		t.Errorf("evaluation failures carry no hint, got %q", *bridgeError.Hint)
	}
}

func TestNoInstanceEvaluated_ListsTheFailuresInTheMessage(t *testing.T) {
	// With the default policy, a module where nothing evaluates fails with
	// every error in the message rather than a debugging hint.
	moduleRoot := writeTwoErrorModule(t)
	bridgeError := evaluation{moduleRoot: moduleRoot, recursive: true}.failure(t)
	assertErrorCode(t, bridgeError, ErrorCodeBuildValue)
	assertContains(t, bridgeError.Message,
		"No instances could be evaluated:",
		"config.sise: field not allowed",
		"config.nmae: field not allowed",
	)
	if bridgeError.Hint != nil {
		t.Errorf("evaluation failures carry no hint, got %q", *bridgeError.Hint)
	}
}

// Structured failures ---------------------------------------------------------

func failedInstances(t *testing.T, files map[string]string) []FailedInstance {
	t.Helper()
	bridgeError := evaluation{
		moduleRoot:       writeCueModule(t, files),
		recursive:        true,
		packageScope:     "all",
		instanceFailures: InstanceFailuresFail,
	}.failure(t)
	return bridgeError.Failures
}

func TestFailures_AnUnresolvedImportNamesItsPackageAndPosition(t *testing.T) {
	failures := failedInstances(t, map[string]string{
		"app/env.cue": "package app\n\nimport \"registry.terraform.io/acme/cloud/resources/vm\"\n\nvalue: vm.size\n",
		"ok/env.cue":  "package ok\n\nvalue: 1\n",
	})
	if len(failures) != 1 || failures[0].Instance != "app:app" {
		t.Fatalf("expected app:app to fail alone, got %+v", failures)
	}
	want := Diagnostic{Kind: DiagnosticImport, File: "app/env.cue", Line: 3, Column: 8, ImportPath: "registry.terraform.io/acme/cloud/resources/vm"}
	if len(failures[0].Diagnostics) != 1 || failures[0].Diagnostics[0] != want {
		t.Fatalf("expected %+v, got %+v", want, failures[0].Diagnostics)
	}
}

func TestFailures_ASyntaxErrorNamesItsPositionOnly(t *testing.T) {
	failures := failedInstances(t, map[string]string{
		"app/env.cue": "package app\n\nsecret: \"hunter2\" \"again\"\n",
	})
	if len(failures) != 1 || len(failures[0].Diagnostics) != 1 {
		t.Fatalf("expected one syntax diagnostic, got %+v", failures)
	}
	got := failures[0].Diagnostics[0]
	if got.Kind != DiagnosticSyntax || got.File != "app/env.cue" || got.Line != 3 || got.ImportPath != "" {
		t.Errorf("unexpected diagnostic %+v", got)
	}
	encoded, err := json.Marshal(failures)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(encoded), "hunter2") {
		t.Errorf("a diagnostic must not carry configuration text: %s", encoded)
	}
}

func TestFailures_AValueConflictIsNamedWithoutDiagnostics(t *testing.T) {
	failures := failedInstances(t, map[string]string{
		"app/env.cue": "package app\n\nname: \"hunter2\"\nname: \"other\"\n",
	})
	if len(failures) != 1 || failures[0].Instance != "app:app" {
		t.Fatalf("expected app:app to fail, got %+v", failures)
	}
	if len(failures[0].Diagnostics) != 0 {
		t.Errorf("a value conflict has nothing safe to show, got %+v", failures[0].Diagnostics)
	}
}
