//! `CUE_REGISTRY` `inline:` / `file:` / simple configuration parity with Go `cue`
//! (`cuelang.org/go/mod/modconfig`, `internal/mod/modresolve`).

use rscue_loader::{CueRegistryConfig, RegistryLocation};

struct LocArgs<'a0, 'a1, 'a2> {
    scheme: &'static str,
    host: &'a0 str,
    repository: &'a1 str,
    tag: &'a2 str,
}

fn loc(
    LocArgs {
        scheme,
        host,
        repository,
        tag,
    }: LocArgs<'_, '_, '_>,
) -> RegistryLocation {
    RegistryLocation {
        scheme,
        host: host.to_owned(),
        repository: repository.to_owned(),
        tag: tag.to_owned(),
    }
}

#[test]
fn inline_config_routes_longest_module_prefix() {
    let cfg = CueRegistryConfig::parse(
        r#"inline:
defaultRegistry: registry: "registry.somewhere"
moduleRegistries: {
	"example.com": registry: "r1.example/a/b+insecure"
	"example.com/foo": registry: "r2.example/xxx"
	"other.org": registry: "none"
}"#,
    )
    .unwrap();

    assert_eq!(
        cfg.resolve("example.com/foo/bar", "v0.1.0"),
        Some(loc(LocArgs {
            scheme: "https",
            host: "r2.example",
            repository: "xxx/example.com/foo/bar",
            tag: "v0.1.0"
        }))
    );
    assert_eq!(
        cfg.resolve("example.com/fooey", "v0.1.0"),
        Some(loc(LocArgs {
            scheme: "http",
            host: "r1.example",
            repository: "a/b/example.com/fooey",
            tag: "v0.1.0"
        }))
    );
    assert_eq!(
        cfg.resolve("github.com/x/y", "v1.2.3"),
        Some(loc(LocArgs {
            scheme: "https",
            host: "registry.somewhere",
            repository: "github.com/x/y",
            tag: "v1.2.3"
        }))
    );
    assert_eq!(cfg.resolve("other.org/z", "v0.0.1"), None);
}

const FOO_BAR_SHA256: &str = "dbf7edcf4f2656b247021ceb4752f7f960ef4853ca10167e4a42717f4c303348";

