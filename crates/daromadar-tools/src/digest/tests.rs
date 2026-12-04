//! Call digest tests (spec 16 Tests: Dispatch vocabulary and registry; vectors CD1 and CD2 of §7.5).

use super::*;
use crate::binding::{HttpMethod, VaultHandle, WorkspacePath};
use crate::catalog::ROWS;
use crate::parse::{normalize_rfc3339, parse_catalog_call};
use crate::test_util::parse_env;
use daromadar_types::{ArtifactId, RunId, ScheduleId, SeededIdGen, WorkspaceId};
use serde_json::{Value, json};

fn hex_file(name: &str) -> Vec<u8> {
    let text = match name {
        "cd1" => include_str!("../../testdata/call_digest/cd1.hex"),
        _ => include_str!("../../testdata/call_digest/cd2.hex"),
    };
    let text = text.trim();
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn origin(scheme: &str, host: &str, port: Option<u16>) -> Origin {
    Origin::new(scheme, host, port).unwrap()
}

fn digest_of(spec_name: &str, args: Value) -> [u8; 32] {
    let spec = ROWS.iter().copied().find(|s| s.name == spec_name).unwrap();
    let call = parse_catalog_call(spec, args.as_object().unwrap(), &parse_env()).unwrap();
    call_digest(&call, &ResourceBinding::Owner)
}

#[test]
fn call_digest_vector_cd1() {
    let normalized = json!({"id": "m1", "reason": "stale"});
    let binding = ResourceBinding::MemoryItem { id: "m1".into() };
    let bytes = call_digest_bytes("memory_forget", &normalized, &binding).unwrap();
    assert_eq!(bytes.len(), 144);
    assert_eq!(bytes, hex_file("cd1"));
    assert_eq!(
        to_hex(&call_digest_of("memory_forget", &normalized, &binding)),
        "e6d4cf5b5a449c37c60f57e087a6f68357c785ce02601215ecb68702bae2a999"
    );
}

#[test]
fn call_digest_vector_cd2() {
    let normalized = json!({"method": "GET", "url": "https://example.com/a?b=1", "body_encoding": "utf8",
        "timeout_ms": 30000});
    let binding = ResourceBinding::Http {
        method: HttpMethod::Get,
        origin: origin("https", "example.com", Some(443)),
        path: "/a".into(),
        vault_handle: None,
    };
    let bytes = call_digest_bytes("http_request", &normalized, &binding).unwrap();
    assert_eq!(bytes.len(), 287);
    assert_eq!(bytes, hex_file("cd2"));
    assert_eq!(
        to_hex(&call_digest_of("http_request", &normalized, &binding)),
        "0e34faf45153cbd4467109a013449be5dd1b1a33b19f6768d5f8971c5b03d833"
    );
    // The origin written without its default port, in upper case, encodes the same.
    let same = ResourceBinding::Http {
        method: HttpMethod::Get,
        origin: origin("HTTPS", "EXAMPLE.com", None),
        path: "/a".into(),
        vault_handle: None,
    };
    assert_eq!(
        call_digest_bytes("http_request", &normalized, &same).unwrap(),
        bytes
    );
}

#[test]
fn call_digest_defaults_applied() {
    assert_eq!(
        digest_of("notify_user", json!({"message": "m"})),
        digest_of("notify_user", json!({"message": "m", "level": "info"}))
    );
    assert_ne!(
        digest_of("notify_user", json!({"message": "m"})),
        digest_of("notify_user", json!({"message": "m", "level": "error"}))
    );
    assert_eq!(
        digest_of("ask_user", json!({"question": "q"})),
        digest_of(
            "ask_user",
            json!({"question": "q", "allow_free_text": true})
        )
    );
    let id = "0190f3a2-7b1c-7def-8000-0123456789ab";
    assert_eq!(
        digest_of("artifact_read", json!({"artifact_id": id})),
        digest_of(
            "artifact_read",
            json!({"artifact_id": id.to_ascii_uppercase(), "offset": 0, "limit": 20000})
        )
    );
    assert_ne!(
        digest_of("artifact_read", json!({"artifact_id": id})),
        digest_of("artifact_read", json!({"artifact_id": id, "limit": 19999}))
    );
}

/// Every binding of the §7.5 table and, for each field, a binding that differs in that field only.
fn binding_cases() -> Vec<(&'static str, ResourceBinding, ResourceBinding)> {
    let ids = SeededIdGen::new(11);
    let ws = WorkspaceId::generate(&ids);
    let ws2 = WorkspaceId::generate(&ids);
    let art = ArtifactId::generate(&ids);
    let art2 = ArtifactId::generate(&ids);
    let run = RunId::generate(&ids);
    let run2 = RunId::generate(&ids);
    let sched = ScheduleId::generate(&ids);
    let sched2 = ScheduleId::generate(&ids);
    let a = origin("https", "a.example", None);
    let b = origin("https", "b.example", None);
    let handle = VaultHandle::parse("vault://ns/key").unwrap();
    let handle2 = VaultHandle::parse("vault://ns/key2").unwrap();
    let path = WorkspacePath::new("/workspace/a").unwrap();
    let path2 = WorkspacePath::new("/workspace/b").unwrap();
    let http = |method, origin: &Origin, p: &str, h: Option<&VaultHandle>| ResourceBinding::Http {
        method,
        origin: origin.clone(),
        path: p.into(),
        vault_handle: h.cloned(),
    };
    let browser = |top: Option<&Origin>,
                   frame: Option<&Origin>,
                   target: Option<&Origin>,
                   tab,
                   doc: Option<&str>| {
        ResourceBinding::Browser {
            top_origin: top.cloned(),
            frame_origin: frame.cloned(),
            target: target.cloned(),
            tab_index: tab,
            document_id: doc.map(str::to_owned),
        }
    };
    let base_secret = ResourceBinding::BrowserSecret {
        top_origin: a.clone(),
        frame_origin: a.clone(),
        frame_path: "0".into(),
        ancestor_origins: vec![a.clone()],
        form_action_origin: Some(a.clone()),
        formaction_origins: vec![a.clone()],
        tab_index: 0,
        document_id: "d1".into(),
        handle: handle.clone(),
    };
    let set = |s: &mut ResourceBinding, field: &str, o: &Origin, h: &VaultHandle| {
        if let ResourceBinding::BrowserSecret {
            top_origin,
            frame_origin,
            frame_path,
            ancestor_origins,
            form_action_origin,
            formaction_origins,
            tab_index,
            document_id,
            handle,
        } = s
        {
            match field {
                "top" => *top_origin = o.clone(),
                "frame" => *frame_origin = o.clone(),
                "path" => *frame_path = "1".into(),
                "ancestors" => ancestor_origins.push(o.clone()),
                "form" => *form_action_origin = None,
                "formaction" => formaction_origins.push(o.clone()),
                "tab" => *tab_index = 1,
                "doc" => *document_id = "d2".into(),
                _ => *handle = h.clone(),
            }
        }
    };
    let field = |name: &'static str| {
        let mut s = base_secret.clone();
        set(&mut s, name, &b, &handle2);
        s
    };
    vec![
        (
            "origin scheme",
            http(HttpMethod::Get, &a, "/", None),
            http(
                HttpMethod::Get,
                &origin("http", "a.example", None),
                "/",
                None,
            ),
        ),
        (
            "origin host",
            http(HttpMethod::Get, &a, "/", None),
            http(HttpMethod::Get, &b, "/", None),
        ),
        (
            "origin port",
            http(HttpMethod::Get, &a, "/", None),
            http(
                HttpMethod::Get,
                &origin("https", "a.example", Some(8443)),
                "/",
                None,
            ),
        ),
        (
            "memory workspace",
            ResourceBinding::Memory { workspace: ws },
            ResourceBinding::Memory { workspace: ws2 },
        ),
        (
            "memory item id",
            ResourceBinding::MemoryItem { id: "m1".into() },
            ResourceBinding::MemoryItem { id: "m2".into() },
        ),
        (
            "vault namespace",
            ResourceBinding::VaultNamespace { namespace: None },
            ResourceBinding::VaultNamespace {
                namespace: Some("ns".into()),
            },
        ),
        (
            "vault namespace value",
            ResourceBinding::VaultNamespace {
                namespace: Some("a".into()),
            },
            ResourceBinding::VaultNamespace {
                namespace: Some("b".into()),
            },
        ),
        (
            "http method",
            http(HttpMethod::Get, &a, "/", None),
            http(HttpMethod::Head, &a, "/", None),
        ),
        (
            "http path",
            http(HttpMethod::Get, &a, "/", None),
            http(HttpMethod::Get, &a, "/x", None),
        ),
        (
            "http handle",
            http(HttpMethod::Get, &a, "/", None),
            http(HttpMethod::Get, &a, "/", Some(&handle)),
        ),
        (
            "http handle value",
            http(HttpMethod::Get, &a, "/", Some(&handle)),
            http(HttpMethod::Get, &a, "/", Some(&handle2)),
        ),
        (
            "browser top",
            browser(Some(&a), None, None, None, None),
            browser(Some(&b), None, None, None, None),
        ),
        (
            "browser frame",
            browser(None, Some(&a), None, None, None),
            browser(None, Some(&b), None, None, None),
        ),
        (
            "browser target",
            browser(None, None, Some(&a), None, None),
            browser(None, None, Some(&b), None, None),
        ),
        (
            "browser tab",
            browser(None, None, None, Some(0), None),
            browser(None, None, None, Some(1), None),
        ),
        (
            "browser document",
            browser(None, None, None, None, Some("d1")),
            browser(None, None, None, None, Some("d2")),
        ),
        (
            "browser present vs absent",
            browser(None, None, None, None, None),
            browser(Some(&a), None, None, None, None),
        ),
        ("secret top", base_secret.clone(), field("top")),
        ("secret frame", base_secret.clone(), field("frame")),
        ("secret frame path", base_secret.clone(), field("path")),
        ("secret ancestors", base_secret.clone(), field("ancestors")),
        ("secret form action", base_secret.clone(), field("form")),
        (
            "secret formaction",
            base_secret.clone(),
            field("formaction"),
        ),
        ("secret tab", base_secret.clone(), field("tab")),
        ("secret document", base_secret.clone(), field("doc")),
        ("secret handle", base_secret.clone(), field("handle")),
        (
            "workspace path",
            ResourceBinding::WorkspacePath { path: path.clone() },
            ResourceBinding::WorkspacePath {
                path: path2.clone(),
            },
        ),
        (
            "exec cwd",
            ResourceBinding::WorkspaceExec {
                cwd: path.clone(),
                command_sha256: [1; 32],
            },
            ResourceBinding::WorkspaceExec {
                cwd: path2,
                command_sha256: [1; 32],
            },
        ),
        (
            "exec command",
            ResourceBinding::WorkspaceExec {
                cwd: path.clone(),
                command_sha256: [1; 32],
            },
            ResourceBinding::WorkspaceExec {
                cwd: path.clone(),
                command_sha256: [2; 32],
            },
        ),
        (
            "schedule name",
            ResourceBinding::Schedule {
                name: Some("a".into()),
                id: None,
            },
            ResourceBinding::Schedule {
                name: Some("b".into()),
                id: None,
            },
        ),
        (
            "schedule id",
            ResourceBinding::Schedule {
                name: None,
                id: Some(sched),
            },
            ResourceBinding::Schedule {
                name: None,
                id: Some(sched2),
            },
        ),
        (
            "artifact id",
            ResourceBinding::Artifact {
                id: art,
                run_id: run,
            },
            ResourceBinding::Artifact {
                id: art2,
                run_id: run,
            },
        ),
        (
            "artifact run",
            ResourceBinding::Artifact {
                id: art,
                run_id: run,
            },
            ResourceBinding::Artifact {
                id: art,
                run_id: run2,
            },
        ),
        (
            "variant",
            ResourceBinding::Owner,
            ResourceBinding::WorkspacePath { path },
        ),
    ]
}

