//! Crate-internal macros.

/// Defines a fieldless enum whose payload form is a fixed snake_case string (spec 08 §4 value lists).
///
/// Generates `ALL`, `as_str`, `Display` and serde as the string. Every variant names its string explicitly, so
/// renaming a Rust variant never changes a stored payload or its hash.
macro_rules! code_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $( $(#[$vmeta])* #[serde(rename = $text)] $variant ),+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The payload string of this variant.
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
    };
}

/// Implements [`crate::payloads::PayloadRules`] with no conditional rule for each listed payload struct.
macro_rules! no_conditional_rules {
    ($($ty:ty),+ $(,)?) => {
        $(impl $crate::payloads::PayloadRules for $ty {})+
    };
}
