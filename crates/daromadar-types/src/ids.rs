//! Id newtypes over UUIDv7 (`define_id!`) and the turn-attempt reference `RunAttemptRef` (spec 00 §11.2, §15.6).
//!
//! Every daromadar id is a newtype over [`uuid::Uuid`] (UUIDv7 from the injected [`IdGen`](crate::IdGen)),
//! serialised as a lowercase hyphenated string. All id newtypes live here; no other daromadar
//! crate defines its own (spec 13 §12, spec 12 D-1, spec 09 §6).
//!
//! ```
//! use daromadar_types::RunId;
//! let id: RunId = "0190F3A2-7B1C-7DEF-8000-0123456789AB".parse().unwrap();
//! assert_eq!(id.to_string(), "0190f3a2-7b1c-7def-8000-0123456789ab");
//! assert_eq!(serde_json::to_string(&id).unwrap(), "\"0190f3a2-7b1c-7def-8000-0123456789ab\"");
//! ```

use crate::{canon, hex};

/// Defines a UUID id newtype: `Copy`, ordered, hashable, `Display` as lowercase hyphenated,
/// `FromStr` (hyphenated form only, any case), serde as that string, `From<Uuid>` both ways,
/// `as_uuid()`, `generate(&dyn IdGen)` and `to_canon()`.
///
/// ```
/// daromadar_types::define_id!(
///     /// The id of a relay container (private to its crate).
///     RelayId
/// );
/// let id = RelayId::from_uuid(uuid::Uuid::nil());
/// assert_eq!(id.to_string(), "00000000-0000-0000-0000-000000000000");
/// assert_eq!(RelayId::TYPE_NAME, "RelayId");
/// ```
#[macro_export]
macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name($crate::__private::uuid::Uuid);

        impl $name {
            /// The Rust type name, used in parse errors.
            pub const TYPE_NAME: &'static str = stringify!($name);

            /// Wraps an existing UUID.
            pub const fn from_uuid(uuid: $crate::__private::uuid::Uuid) -> Self {
                Self(uuid)
            }

            /// The wrapped UUID.
            pub const fn as_uuid(&self) -> $crate::__private::uuid::Uuid {
                self.0
            }

            /// A new id from the injected generator.
            pub fn generate(ids: &dyn $crate::IdGen) -> Self {
                Self(ids.new_id())
            }

            /// The canon value of this id (`Uuid`, 16 bytes).
            pub fn to_canon(self) -> $crate::canon::Value<'static> {
                $crate::canon::Value::Uuid(self.0)
            }
        }

        impl ::core::fmt::Display for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Display::fmt(self.0.as_hyphenated(), f)
            }
        }

        impl ::core::str::FromStr for $name {
            type Err = $crate::ids::ParseIdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                $crate::ids::parse_hyphenated(s)
                    .map(Self)
                    .ok_or($crate::ids::ParseIdError::new(Self::TYPE_NAME))
            }
        }

        impl ::core::convert::From<$crate::__private::uuid::Uuid> for $name {
            fn from(uuid: $crate::__private::uuid::Uuid) -> Self {
                Self(uuid)
            }
        }

        impl ::core::convert::From<$name> for $crate::__private::uuid::Uuid {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl $crate::__private::serde::Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: $crate::__private::serde::Serializer,
            {
                $crate::ids::serialize_uuid(&self.0, serializer)
            }
        }

        impl<'de> $crate::__private::serde::Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: $crate::__private::serde::Deserializer<'de>,
            {
                $crate::ids::deserialize_uuid(deserializer, Self::TYPE_NAME).map(Self)
            }
        }
    };
}

/// A string that is not a hyphenated UUID. Names the id type, never echoes the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid {type_name}: expected a UUID like 0190f3a2-7b1c-7def-8000-0123456789ab")]
pub struct ParseIdError {
    type_name: &'static str,
}

impl ParseIdError {
    /// An error for the id type named `type_name`.
    pub const fn new(type_name: &'static str) -> Self {
        Self { type_name }
    }

    /// The id type that failed to parse.
    pub const fn type_name(&self) -> &'static str {
        self.type_name
    }
}

/// Parses the 36-character hyphenated form (any case). Other UUID spellings (simple, braced,
/// URN) are rejected, so every stored id has one text form.
pub fn parse_hyphenated(text: &str) -> Option<uuid::Uuid> {
    let b = text.as_bytes();
    let shaped = b.len() == 36 && [8, 13, 18, 23].iter().all(|&i| b[i] == b'-');
    if shaped {
        uuid::Uuid::try_parse(text).ok()
    } else {
        None
    }
}

/// Serialises a UUID as its lowercase hyphenated string (used by [`define_id!`]).
#[doc(hidden)]
pub fn serialize_uuid<S: serde::Serializer>(
    uuid: &uuid::Uuid,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut buf = uuid::Uuid::encode_buffer();
    serializer.serialize_str(uuid.as_hyphenated().encode_lower(&mut buf))
}

