package main

import (
	"encoding/json"
	"errors"
	"path/filepath"
	"sort"
	"strconv"
	"strings"

	"cuelang.org/go/cue"
	"cuelang.org/go/cue/ast"
	"cuelang.org/go/cue/build"
	cueerrors "cuelang.org/go/cue/errors"
	"cuelang.org/go/cue/load"
	"cuelang.org/go/cue/parser"
	"cuelang.org/go/cue/token"
)

// Diagnostic kinds a failed instance reports without its message.
const (
	// DiagnosticImport is a package that could not be resolved.
	DiagnosticImport = "import"
	// DiagnosticSyntax is a file that could not be parsed.
	DiagnosticSyntax = "syntax"
)

// Diagnostic is one error of a failed instance reduced to what is safe to show
// without the CUE message: a kind and a position, plus the import path an
// import failure names. The message of any other error can carry the keys and
// values of the configuration, and never leaves the bridge this way.
type Diagnostic struct {
	Kind       string `json:"kind"`
	File       string `json:"file"`
	Line       int    `json:"line"`
	Column     int    `json:"column"`
	ImportPath string `json:"importPath,omitempty"`
}

// FailedInstance names an instance that could not be evaluated, with the
// diagnostics of its errors that are safe to show. Diagnostics is empty when
// none of its errors is.
type FailedInstance struct {
	Instance    string       `json:"instance"`
	Diagnostics []Diagnostic `json:"diagnostics,omitempty"`
}

// failureStage says where an instance failed: the loader reports syntax and
// import errors, the build everything else.
type failureStage int

const (
	stageLoad failureStage = iota
	stageBuild
)

// failureRecorder renders instance failures and keeps their structured form.
type failureRecorder struct {
	failed []FailedInstance
}

// record renders the failure of the instance key as [instanceFailure] does and
// remembers it with its safe diagnostics.
func (r *failureRecorder) record(stage failureStage, key string, err error, moduleRoot string) string {
	r.failed = append(r.failed, FailedInstance{
		Instance:    key,
		Diagnostics: safeDiagnostics(stage, err, moduleRoot),
	})
	return instanceFailure(key, err, moduleRoot)
}

// failures returns the recorded failures sorted by instance.
func (r *failureRecorder) failures() []FailedInstance {
	sorted := append([]FailedInstance{}, r.failed...)
	sort.Slice(sorted, func(i, j int) bool { return sorted[i].Instance < sorted[j].Instance })
	return sorted
}

// safeDiagnostics reduces err to the diagnostics that carry no configuration
// values: unresolved imports (by the typed loader error, not by its text) and
// files that do not parse (found by parsing the file again).
func safeDiagnostics(stage failureStage, err error, moduleRoot string) []Diagnostic {
	var diagnostics []Diagnostic
	for _, e := range cueerrors.Errors(err) {
		position := e.Position()
		if !position.IsValid() {
			if inputs := e.InputPositions(); len(inputs) > 0 {
				position = inputs[0]
			}
		}
		if !position.IsValid() {
			continue
		}
		var packageError *load.PackageError
		if errors.As(e, &packageError) {
			if path, ok := importAt(position); ok {
				diagnostics = append(diagnostics, diagnosticAt(DiagnosticImport, position, moduleRoot, path))
			}
			continue
		}
		if stage == stageLoad && failsToParse(position) {
			diagnostics = append(diagnostics, diagnosticAt(DiagnosticSyntax, position, moduleRoot, ""))
		}
	}
	return diagnostics
}

func diagnosticAt(kind string, position token.Pos, moduleRoot, importPath string) Diagnostic {
	file := position.Filename()
	if relative, err := filepath.Rel(moduleRoot, file); err == nil && !strings.HasPrefix(relative, "..") {
		file = filepath.ToSlash(relative)
	}
	return Diagnostic{
		Kind:       kind,
		File:       file,
		Line:       position.Line(),
		Column:     position.Column(),
		ImportPath: importPath,
	}
}