#[test]
fn inline_config_applies_path_encodings_and_tag_prefixes() {
    let resolve = |registry: &str| {
        CueRegistryConfig::parse(&format!("inline:{{\"defaultRegistry\": {{{registry}}}}}"))
            .unwrap()
            .resolve("example.com/foo/bar", "v0.2.0")
            .unwrap()
    };

    assert_eq!(
        resolve(r#""registry": "r.example/mods", "prefixForTags": "cue-""#),
        loc(LocArgs {
            scheme: "https",
            host: "r.example",
            repository: "mods/example.com/foo/bar",
            tag: "cue-v0.2.0"
        })
    );
    assert_eq!(
        resolve(r#""registry": "r.example/mods", "pathEncoding": "hashAsRepo""#),
        loc(LocArgs {
            scheme: "https",
            host: "r.example",
            repository: &format!("mods/{FOO_BAR_SHA256}"),
            tag: "v0.2.0"
        })
    );
    assert_eq!(
        resolve(
            r#""registry": "r.example/all", "pathEncoding": "hashAsTag", "prefixForTags": "p_""#
        ),
        loc(LocArgs {
            scheme: "https",
            host: "r.example",
            repository: "all",
            tag: &format!("p_{FOO_BAR_SHA256}-v0.2.0")
        })
    );
}

#[test]
fn strip_prefix_removes_matched_module_prefix() {
    let cfg = CueRegistryConfig::parse(
        r#"inline:moduleRegistries: "example.com/foo": {
	registry: "localhost:5000/repo"
	stripPrefix: true
}"#,
    )
    .unwrap();
    assert_eq!(
        cfg.resolve("example.com/foo/bar", "v1.0.0"),
        Some(loc(LocArgs {
            scheme: "http",
            host: "localhost:5000",
            repository: "repo/bar",
            tag: "v1.0.0"
        }))
    );
}

#[test]
fn empty_version_resolves_to_shared_tag_prefix() {
    let cfg = CueRegistryConfig::parse(
        r#"inline:defaultRegistry: {registry: "r.example", pathEncoding: "hashAsTag", prefixForTags: "x-"}"#,
    )
    .unwrap();
    assert_eq!(
        cfg.resolve("example.com/foo/bar", "").unwrap().tag,
        format!("x-{FOO_BAR_SHA256}-")
    );
}

#[test]
fn file_config_is_read_from_path() {
    let dir = std::env::temp_dir().join(format!("rscue-regcfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("registry.cue");
    std::fs::write(
        &path,
        "// registry routing\nmoduleRegistries: \"example.com\": registry: \"r1.example+insecure\"\n",
    )
    .unwrap();

    let cfg = CueRegistryConfig::parse(&format!("file:{}", path.display())).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(
        cfg.resolve("example.com/x", "v0.1.0"),
        Some(loc(LocArgs {
            scheme: "http",
            host: "r1.example",
            repository: "example.com/x",
            tag: "v0.1.0"
        }))
    );
    assert_eq!(
        cfg.resolve("cue.dev/x", "v0.1.0"),
        Some(loc(LocArgs {
            scheme: "https",
            host: "registry.cue.works",
            repository: "cue.dev/x",
            tag: "v0.1.0"
        }))
    );
}

#[test]
fn invalid_configurations_are_rejected_like_go_cue() {
    let cases = [
        ("inline:registiries: {}", "registiries: field not allowed"),
        (
            r#"inline:defaultRegistry: {registry: "foo.com", extra: 1}"#,
            "field not allowed",
        ),
        (
            r#"inline:defaultRegistry: {pathEncoding: "path"}"#,
            "registry: field is required",
        ),
        (
            r#"inline:defaultRegistry: registry: "badhost:""#,
            "invalid host name",
        ),
        (
            r#"inline:defaultRegistry: {registry: "ok.com/a", pathEncoding: "bogus"}"#,
            "invalid pathEncoding",
        ),
        (
            r#"inline:defaultRegistry: {registry: "ok.com", prefixForTags: "-bad"}"#,
            "invalid tag prefix",
        ),
        (
            r#"inline:defaultRegistry: {registry: "ok.com/a", pathEncoding: "hashAsTag", stripPrefix: true}"#,
            "cannot strip prefix unless using path encoding",
        ),
        (
            r#"inline:defaultRegistry: {registry: "ok.com", stripPrefix: true}"#,
            "requires a non-empty repository",
        ),
        (
            r#"inline:moduleRegistries: "a.com": registry: "ok.com+insecure"
defaultRegistry: registry: "ok.com""#,
            "specified both as secure and insecure",
        ),
        (
            "file:/nonexistent/rscue/registry.cue",
            "cannot read registry configuration",
        ),
        (
            "a.com=r1.example,a.com=r2.example",
            "duplicate module prefix",
        ),
        ("r1.example+bogus", "unknown suffix"),
        (
            r#"inline:defaultRegistry: {registry: "none", stripPrefix: true}"#,
            "requires a non-empty repository",
        ),
        (
            r#"inline:defaultRegistry: registry: "ok.com/A""#,
            "invalid reference syntax",
        ),
        (
            r#"inline:defaultRegistry: registry: "ok.com/foo:tag""#,
            "cannot have an associated tag or digest",
        ),
        ("ok.com/a/", "invalid reference syntax"),
        ("ok.com/a//b", "invalid reference syntax"),
        ("example.com/=r.example", "invalid module path"),
        ("Example.com=r.example", "invalid module path"),
        ("example=r.example", "invalid module path"),
        ("example.com/a_=r.example", "invalid module path"),
        (" r.example", "invalid host name"),
        ("   ", "invalid host name"),
        ("a.com/", "invalid reference syntax"),
        ("a.com/+insecure", "invalid reference syntax"),
        ("none+insecure", "invalid host name"),
        ("localhost", "invalid host name"),
        ("localhost/repo", "invalid host name"),
        ("myreg", "invalid host name"),
        ("[::1]foo", "invalid host name"),
        ("my_org.example/foo=r.example", "invalid module path"),
        ("example.com/con=r.example", "invalid module path"),
        ("con.com/foo=r.example", "invalid module path"),
        ("example.com/lpt9.x=r.example", "invalid module path"),
    ];
    let too_long = format!("r.example/{}", "a".repeat(256));
    let cases = cases
        .into_iter()
        .chain([(too_long.as_str(), "repository name too long")]);
    for (spec, want) in cases {
        let err = CueRegistryConfig::parse(spec).expect_err(spec).to_string();
        assert!(err.contains(want), "{spec}: got {err:?}, want {want:?}");
    }
}

#[test]
fn accepts_empty_tag_prefix_and_oci_repository_separators() {
    let cfg = CueRegistryConfig::parse(
        r#"inline:defaultRegistry: {registry: "ok.com/a__b-c.d/e--f", prefixForTags: ""}"#,
    )
    .unwrap();
    assert_eq!(
        cfg.resolve("example.com/x", "v0.1.0"),
        Some(loc(LocArgs {
            scheme: "https",
            host: "ok.com",
            repository: "a__b-c.d/e--f/example.com/x",
            tag: "v0.1.0"
        }))
    );
}

#[test]
fn simple_specs_match_go_host_and_prefix_forms() {
    let resolve = |spec: &str, module: &str| {
        CueRegistryConfig::parse(spec)
            .unwrap()
            .resolve(module, "v0.1.0")
    };

    assert_eq!(
        resolve("simple:", "example.com/x"),
        Some(loc(LocArgs {
            scheme: "https",
            host: "registry.cue.works",
            repository: "example.com/x",
            tag: "v0.1.0"
        }))
    );
    assert_eq!(
        resolve("simple:r.example", "example.com/x"),
        Some(loc(LocArgs {
            scheme: "https",
            host: "r.example",
            repository: "example.com/x",
            tag: "v0.1.0"
        }))
    );
    assert_eq!(
        resolve("myreg:5000", "example.com/x"),
        Some(loc(LocArgs {
            scheme: "https",
            host: "myreg:5000",
            repository: "example.com/x",
            tag: "v0.1.0"
        }))
    );
    assert_eq!(
        resolve("[::1]", "example.com/x"),
        Some(loc(LocArgs {
            scheme: "http",
            host: "[::1]",
            repository: "example.com/x",
            tag: "v0.1.0"
        }))
    );
    assert_eq!(
        resolve("[0:0:0:0:0:0:0:1]:5000", "example.com/x"),
        Some(loc(LocArgs {
            scheme: "http",
            host: "[0:0:0:0:0:0:0:1]:5000",
            repository: "example.com/x",
            tag: "v0.1.0"
        }))
    );
    assert_eq!(
        resolve(
            r#"inline:moduleRegistries: "example.com/x": {registry: "r.example/repo", stripPrefix: true}"#,
            "example.com/x",
        ),
        Some(loc(LocArgs {
            scheme: "https",
            host: "r.example",
            repository: "repo",
            tag: "v0.1.0"
        }))
    );
}

#[test]
fn accepts_go_valid_edge_cases() {
    let max_repo = format!("r.example/{}", "a".repeat(255));
    for spec in [
        max_repo.as_str(),
        "example.com/com0=r.example",
        "example.com/con1=r.example",
    ] {
        CueRegistryConfig::parse(spec).unwrap_or_else(|e| panic!("{spec}: {e}"));
    }
}

#[test]
fn optional_registry_routes_are_not_active() {
    let cfg = CueRegistryConfig::parse(
        r#"inline:
defaultRegistry: registry: "none"
moduleRegistries: {"example.com/team"?: {registry: "r.example/repo"}}"#,
    )
    .unwrap();
    assert_eq!(cfg.resolve("example.com/team/lib", "v0.1.0"), None);
}

#[test]
fn hash_as_repo_without_a_prefix_is_a_valid_repository() {
    let cfg = CueRegistryConfig::parse(
        r#"inline:defaultRegistry: {registry: "r.example", pathEncoding: "hashAsRepo"}"#,
    )
    .unwrap();
    assert_eq!(
        cfg.resolve("example.com/foo/bar", "v0.2.0"),
        Some(loc(LocArgs {
            scheme: "https",
            host: "r.example",
            repository: FOO_BAR_SHA256,
            tag: "v0.2.0"
        }))
    );
}

/// Exact messages, checked against Go `cue` v0.18.0 (`CUE_REGISTRY=<spec> cue mod resolve`, and
/// `cue login <spec>`, which has no catch-all default).
#[test]
fn simple_syntax_errors_match_go_wording() {
    let message =
        |spec: &str, default: Option<&str>| match CueRegistryConfig::parse_simple_with_default(
            spec, default,
        ) {
            Err(rscue_loader::LoaderError::RegistryError { message, .. }) => message,
            other => panic!("{spec}: {other:?}"),
        };
    let default = Some("registry.cue.works");
    assert_eq!(
        message("nodot", default),
        r#"invalid registry "nodot": invalid host name "nodot" in registry"#
    );
    assert_eq!(
        message("a.example/UPPER", default),
        r#"invalid registry "a.example/UPPER": invalid reference syntax ("a.example/UPPER")"#
    );
    assert_eq!(
        message("a.example+bogus", default),
        r#"invalid registry "a.example+bogus": unknown suffix ("+bogus"), need +insecure, +secure or no suffix)"#
    );
    assert_eq!(
        message("a.example/x:tag", default),
        r#"invalid registry "a.example/x:tag": cannot have an associated tag or digest"#
    );
    assert_eq!(
        message("a.example,b.example", default),
        "duplicate catch-all registry"
    );
    assert_eq!(
        message("example.com/x=a.example", None),
        "no default catch-all registry provided"
    );
    assert_eq!(message("", None), "no catch-all registry or default");
    assert!(
        CueRegistryConfig::parse_simple_with_default("example.com/x=a.example", default).is_ok()
    );
}
