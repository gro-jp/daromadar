//! Golden vectors A1–A5b and A10 (spec 08 §5.5), their re-derivation through `canon::decode`, and `seal` /
//! `advance`.

use super::*;
use crate::AuditEvent;
use crate::hex;
use crate::payloads::{AuditChainCreated, CHAIN_FORMAT_VERSION, RunStatusChanged};
use serde_json::{Value as Json, json};

const A1: &str = include_str!("../../testdata/golden/a1_genesis_hash.json");
const A2: &str = include_str!("../../testdata/golden/a2_payload_hash_chain_created.json");
const A3: &str = include_str!("../../testdata/golden/a3_entry_hash_seq1.json");
const A4: &str = include_str!("../../testdata/golden/a4_payload_hash_run_status_changed.json");
const A5: &str = include_str!("../../testdata/golden/a5_entry_hash_seq2.json");
const A5B: &str = include_str!("../../testdata/golden/a5b_entry_hash_seq2_no_run.json");
const A10: &str = include_str!("../../testdata/golden/a10_payload_hash_float.json");

fn golden(text: &str) -> (Json, Json) {
    let v: Json = serde_json::from_str(text).unwrap();
    (v["input"].clone(), v)
}

fn uuid(v: &Json) -> Uuid {
    Uuid::parse_str(v.as_str().unwrap()).unwrap()
}

fn h32(v: &Json) -> [u8; 32] {
    hex::decode::<32>(v.as_str().unwrap()).unwrap()
}

fn opt_uuid(v: &Json) -> Option<Uuid> {
    v.as_str().map(|s| Uuid::parse_str(s).unwrap())
}

fn sha_of(v: &Json) -> [u8; 32] {
    h32(&v["sha256"])
}

/// The entry-hash input of an A3 / A5 / A5b vector, with its expected hash.
struct EntryVector {
    chain_id: Uuid,
    seq: u64,
    recorded_at_ms: i64,
    event_type: String,
    run_id: Option<RunId>,
    actor_id: Option<ActorId>,
    payload_hash: [u8; 32],
    prev_hash: [u8; 32],
    expected: [u8; 32],
}

impl EntryVector {
    fn read(text: &str) -> EntryVector {
        let (input, v) = golden(text);
        EntryVector {
            chain_id: uuid(&input["chain_id"]),
            seq: input["seq"].as_u64().unwrap(),
            recorded_at_ms: input["recorded_at_ms"].as_i64().unwrap(),
            event_type: input["event_type"].as_str().unwrap().to_owned(),
            run_id: opt_uuid(&input["run_id"]).map(RunId::from),
            actor_id: opt_uuid(&input["actor_id"]).map(ActorId::from),
            payload_hash: h32(&input["payload_hash"]),
            prev_hash: h32(&input["prev_hash"]),
            expected: sha_of(&v),
        }
    }

    fn header(&self) -> EntryHeader<'_> {
        EntryHeader {
            chain_id: self.chain_id,
            seq: self.seq,
            recorded_at_ms: self.recorded_at_ms,
            event_type: &self.event_type,
            run_id: self.run_id,
            actor_id: self.actor_id,
            payload_hash: self.payload_hash,
            prev_hash: self.prev_hash,
        }
    }

    /// The canon bytes of this entry built with `canon::Encoder`, not with the module's own row builder.
    fn encoder_bytes(&self) -> Vec<u8> {
        let mut e = Encoder::new(ENTRY_DOMAIN).unwrap();
        e.field(1, Value::Uuid(self.chain_id))
            .unwrap()
            .field(2, Value::U64(self.seq))
            .unwrap()
            .field(3, Value::I64(self.recorded_at_ms))
            .unwrap()
            .field(4, Value::Str(&self.event_type))
            .unwrap()
            .opt_field(5, self.run_id.map(|r| Value::Uuid(r.as_uuid())))
            .unwrap()
            .opt_field(6, self.actor_id.map(|a| Value::Uuid(a.as_uuid())))
            .unwrap()
            .field(7, Value::Digest(&self.payload_hash))
            .unwrap()
            .field(8, Value::Digest(&self.prev_hash))
            .unwrap();
        e.finish()
    }
}

#[test]
fn vector_a1_genesis_hash() {
    let (input, v) = golden(A1);
    let got = genesis_hash(
        uuid(&input["chain_id"]),
        WorkspaceId::from(uuid(&input["workspace_id"])),
        input["created_at_ms"].as_i64().unwrap(),
    );
    assert_eq!(got, sha_of(&v));
}