#[test]
fn call_digest_changes_with_every_binding_field() {
    let args = json!({"x": 1});
    let mut seen = std::collections::BTreeSet::new();
    for (name, one, other) in binding_cases() {
        let d1 = call_digest_of("t", &args, &one);
        let d2 = call_digest_of("t", &args, &other);
        assert_ne!(d1, d2, "{name}");
        assert_eq!(
            d1,
            call_digest_of("t", &args, &one.clone()),
            "{name}: deterministic"
        );
        seen.insert(d1);
        seen.insert(d2);
    }
    // The tool name and the arguments are covered too.
    assert_ne!(
        call_digest_of("a", &args, &ResourceBinding::Owner),
        call_digest_of("b", &args, &ResourceBinding::Owner)
    );
    assert_ne!(
        call_digest_of("a", &args, &ResourceBinding::Owner),
        call_digest_of("a", &json!({"x": 2}), &ResourceBinding::Owner)
    );
    assert!(seen.len() > 30);
}

#[test]
fn formaction_origins_are_a_set() {
    let a = origin("https", "a.example", None);
    let b = origin("https", "b.example", None);
    let make = |formactions: Vec<Origin>| ResourceBinding::BrowserSecret {
        top_origin: a.clone(),
        frame_origin: a.clone(),
        frame_path: "0".into(),
        ancestor_origins: vec![],
        form_action_origin: None,
        formaction_origins: formactions,
        tab_index: 0,
        document_id: "d".into(),
        handle: VaultHandle::parse("vault://ns/k").unwrap(),
    };
    let args = json!({});
    let ab = call_digest_of("t", &args, &make(vec![a.clone(), b.clone()]));
    assert_eq!(
        ab,
        call_digest_of("t", &args, &make(vec![b.clone(), a.clone()]))
    );
    assert_eq!(
        ab,
        call_digest_of("t", &args, &make(vec![a.clone(), b, a.clone()]))
    );
    // Ancestors are a list: order matters.
    let list = |anc: Vec<Origin>| ResourceBinding::BrowserSecret {
        top_origin: origin("https", "t.example", None),
        frame_origin: origin("https", "t.example", None),
        frame_path: "0".into(),
        ancestor_origins: anc,
        form_action_origin: None,
        formaction_origins: vec![],
        tab_index: 0,
        document_id: "d".into(),
        handle: VaultHandle::parse("vault://ns/k").unwrap(),
    };
    let x = origin("https", "x.example", None);
    let y = origin("https", "y.example", None);
    assert_ne!(
        call_digest_of("t", &args, &list(vec![x.clone(), y.clone()])),
        call_digest_of("t", &args, &list(vec![y, x]))
    );
}