/// Deserialises a hyphenated UUID string (used by [`define_id!`]).
#[doc(hidden)]
pub fn deserialize_uuid<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    type_name: &'static str,
) -> Result<uuid::Uuid, D::Error> {
    let text = <std::borrow::Cow<'de, str> as serde::Deserialize>::deserialize(deserializer)?;
    parse_hyphenated(&text).ok_or_else(|| serde::de::Error::custom(ParseIdError::new(type_name)))
}

define_id!(
    /// A workspace: the isolation unit for runs, memory, vault namespace, audit chain and policy.
    WorkspaceId
);
define_id!(
    /// An actor (in v1 the owner of a workspace).
    ActorId
);
define_id!(
    /// A run: one task from one trigger to a terminal status (also the zaamin run id).
    RunId
);
define_id!(
    /// A turn attempt (`daromadar.turns` row).
    TurnId
);
define_id!(
    /// A tool call in the call ledger (`daromadar.tool_calls` row).
    CallId
);
define_id!(
    /// An approval card.
    ApprovalId
);
define_id!(
    /// A policy grant.
    GrantId
);
define_id!(
    /// A stored artifact (large tool result, screenshot, file).
    ArtifactId
);
define_id!(
    /// A sandbox (workspace or browser container set).
    SandboxId
);
define_id!(
    /// A notification to the owner; also the id of an `ask_user` question.
    NotificationId
);
define_id!(
    /// A schedule (cron, one-shot or follow-up).
    ScheduleId
);
define_id!(
    /// A budget reservation.
    ReservationId
);
define_id!(
    /// A transcript message.
    MessageId
);
define_id!(
    /// A console session.
    SessionId
);
define_id!(
    /// An API token (`local_cli` or `device`).
    ApiTokenId
);
define_id!(
    /// A console login credential.
    CredentialId
);
define_id!(
    /// A recorded policy version.
    PolicyVersionId
);
define_id!(
    /// An installed skill.
    SkillId
);
define_id!(
    /// An audit hash chain.
    ChainId
);

/// A hex string that is not 64 lowercase hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid {type_name}: expected 64 lowercase hex digits")]
pub struct ParseDigestError {
    type_name: &'static str,
}

impl ParseDigestError {
    /// The digest type that failed to parse.
    pub const fn type_name(&self) -> &'static str {
        self.type_name
    }
}

/// Defines a 32-byte SHA-256 digest newtype: `Display`/`FromStr`/serde as 64 lowercase hex digits.
macro_rules! define_digest {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; 32]);

        impl $name {
            /// The Rust type name, used in parse errors.
            pub const TYPE_NAME: &'static str = stringify!($name);

            /// The digest bytes.
            pub const fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }

            /// The canon value of this digest (`Digest`, 32 bytes).
            pub fn to_canon(&self) -> canon::Value<'_> {
                canon::Value::Digest(&self.0)
            }
        }

        impl ::core::fmt::Display for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.write_str(&hex::encode(&self.0))
            }
        }

        impl ::core::str::FromStr for $name {
            type Err = ParseDigestError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                hex::decode_lower::<32>(s)
                    .map(Self)
                    .ok_or(ParseDigestError { type_name: Self::TYPE_NAME })
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&hex::encode(&self.0))
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = <std::borrow::Cow<'de, str> as serde::Deserialize>::deserialize(deserializer)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

define_digest!(
    /// SHA-256 digest of a skill's manifest and body (spec 12 §14), pinned on a run.
    SkillDigest
);
define_digest!(
    /// SHA-256 digest of the owner rules text a run was started with (spec 12).
    RulesDigest
);

