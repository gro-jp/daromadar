//! Crate-internal macros.

/// Defines a fieldless enum that is stored and transmitted as a fixed snake_case string (spec 13 `CHECK` lists,
/// JSON, audit payloads).
///
/// Generates `ALL`, `NAMES`, `as_str`, `Display`, `FromStr` (error [`ParseEnumError`](crate::error::ParseEnumError))
/// and serde as the string. Every variant names its string explicitly, so renaming a Rust variant can never change
/// stored data. `NAMES` is what spec 13's `schema_enum_drift` test compares with each `CHECK` list.
macro_rules! string_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// The stored string of every variant, in declaration order (for `CHECK` list tests).
            pub const NAMES: &'static [&'static str] = &[$($text),+];

            /// The stored snake_case string of this variant.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }
        }

        impl ::core::fmt::Display for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ::core::str::FromStr for $name {
            type Err = $crate::error::ParseEnumError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($text => Ok($name::$variant),)+
                    _ => Err($crate::error::ParseEnumError::new(stringify!($name), Self::NAMES)),
                }
            }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = <::std::borrow::Cow<'de, str> as ::serde::Deserialize>::deserialize(deserializer)?;
                text.parse().map_err(::serde::de::Error::custom)
            }
        }
    };
}

/// Test helper: checks `ALL`, `NAMES`, `as_str`, `Display`, `FromStr` and serde of string enums, and that an unknown
/// string is refused without echoing it.
#[cfg(test)]
macro_rules! assert_string_enums {
    ($($ty:ty),+ $(,)?) => {
        $( $crate::macros::check_string_enum::<$ty>(<$ty>::ALL, <$ty>::NAMES, stringify!($ty)); )+
    };
}

#[cfg(test)]
pub(crate) fn check_string_enum<T>(all: &[T], names: &[&str], type_name: &str)
where
    T: Copy
        + PartialEq
        + std::fmt::Debug
        + std::fmt::Display
        + std::str::FromStr<Err = crate::error::ParseEnumError>
        + serde::Serialize
        + serde::de::DeserializeOwned,
{
    assert_eq!(
        all.len(),
        names.len(),
        "{type_name}: ALL and NAMES differ in length"
    );
    let mut seen = std::collections::BTreeSet::new();
    for (value, name) in all.iter().zip(names) {
        assert!(seen.insert(*name), "{type_name}: duplicate name {name}");
        assert_eq!(value.to_string(), *name);
        assert_eq!(
            name.parse::<T>().ok(),
            Some(*value),
            "{type_name}: {name} does not parse back"
        );
        let json = serde_json::to_string(value).unwrap();
        assert_eq!(json, format!("\"{name}\""));
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(back, *value);
    }
    let err = "no-such-value".parse::<T>().unwrap_err();
    assert_eq!(err.type_name(), type_name);
    assert_eq!(err.expected(), names);
    assert!(!err.to_string().contains("no-such-value"));
    assert!(serde_json::from_str::<T>("\"no-such-value\"").is_err());
    assert!(serde_json::from_str::<T>("7").is_err());
}
