The stable fixtures (`../stable`) as the last release shipped them.
`cuenv release prepare` replaces this directory's only subdirectory with a
copy for the release it prepares; `ci.schema-compat` evaluates it against the
schema of the commit under test. Do not edit it to make a break pass: record
the deprecation instead (`docs/src/content/docs/reference/stability.md`).

The first copy is the 1.0 candidate, labelled with the last release before 1.0.
Until 1.0 ships it can be rewritten with the change that needs it.