/// One turn attempt, named without depending on the runtime (spec 00 §15.6). Its fields equal
/// spec 06's `RunHolder { run_id, turn_id, attempt }` one to one; spec 05's
/// `ModelHttpRequest.run: Option<RunAttemptRef>` carries it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct RunAttemptRef {
    /// The run.
    pub run_id: RunId,
    /// The turn attempt row.
    pub turn_id: TurnId,
    /// 1-based attempt number of the turn.
    pub attempt: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SeededIdGen;
    use std::collections::HashSet;
    use std::hash::{BuildHasher, RandomState};

    const UPPER: &str = "0190F3A2-7B1C-7DEF-8000-0123456789AB";
    const LOWER: &str = "0190f3a2-7b1c-7def-8000-0123456789ab";

    #[test]
    fn display_from_str_round_trip_lowercase() {
        let id: RunId = UPPER.parse().unwrap();
        assert_eq!(id.to_string(), LOWER);
        assert_eq!(LOWER.parse::<RunId>().unwrap(), id);
        assert_eq!(format!("{id:?}"), format!("RunId({LOWER})"));
    }

    #[test]
    fn rejects_other_spellings() {
        for bad in [
            "",
            "0190f3a27b1c7def80000123456789ab",
            "{0190f3a2-7b1c-7def-8000-0123456789ab}",
            "urn:uuid:0190f3a2-7b1c-7def-8000-0123456789ab",
            "0190f3a2-7b1c-7def-8000-0123456789ag",
            "0190f3a2+7b1c-7def-8000-0123456789ab",
        ] {
            let err = bad.parse::<TurnId>().unwrap_err();
            assert_eq!(err.type_name(), "TurnId");
            assert!(!err.to_string().contains(bad) || bad.is_empty());
        }
        assert_eq!(
            ParseIdError::new("RunId").to_string(),
            "invalid RunId: expected a UUID like 0190f3a2-7b1c-7def-8000-0123456789ab"
        );
    }

    #[test]
    fn serde_as_string() {
        let id = CallId::from_uuid(LOWER.parse::<uuid::Uuid>().unwrap());
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{LOWER}\""));
        assert_eq!(serde_json::from_str::<CallId>(&json).unwrap(), id);
        assert_eq!(
            serde_json::from_str::<CallId>(&format!("\"{UPPER}\"")).unwrap(),
            id
        );
        let err = serde_json::from_str::<CallId>("\"nope\"").unwrap_err();
        assert!(err.to_string().contains("invalid CallId"));
        assert!(serde_json::from_str::<CallId>("12").is_err());
    }

    #[test]
    fn conversions_and_generate() {
        let ids = SeededIdGen::new(1);
        let a = WorkspaceId::generate(&ids);
        let b = WorkspaceId::generate(&ids);
        assert!(a < b);
        let raw: uuid::Uuid = a.into();
        assert_eq!(WorkspaceId::from(raw), a);
        assert_eq!(a.as_uuid(), raw);
        assert_eq!(a.to_canon(), canon::Value::Uuid(raw));
        assert_eq!(WorkspaceId::TYPE_NAME, "WorkspaceId");
    }

    #[test]
    fn every_id_type_round_trips() {
        macro_rules! check {
            ($($t:ident),+) => {$(
                let id: $t = UPPER.parse().unwrap();
                assert_eq!(id.to_string(), LOWER);
                let json = serde_json::to_string(&id).unwrap();
                assert_eq!(serde_json::from_str::<$t>(&json).unwrap(), id);
                assert_eq!($t::from(id.as_uuid()), id);
            )+};
        }
        check!(
            WorkspaceId,
            ActorId,
            RunId,
            TurnId,
            CallId,
            ApprovalId,
            GrantId,
            ArtifactId,
            SandboxId,
            NotificationId,
            ScheduleId,
            ReservationId,
            MessageId,
            SessionId,
            ApiTokenId,
            CredentialId,
            PolicyVersionId,
            SkillId,
            ChainId
        );
    }

    #[test]
    fn digests_as_lowercase_hex() {
        let d = SkillDigest([0xab; 32]);
        let text = d.to_string();
        assert_eq!(text, "ab".repeat(32));
        assert_eq!(text.parse::<SkillDigest>().unwrap(), d);
        assert_eq!(d.as_bytes(), &[0xab; 32]);
        assert_eq!(d.to_canon(), canon::Value::Digest(&[0xab; 32]));
        let err = "AB".repeat(32).parse::<SkillDigest>().unwrap_err();
        assert_eq!(err.type_name(), "SkillDigest");
        assert_eq!(
            err.to_string(),
            "invalid SkillDigest: expected 64 lowercase hex digits"
        );
        let r = RulesDigest([1; 32]);
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<RulesDigest>(&json).unwrap(), r);
        assert!(serde_json::from_str::<RulesDigest>("\"00\"").is_err());
        assert_eq!(RulesDigest::TYPE_NAME, "RulesDigest");
    }

    #[test]
    fn run_attempt_ref_equality_and_hash_cover_all_fields() {
        let ids = SeededIdGen::new(4);
        let base = RunAttemptRef {
            run_id: RunId::generate(&ids),
            turn_id: TurnId::generate(&ids),
            attempt: 1,
        };
        let copy = base;
        assert_eq!(copy, base);
        let variants = [
            RunAttemptRef {
                run_id: RunId::generate(&ids),
                ..base
            },
            RunAttemptRef {
                turn_id: TurnId::generate(&ids),
                ..base
            },
            RunAttemptRef { attempt: 2, ..base },
        ];
        let hasher = RandomState::new();
        for v in variants {
            assert_ne!(v, base);
            assert_ne!(hasher.hash_one(v), hasher.hash_one(base));
        }
        let set: HashSet<_> = [base, copy].into_iter().collect();
        assert_eq!(set.len(), 1);
    }
}