#[cfg(feature = "dev-tools")]
#[test]
fn dev_log_binding_has_its_own_domain() {
    let args = json!({});
    assert_ne!(
        call_digest_of("t", &args, &ResourceBinding::DevLog),
        call_digest_of("t", &args, &ResourceBinding::Owner)
    );
    let bytes = call_digest_bytes("t", &args, &ResourceBinding::DevLog).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("daromadar.binding.dev_log.v1"));
}

#[test]
fn call_digest_rfc3339_offset_normalised() {
    // No M2 tool takes a time; the rule (spec 16 §7.5) is the parser's normalize_rfc3339, which the time-taking
    // tools of later milestones apply before the digest.
    let (_, tokyo) = normalize_rfc3339("2026-12-04T09:30:00+09:00").unwrap();
    let (_, utc) = normalize_rfc3339("2026-12-04T00:30:00Z").unwrap();
    let (_, later) = normalize_rfc3339("2026-12-04T00:30:00.001Z").unwrap();
    let digest = |at: &str| {
        call_digest_of(
            "memory_timeline",
            &json!({"at": at}),
            &ResourceBinding::Owner,
        )
    };
    assert_eq!(tokyo, "2026-12-04T00:30:00.000Z");
    assert_eq!(digest(&tokyo), digest(&utc));
    assert_ne!(digest(&utc), digest(&later));
}

