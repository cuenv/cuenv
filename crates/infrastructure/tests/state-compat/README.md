# Infrastructure state written by released versions

Every file here is committed bytes written by a release's own code. They back
the promise in `docs/src/content/docs/reference/stability.md`: every 1.x release
reads every infrastructure state cuenv has written since 0.57.0. Do not
regenerate a file to make a test pass; a change that stops one loading is the
regression the tests are here to catch.

| Directory | What it holds | Written by |
| --- | --- | --- |
| `0.62.0`, `0.72.0`, `0.84.0`, `0.94.0` | `object-state.json`, `object-state-locked.json`, `unrecorded-change.json` | the release tag's `ObjectStateStore` and `UnrecordedStore` |
| `0.57.0`, `0.61.0`, `0.77.0`, `0.78.0` | `unrecorded-change.json` | the release tag's `UnrecordedStore` |
| `1.0` | the same three files, once with a field a later release added | the 1.0 development branch |
| `sql/0.59.0.sql`, `sql/0.61.0.sql`, `sql/0.94.0.sql` | a SQLite dump of the database | the release tag's `D1StateStore` over SQLite |

Object-storage state documents exist from 0.62.0 (the first release with the S3
and R2 backend), and recovery files from 0.57.0. Their code changed in the
releases listed, and the files were written by each. The SQL schema has two
versions: 0.57.0 shipped version 1 (the migration text is the same in 0.59.0,
the oldest release with the D1 test harness used below) and 0.61.0 added
version 2. Turso and D1 share the SQL and the schema, so the dumps cover both.
Nothing wrote state before 0.57.0.

## How they were made

For each release tag, check it out in its own worktree and run a throwaway
program that uses only that release's public API, with the same tenant and
records every time (`example.com/shop`, project `shop`, environment
`production`):

- Object state: start `FakeS3`, open an `ObjectStateStore`, take the lock as
  `ci@runner`, `put` `random_pet.mascot` and `cloudflare_dns_record.www`, copy
  the `state.json` object (that is `object-state-locked.json`), `unlock`, and
  copy it again (`object-state.json`).
- Recovery file: `UnrecordedStore::at(tempdir)` and `save` of the same
  `random_pet.mascot` with `RecordVersion::Absent`. The argument list of `save`
  differs between releases.
- SQL: in the release's `state::d1` tests, run `migrate`, take the lock, `put`
  two records through the SQLite-backed D1 stand-in, `unlock`, and dump every
  table as `CREATE TABLE` and `INSERT` statements with SQLite's `quote()`.

The test files that read them are `tests/state_compatibility.rs` and
`databases_written_by_released_versions_load_and_migrate` in
`src/state/d1/tests.rs`. A checkout does not keep file modes, so the recovery
test sets the modes the store insists on.