#[test]
fn vector_a2_payload_hash_any_key_order() {
    let (input, v) = golden(A2);
    let expected = sha_of(&v);
    let payload = &input["payload"];
    let version = u16::try_from(input["payload_version"].as_u64().unwrap()).unwrap();
    let got = payload_hash(input["event_type"].as_str().unwrap(), version, payload).unwrap();
    assert_eq!(got, expected);
    // The same object written in another key order.
    let reordered: Json = serde_json::from_str(
        r#"{"format_version":1,"workspace_id":"01937a2e-0000-7000-8000-000000000002","chain_id":"01937a2e-0000-7000-8000-000000000001"}"#,
    )
    .unwrap();
    assert_eq!(
        payload_hash("audit.chain_created", 1, &reordered).unwrap(),
        expected
    );
    // The typed event builds exactly this payload.
    let event = AuditEvent::from(AuditChainCreated {
        chain_id: uuid(&payload["chain_id"]),
        workspace_id: WorkspaceId::from(uuid(&payload["workspace_id"])),
        format_version: CHAIN_FORMAT_VERSION,
    });
    assert_eq!(&event.payload_json().unwrap(), payload);
}

#[test]
fn vector_a3_entry_hash_seq1() {
    let a3 = EntryVector::read(A3);
    let (_, a1) = golden(A1);
    let (_, a2) = golden(A2);
    assert_eq!(a3.payload_hash, sha_of(&a2));
    assert_eq!(a3.prev_hash, sha_of(&a1));
    assert_eq!((a3.run_id, a3.actor_id), (None, None));
    assert_eq!(entry_hash(&a3.header()), a3.expected);
}

#[test]
fn vector_a4_payload_hash_run_status_changed() {
    let (input, v) = golden(A4);
    let payload = &input["payload"];
    assert_eq!(
        payload_hash("run.status_changed", 1, payload).unwrap(),
        sha_of(&v)
    );
    let event = AuditEvent::from(RunStatusChanged {
        run_id: RunId::from(uuid(&payload["run_id"])),
        from: "running".into(),
        to: "waiting_approval".into(),
        reason_code: "approval_pending".into(),
    });
    assert_eq!(&event.payload_json().unwrap(), payload);
}

#[test]
fn vector_a5_entry_hash_seq2() {
    let a5 = EntryVector::read(A5);
    let a3 = EntryVector::read(A3);
    let (_, a4) = golden(A4);
    assert_eq!(a5.prev_hash, a3.expected);
    assert_eq!(a5.payload_hash, sha_of(&a4));
    assert_eq!(entry_hash(&a5.header()), a5.expected);
}

#[test]
fn vector_a5b_omitted_run_id_changes_the_hash() {
    let a5b = EntryVector::read(A5B);
    assert_eq!(a5b.run_id, None);
    assert_eq!(entry_hash(&a5b.header()), a5b.expected);
    assert_ne!(a5b.expected, EntryVector::read(A5).expected);
}

#[test]
fn vector_a10_payload_hash_rejects_a_float() {
    let (input, v) = golden(A10);
    let err =
        payload_hash(input["event_type"].as_str().unwrap(), 1, &input["payload"]).unwrap_err();
    assert!(matches!(err, AuditError::PayloadNotCanonical("float")));
    assert_eq!(err.to_string(), v["error"].as_str().unwrap());
}