#[test]
fn reparse_of_stored_normalized_args_gives_same_digest() {
    let env = parse_env();
    let fixtures = [
        ("ask_user", json!({"question": "Go?", "options": ["yes"]})),
        ("notify_user", json!({"message": "done", "title": "t"})),
        (
            "artifact_read",
            json!({"artifact_id": "0190F3A2-7B1C-7DEF-8000-0123456789AB", "search": "x"}),
        ),
        ("dev_effect_append", json!({"line": "hello"})),
    ];
    for (name, args) in fixtures {
        let Some(spec) = ROWS.iter().copied().find(|s| s.name == name) else {
            continue; // dev_effect_append without the dev-tools feature
        };
        let first = parse_catalog_call(spec, args.as_object().unwrap(), &env).unwrap();
        let stored = first.normalized.clone();
        let again = parse_catalog_call(spec, stored.as_object().unwrap(), &env).unwrap();
        assert_eq!(again.normalized, stored, "{name}");
        assert_eq!(again.args, first.args, "{name}");
        let binding = ResourceBinding::Owner;
        assert_eq!(
            call_digest(&again, &binding),
            call_digest(&first, &binding),
            "{name}"
        );
    }
}

#[test]
fn call_digest_has_no_call_id() {
    // Two calls with equal arguments and binding have equal digests: the digest takes no call id, so an
    // identical sibling call needs its own approval (spec 16 §7.5, spec 14 INV-08).
    let a = digest_of("notify_user", json!({"message": "same"}));
    let b = digest_of("notify_user", json!({"message": "same"}));
    assert_eq!(a, b);
}