// importAt is the import path written at position: the loader's error names
// the import's position, and the path is read from the user's file rather than
// from the error's text.
func importAt(position token.Pos) (string, bool) {
	file, err := parser.ParseFile(position.Filename(), nil, parser.ImportsOnly)
	if file == nil || err != nil {
		return "", false
	}
	for _, declaration := range file.Decls {
		imports, ok := declaration.(*ast.ImportDecl)
		if !ok {
			continue
		}
		for _, spec := range imports.Specs {
			if spec.Path != nil && spec.Path.Pos().Line() == position.Line() {
				if path, err := strconv.Unquote(spec.Path.Value); err == nil {
					return path, true
				}
			}
		}
	}
	return "", false
}

// failsToParse reports whether the file at position does not parse.
func failsToParse(position token.Pos) bool {
	if position.Filename() == "" {
		return false
	}
	_, err := parser.ParseFile(position.Filename(), nil)
	return err != nil
}

// errorDetails renders every error in err with its source positions, as the
// cue command line tool prints them. Positions are relative to moduleRoot.
// A plain %v would print only the first error of a list ("… (and 3 more
// errors)") and no positions.
func errorDetails(err error, moduleRoot string) string {
	return strings.TrimSpace(cueerrors.Details(err, &cueerrors.Config{Cwd: moduleRoot, ToSlash: true}))
}

// instanceFailure formats one failed instance as "<key>: <details>", with
// every continuation line indented so each instance's block stays together
// in a list of failures.
func instanceFailure(key string, err error, moduleRoot string) string {
	details := errorDetails(err, moduleRoot)
	return key + ": " + strings.ReplaceAll(details, "\n", "\n  ")
}

// allErrors returns every error of a value whose Err is set. Err reports the
// first error that made the value fail; Validate collects them all (for
// example one per misspelled field), which is what a user fixing the file
// needs to see. Incomplete values are not errors here: they are reported by
// concretePaths or appear as null in the lenient export, as before.
func allErrors(v cue.Value) error {
	if err := v.Validate(); err != nil {
		return err
	}
	return v.Err()
}

// exportsField reports whether an export includes the top-level field: no
// projection (the whole instance), or a projected path starting at the field.
// An empty field is never exported.
func exportsField(exportPaths []projectionPath, field string) bool {
	if field == "" {
		return false
	}
	if len(exportPaths) == 0 {
		return true
	}
	for _, projection := range exportPaths {
		if projection.labels[0] == field {
			return true
		}
	}
	return false
}

// emptyResultResponse is the success envelope for a query that matched no
// instance, keeping reported skipped directories.
func emptyResultResponse(skipped []SkippedDirectory) string {
	payload, err := json.Marshal(ModuleResult{
		Instances:          map[string]json.RawMessage{},
		Projects:           []string{},
		SkippedDirectories: skipped,
	})
	if err != nil {
		return createErrorResponse(ErrorCodeJSONMarshal, "Failed to marshal module result: "+err.Error(), nil)
	}
	return createSuccessResponse(string(payload))
}

// withoutEmptyInstances drops instances without CUE files of their own.
//
// CUE's "./..." walk leaves directories without files out silently; an
// explicit directory list (see recursiveDirectories) returns them as
// NoFilesError instances instead. Loading every package ("*") also yields an
// anonymous ("_") instance with no files next to each package directory;
// it would only ever evaluate to an empty value.
func withoutEmptyInstances(instances []*build.Instance) []*build.Instance {
	kept := instances[:0]
	for _, inst := range instances {
		var noFiles *load.NoFilesError
		if inst.Err != nil && len(inst.InvalidFiles) == 0 && errors.As(inst.Err, &noFiles) {
			continue
		}
		if inst.Err == nil && inst.PkgName == "_" && len(inst.Files) == 0 && len(inst.BuildFiles) == 0 {
			continue
		}
		kept = append(kept, inst)
	}
	return kept
}