/// The canon bytes behind each vector, re-derived with `canon::Encoder` and read back through the generic
/// `canon::decode` view: the domain label in tag 0 and the tag numbers of spec 08 §5.2–§5.3.
#[test]
fn vectors_rederive_through_canon_decode() {
    let (input, a1) = golden(A1);
    let chain_id = uuid(&input["chain_id"]);
    let ws = WorkspaceId::from(uuid(&input["workspace_id"]));
    let t0 = input["created_at_ms"].as_i64().unwrap();
    let mut g = Encoder::new(GENESIS_DOMAIN).unwrap();
    g.field(1, Value::Uuid(chain_id))
        .unwrap()
        .field(2, Value::Uuid(ws.as_uuid()))
        .unwrap()
        .field(3, Value::I64(t0))
        .unwrap();
    let g = g.finish();
    let d = canon::decode(&g).unwrap();
    assert_eq!(d.domain, GENESIS_DOMAIN);
    assert_eq!(d.fields.iter().map(|f| f.0).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(d.field(3).unwrap(), t0.to_be_bytes());
    assert_eq!(canon::sha256(&g), sha_of(&a1));

    for text in [A2, A4] {
        let (input, v) = golden(text);
        let event_type = input["event_type"].as_str().unwrap();
        let mut p = Encoder::new(PAYLOAD_DOMAIN).unwrap();
        p.field(1, Value::Str(event_type))
            .unwrap()
            .field(2, Value::U32(1))
            .unwrap()
            .field(3, Value::Json(&input["payload"]))
            .unwrap();
        let p = p.finish();
        let d = canon::decode(&p).unwrap();
        assert_eq!(d.domain, PAYLOAD_DOMAIN);
        assert_eq!(d.fields.iter().map(|f| f.0).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(d.field(1).unwrap(), event_type.as_bytes());
        assert_eq!(d.field(2).unwrap(), 1u32.to_be_bytes());
        assert_eq!(canon::sha256(&p), sha_of(&v));
    }

    for (text, tags) in [
        (A3, vec![1, 2, 3, 4, 7, 8]),
        (A5, vec![1, 2, 3, 4, 5, 6, 7, 8]),
        (A5B, vec![1, 2, 3, 4, 6, 7, 8]),
    ] {
        let e = EntryVector::read(text);
        let bytes = e.encoder_bytes();
        let d = canon::decode(&bytes).unwrap();
        assert_eq!(d.domain, ENTRY_DOMAIN);
        assert_eq!(d.fields.iter().map(|f| f.0).collect::<Vec<_>>(), tags);
        assert_eq!(d.field(2).unwrap(), e.seq.to_be_bytes());
        assert_eq!(d.field(8).unwrap(), e.prev_hash);
        assert_eq!(canon::sha256(&bytes), e.expected);
    }
}

#[test]
fn row_builder_bytes_equal_the_encoder() {
    // Both optional fields in every combination, and a negative time.
    for (run, actor) in [
        (None, None),
        (Some(RunId::from(Uuid::from_u128(9))), None),
        (None, Some(ActorId::from(Uuid::from_u128(8)))),
        (
            Some(RunId::from(Uuid::from_u128(9))),
            Some(ActorId::from(Uuid::from_u128(8))),
        ),
    ] {
        let v = EntryVector {
            chain_id: Uuid::from_u128(7),
            seq: 42,
            recorded_at_ms: -5,
            event_type: "tool_call.requested".into(),
            run_id: run,
            actor_id: actor,
            payload_hash: [0xaa; 32],
            prev_hash: [0x55; 32],
            expected: [0; 32],
        };
        assert_eq!(canon::sha256(&v.encoder_bytes()), entry_hash(&v.header()));
    }
    let mut g = Encoder::new(GENESIS_DOMAIN).unwrap();
    g.field(1, Value::Uuid(Uuid::from_u128(1)))
        .unwrap()
        .field(2, Value::Uuid(Uuid::from_u128(2)))
        .unwrap()
        .field(3, Value::I64(i64::MIN))
        .unwrap();
    assert_eq!(
        canon::sha256(&g.finish()),
        genesis_hash(
            Uuid::from_u128(1),
            WorkspaceId::from(Uuid::from_u128(2)),
            i64::MIN
        )
    );
}

fn head0() -> ChainHead {
    let chain_id = Uuid::from_u128(1);
    let ws = WorkspaceId::from(Uuid::from_u128(2));
    ChainHead {
        chain_id,
        workspace_id: ws,
        seq: 0,
        hash: genesis_hash(chain_id, ws, 1_000),
        recorded_at_ms: 1_000,
    }
}

fn status_event(run: Option<RunId>) -> NewAuditEvent {
    NewAuditEvent {
        event: AuditEvent::from(RunStatusChanged {
            run_id: RunId::from(Uuid::from_u128(3)),
            from: "running".into(),
            to: "waiting_approval".into(),
            reason_code: "approval_pending".into(),
        }),
        run_id: run,
        actor_id: Some(ActorId::from(Uuid::from_u128(4))),
    }
}

#[test]
fn seal_increments_seq_and_links_prev_hash() {
    let h0 = head0();
    let e1 = seal(&h0, &status_event(None), 1_005).unwrap();
    assert_eq!(
        (e1.seq, e1.prev_hash, e1.recorded_at_ms),
        (1, h0.hash, 1_005)
    );
    assert_eq!(e1.event_type, "run.status_changed");
    assert_eq!(e1.payload_version, 1);
    assert_eq!(
        e1.payload_hash,
        payload_hash(e1.event_type, 1, &e1.payload).unwrap()
    );
    let h1 = advance(&h0, &e1);
    assert_eq!(
        h1,
        ChainHead {
            seq: 1,
            hash: e1.entry_hash,
            recorded_at_ms: 1_005,
            ..h0
        }
    );
    let e2 = seal(&h1, &status_event(None), 1_006).unwrap();
    assert_eq!((e2.seq, e2.prev_hash), (2, e1.entry_hash));
    // The stored header recomputes to the sealed entry hash.
    let header = e2.header(h0.chain_id);
    assert_eq!(entry_hash(&header.entry_header()), e2.entry_hash);
    let receipt = e2.receipt(h0.chain_id);
    assert_eq!(
        (
            receipt.chain_id,
            receipt.seq,
            receipt.entry_hash,
            receipt.recorded_at_ms
        ),
        (h0.chain_id, 2, e2.entry_hash, 1_006)
    );
    let stored = e2.clone().into_stored(h0.chain_id);
    assert_eq!(stored.header, header);
    assert_eq!(stored.payload, e2.payload);
    assert_eq!(stored.payload_version, 1);
    assert_eq!(
        (stored.purged_at_ms, stored.purge_seq, stored.purge_reason),
        (None, None, None)
    );
}

#[test]
fn seal_clamps_recorded_at_when_the_clock_goes_back() {
    let h0 = head0();
    let e1 = seal(&h0, &status_event(None), 5_000).unwrap();
    let h1 = advance(&h0, &e1);
    let e2 = seal(&h1, &status_event(None), 4_000).unwrap();
    assert_eq!(e2.recorded_at_ms, 5_000);
    // A clock behind the chain's creation time is clamped too.
    assert_eq!(
        seal(&h0, &status_event(None), 10).unwrap().recorded_at_ms,
        1_000
    );
}

#[test]
fn seal_omitting_run_id_changes_the_entry_hash() {
    let h0 = head0();
    let run = Some(RunId::from(Uuid::from_u128(3)));
    let with = seal(&h0, &status_event(run), 1_005).unwrap();
    let without = seal(&h0, &status_event(None), 1_005).unwrap();
    assert_eq!(with.payload_hash, without.payload_hash);
    assert_ne!(with.entry_hash, without.entry_hash);
}

#[test]
fn seal_refuses_past_the_last_seq() {
    let full = ChainHead {
        seq: MAX_SEQ,
        ..head0()
    };
    assert!(matches!(
        seal(&full, &status_event(None), 1),
        Err(AuditError::Storage(_))
    ));
    let almost = ChainHead {
        seq: MAX_SEQ - 1,
        ..head0()
    };
    assert_eq!(seal(&almost, &status_event(None), 1).unwrap().seq, MAX_SEQ);
}

#[test]
fn seal_reports_a_payload_error() {
    let ev = NewAuditEvent {
        event: AuditEvent::from(AuditChainCreated {
            chain_id: Uuid::from_u128(1),
            workspace_id: WorkspaceId::from(Uuid::from_u128(2)),
            format_version: 2,
        }),
        run_id: None,
        actor_id: None,
    };
    assert!(matches!(
        seal(&head0(), &ev, 1),
        Err(AuditError::PayloadNotCanonical(_))
    ));
}

#[test]
fn payload_hash_rules() {
    let a = payload_hash("x.y", 1, &json!({"b": {"y": 1, "x": [1, 2]}, "a": null})).unwrap();
    let b: Json = serde_json::from_str(r#"{"a": null, "b": {"x": [1, 2], "y": 1}}"#).unwrap();
    assert_eq!(a, payload_hash("x.y", 1, &b).unwrap());
    // The event type and the version are hashed.
    assert_ne!(a, payload_hash("x.z", 1, &b).unwrap());
    assert_ne!(a, payload_hash("x.y", 2, &b).unwrap());
    // An unsigned value above i64::MAX is a number, not a float.
    assert!(payload_hash("x.y", 1, &json!({"n": u64::MAX})).is_ok());
    // Not an object, or a NUL that skipped normalisation.
    assert!(matches!(
        payload_hash("x.y", 1, &json!([1])),
        Err(AuditError::PayloadNotCanonical("object"))
    ));
    assert!(matches!(
        payload_hash("x.y", 1, &json!({"s": "a\u{0}"})),
        Err(AuditError::PayloadNotCanonical("nul"))
    ));
    // An empty array and an empty object hash differently.
    assert_ne!(
        payload_hash("x.y", 1, &json!({"a": []})).unwrap(),
        payload_hash("x.y", 1, &json!({"a": {}})).unwrap()
    );
}