#[test]
fn fallback_digest_is_distinct_and_deterministic() {
    let args = json!({"x": 1});
    let f = |tool: &str, binding: &ResourceBinding| fallback_digest(tool, &args, binding);
    assert_eq!(
        f("t", &ResourceBinding::Owner),
        f("t", &ResourceBinding::Owner)
    );
    assert_ne!(
        f("t", &ResourceBinding::Owner),
        f("u", &ResourceBinding::Owner)
    );
    assert_ne!(
        f("t", &ResourceBinding::Owner),
        f("t", &ResourceBinding::MemoryItem { id: "m".into() })
    );
    assert_ne!(
        f("t", &ResourceBinding::Owner),
        call_digest_of("t", &args, &ResourceBinding::Owner)
    );
}

#[test]
fn hex_is_lower_case() {
    assert_eq!(to_hex(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
    assert_eq!(to_hex(&[]), "");
}

mod slow {
    use super::*;
    use proptest::prelude::*;

    fn binding() -> impl Strategy<Value = ResourceBinding> {
        prop_oneof![
            Just(ResourceBinding::Owner),
            "[a-c]{0,3}".prop_map(|id| ResourceBinding::MemoryItem { id }),
            proptest::option::of("[a-b]{1,2}")
                .prop_map(|namespace| ResourceBinding::VaultNamespace { namespace }),
            (
                "[ab]",
                proptest::option::of(1u16..3),
                "/[a-c]{0,2}",
                any::<bool>()
            )
                .prop_map(|(host, port, path, read)| {
                    ResourceBinding::Http {
                        method: if read {
                            HttpMethod::Get
                        } else {
                            HttpMethod::Post
                        },
                        origin: Origin::new("https", &format!("{host}.example"), port).unwrap(),
                        path,
                        vault_handle: None,
                    }
                }),
            "[a-c]{1,2}".prop_map(|p| ResourceBinding::WorkspacePath {
                path: WorkspacePath::new(&format!("/workspace/{p}")).unwrap(),
            }),
        ]
    }

    fn normalized() -> impl Strategy<Value = Value> {
        proptest::collection::btree_map(
            "[a-c]",
            prop_oneof![
                "[a-c]{0,2}".prop_map(Value::from),
                (-2i64..3).prop_map(Value::from),
                any::<bool>().prop_map(Value::from),
            ],
            0..4,
        )
        .prop_map(|m| Value::Object(m.into_iter().collect()))
    }

    fn input() -> impl Strategy<Value = (String, Value, ResourceBinding)> {
        ("[ab]", normalized(), binding())
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 4096, ..ProptestConfig::default() })]

        #[test]
        fn proptest_call_digest_distinct_for_distinct_inputs(a in input(), b in input()) {
            let da = call_digest_of(&a.0, &a.1, &a.2);
            let db = call_digest_of(&b.0, &b.1, &b.2);
            prop_assert_eq!(da == db, a == b);
        }
    }

    #[test]
    fn over_16_mib_uses_the_fallback() {
        let huge = json!({"x": "x".repeat(16 * 1024 * 1024)});
        assert!(call_digest_bytes("t", &huge, &ResourceBinding::Owner).is_err());
        let d = call_digest_of("t", &huge, &ResourceBinding::Owner);
        assert_eq!(d, fallback_digest("t", &huge, &ResourceBinding::Owner));
        assert_ne!(d, call_digest_of("u", &huge, &ResourceBinding::Owner));
    }
}
