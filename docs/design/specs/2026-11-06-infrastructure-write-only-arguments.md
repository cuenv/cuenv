# Write-only infrastructure resource arguments

Issue: [#571](https://code.rawkode.dev/cuenv/monorepo/-/issues/571).
Dependency [#570](https://code.rawkode.dev/cuenv/monorepo/-/issues/570) is implemented by
`0eb7da22` / [#572](https://github.com/cuenv/cuenv/pull/572).
Infrastructure remains experimental.

## Native provider arguments

Preserve the provider's Terraform attribute names and compose input constraints:

```cue
#Value: string | #Secret
#WriteOnly: #Secret & {writeOnly: true}

value_wo: #Value & #WriteOnly & schema.#OnePasswordRef & {
    ref: "op://Infrastructure/Cloudflare root/credential"
}
```

Generated configuration supplies `#Value & #WriteOnly` on the native write-only
string field. Users write `value_wo: schema.#WriteOnly & <secret>`, with the
provider's companion version argument separately. cuenv currently requires a
secret descriptor; Terraform itself also permits literal write-only input.
The marker survives CUE export but never reaches the resolver or provider as metadata.

The live attribute's `write_only` flag is authoritative for every provider and
resource. An ordinary `value` and a write-only `value_wo` remain independent
arguments, and provider validation owns any conflict between them. Attribute
suffixes have no semantic meaning to cuenv. A write-only field without `_wo`
works identically, and an ordinary field ending in `_wo` remains ordinary.
Requiredness, nested paths, state and outputs all retain the original schema;
write-only attributes never become output reference sources or destinations.
Marking an ordinary string as write-only fails during classification, before
secret resolution or provider configuration/resource calls.

This replaces 0.69.0's limited logical aliases. There is no alias table, schema
projection, inferred pairing or configuration-path translation. Existing alias
users must use the provider's native write-only field. No lockfile format change
or state migration is needed. Managed write-only schemas use contract marker 2
in the schema digest to fence generated configurations from older runtimes,
including the contract-1 runtime in 0.69.0.
Affected existing pins require `cuenv infrastructure provider add <source>@<same-version>`;
`cuenv sync` and `infra init` re-pin this digest when the pinned archive is unchanged (the schema is then digested differently by cuenv, not changed by the provider). Providers without write-only
attributes retain their existing digest rules. Declarations with neither an applicable lock pin nor `schemaDigest` have
no downgrade fence: use a compatible cuenv build for every plan/apply.

## Execution and persistence

- Classification retains native provider paths and the original marked descriptor
  for CUE specialization/integrity checks. No paths are translated.
  Resolver payloads and memoization identity omit the marker, so one descriptor
  shared by ordinary and write-only arguments resolves once per command.
- Declaration validation keeps secrets unknown. Plan/apply resolve lazily after
  CUE evaluation and register values before giving them to a provider. Destroy,
  import, state commands and unlock never resolve resource argument secrets.
- Proposed state always has null at write-only slots. Strict validation checks
  every schema-marked slot, including unconfigured ones, on initial/final/create/
  replacement/destroy plans, upgrades, refreshes, imports and apply responses.
  Unknown leaves and unknown containers holding write-only descendants fail;
  null containers are allowed. Legacy-provider tolerance cannot bypass this.
- Reject an invalid apply response before compatibility fallback, tainting,
  `unknown_as_null`, state construction or recovery writes. Abort later mutations,
  retain prior state, and preserve replacement deletion aftermath. The remote
  object may already have changed; no rollback or recovery file is claimed.
- The confirmed plan retains null write-only configuration slots, descriptor/path
  metadata, and no write-only values in its digest or public debug output. Apply
  reconstructs RPC configuration from the command's memoized secret values and
  checks cancellation again before mutation.
- Preserve a provider's replacement request at a write-only path or its containing
  object even when both state values compare equal as null. Create-time spurious
  replacement paths remain ignored as before.
- The digest domain remains version 5 and includes structured provider paths and
  presence, never write-only values, descriptor payloads or their hashes.
  Text plans show `value_wo = (write-only)`; JSON plans remain value-free.

**Rotation is manual.** A changed secret without a changed companion version does
not plan an update. cuenv does not infer version arguments or create fingerprints.
Switching an old persisted argument to write-only does not erase historical state.
Providers remain trusted programs: opaque private bytes and unrelated attributes
cannot be audited for arbitrary encodings of a value.

## Diagnostics and unsupported contexts

The ordinary event registry ignores strings shorter than four bytes. Each
provider therefore owns extra protection for every nonempty write-only value,
line fragment, JSON/debug escape, and Go JSON escape (including U+2028/U+2029).
A matching provider string is suppressed whole to avoid exposing fragments from
overlapping secrets or disrupting the ordinary redactor. This covers diagnostics,
paths, gRPC failures, live logs and retained logs; it expires with the provider.
Request and apply-step `Debug` output omits private payload bytes.

Numbers, booleans, structured write-only values, set elements, provider/data inputs
and ephemeral resources are outside this increment. Descriptor-shaped markers in
unsupported/dynamic positions fail closed. Ordinary schema-defined fields named
`writeOnly` or `resolver` keep their normal meanings. Ordinary environment/state
secret deserialization rejects the reserved marker instead of ignoring it.

## Validation and adversarial review

Focused tests cover schema/classification, null-state construction, generated
CUE types, digest behavior, malformed markers, nested requiredness, unknown
containers, replacement paths, provider receipt, manual rotation, short/escaped
redaction, failed create/update state rejection, and recovery-file absence.
The generated CLI lifecycle checks the actual `#WriteOnly & #ExecSecret`
composition on native fields, value-free plans/state pull, ordinary-field marker
and literal rejection before resolution, and
resolver-free state/destroy operations. The existing fake-provider wrapper injects
invalid MessagePack/JSON/unknown states after the Plugin Framework's own checks.

Parallel security, operations, Terraform protocol, CUE/schema and maintainer
reviews identified and drove fixes for unknown ancestors, nested requiredness,
ordinary `writeOnly` field compatibility, null replacement paths, redactor overlap
and Unicode escaping, and descriptor identity preservation. Findings and final
validation results are recorded in the pull request.

The native-name correction was reviewed by the same five personas. Confirmed
findings: marker eligibility must move into schema classification when removing
the binding pass; names must not grant semantics; ordinary and write-only fields
must remain independent; the digest must fence contract 1; optional null is absence, while required null
and invalid write-only schemas still fail. All are addressed by
the correction and its regression tests.

Run focused Nix development-shell tests/clippy and the infrastructure end-to-end
flake check, schema documentation validation and formatting. Cross-crate runtime
and provider-boundary changes trigger the final
`nix flake check -L --accept-flake-config` gate before review readiness.

Automatic versioning, companion-name inference, non-string secret conversion,
ephemeral resources and set support remain deferred.

## Output references at write-only arguments (#796)

A write-only string argument also accepts a native output reference or a string
expression over outputs (`#Format`, `#Sha256`, `#Base64`, `#Join`), as Terraform's
write-only arguments accept any non-ephemeral value. No schema syntax is added:
the generated field becomes `(#Value & #WriteOnly) | #String`, which only widens
the accepted values, so the digest contract stays 2 and older runtimes fail
closed with their existing "requires #WriteOnly and a secret descriptor" error.

- Classification: `ReferenceDestination` marks a destination write-only from the
  live schema flag. The leaf must be a string; a write-only attribute cannot be
  traversed. `ResourceOutputReference::write_only` records it, and the secret
  walker accepts the null placeholder there.
- Dependencies: unchanged. The reference infers the edge, so the producer is
  applied first.
- Planning: a known output is filled into the configuration given to the
  provider for validation and planning, exactly as a secret is; an unknown one
  stays unknown. Retained step configurations and the confirmed plan hold null
  at the slot (`without_write_only_values`). Text plans show `(write-only)`; the
  digest covers the reference identity, never a value.
- Apply: a consumer with a write-only reference always takes the final-plan path
  (`needs_final_plan`), which reads the recorded outputs of its sources, evaluates
  the expression, and sends the value to validation, the final plan and apply.
  The value is registered with the provider's write-only redactor and the
  destination attribute is marked sensitive.
- Rotation is unchanged: only `*_wo_version` triggers an update.
- Unsupported: data sources and provider configuration (refused with the existing
  message), non-string arguments, sets.

Terraform comparison: Terraform sends the write-only value to the provider in
plan RPCs as well and re-sends it on every operation. cuenv sends it during
planning when the output is known and in the apply path otherwise, and only for
resources that actually run.

## Ephemeral resources (#796 part 2)

`infrastructure.ephemeral.<name>: {provider, type, configuration}` declares a
Terraform ephemeral resource. Terraform opens these whenever a value is needed,
in plan or apply, and defers them to apply when an input is unknown. cuenv opens
them at apply only: planning validates the configuration
(`ValidateEphemeralResourceConfig`), keeps every output unknown, and never calls
`OpenEphemeralResource`. This keeps plan free of side effects and credentials;
the cost is that a provider cannot reject a value that only an open could reveal
until apply.

- Protocol: the hand-written prost messages in `protocol.rs` gain
  `ephemeral_resource_schemas` (field 8 of `GetProviderSchema`) and the
  Validate/Open/Renew/Close requests and responses for protocols 5 and 6
  (`optional bytes private`, `Timestamp renew_at`, `Deferred`).
- Graph: `SourceAddress::Ephemeral` joins resources and data sources. An
  ephemeral node has no schedule node. Consumers collapse it to the managed
  ancestors of its inputs, so they run after everything an open reads.
- Destinations: an ephemeral output may feed a write-only string argument of a
  managed resource or the configuration of another ephemeral resource, directly
  or through `#Format`, `#Sha256`, `#Base64`, `#Join`. Ordinary arguments, data
  sources and provider configuration are refused in `classified_graph`. A
  write-only destination never counts as an unknown destination, so an unknown
  ephemeral value forces no update: `*_wo_version` decides.
- Apply: `reference_output_value` opens the resource on first use, once per run
  (`OnceCell` per address; nested opens resolve the inputs first), after
  `ValidateEphemeralResourceConfig` on the final configuration. Returned
  sensitive attributes are registered for redaction before diagnostics are
  rendered. Null or unknown results and `Deferred` are errors. Whatever the
  provider opened is closed, newest first, when `converge` ends, whether the run
  succeeded, failed or was interrupted. A close failure fails an otherwise
  successful apply and is logged when the run already failed.
- Renewal: due leases (`renew_at` not in the future) are renewed when an output
  is read and before each operation, using the `private` bytes of the last
  response. This is not a background timer: one operation that outlasts a lease
  is not renewed during it.
- Never recorded: results are not in state, the plan, its digest (which covers
  only declarations and reference identities) or recovery files.
- Generated types: `ephemeral/<type>` packages with `#Ephemeral`; the schema
  digest includes ephemeral schemas only when there are any, so other providers
  keep their digest.
- Out of scope: provider-configuration destinations, `count`/`for_each`,
  `locals`, provider-requested deferral.
