//! Typed sinks (spec 04 §11): sealed types that say what a secret may become (a header, a browser fill, a TOTP
//! code, an environment variable, an OAuth2 refresh request) and check the target the host is about to act on.
//! Only this crate implements [`Sink`]; plaintext reaches host code only as an owned, zeroizing delivery inside the
//! `use_secret` closure.

use url::Url;
use zeroize::{ZeroizeOnDrop, Zeroizing};

use crate::encode::{self, B64};
use crate::error::{FieldRejectReason, TargetRejectReason, TijoriError};
use crate::ids::HeaderName;
use crate::material::{SecretMaterial, kind_name};
use crate::pins::{match_origin, origin_of, parse_target, pin_matches, valid_env_name};
use crate::secret::{SecretString, secret_string_from_utf8};
use crate::totp::totp_at;

pub(crate) mod sealed {
    /// Seals [`super::Sink`].
    pub trait Sealed {}
    /// Proof that the caller is this crate.
    #[derive(Debug)]
    pub struct Token(pub(crate) ());
}

/// What one delivery is built from.
#[doc(hidden)]
#[derive(Debug)]
pub struct DeliverCtx<'a> {
    pub(crate) material: &'a SecretMaterial,
    pub(crate) kind_param: &'a str,
    pub(crate) version: u32,
    pub(crate) now_ms: i64,
}

/// A sink. Sealed: only tijori-core implements it.
pub trait Sink: sealed::Sealed + Send {
    /// What the host verified and is about to act on.
    type Target: Send + Sync;
    /// What the closure receives: owned, zeroized on drop, no `Clone`/`Debug`/`Serialize`.
    type Delivered: ZeroizeOnDrop + Send;
    /// The fixed sink name.
    const NAME: &'static str;

    /// Origin of the target for events and errors (`scheme://host:port`, `env:NAME`, or `""`).
    #[doc(hidden)]
    fn target_origin(target: &Self::Target) -> String;
    /// §11.2 step 5: kind × sink.
    #[doc(hidden)]
    fn check_kind(kind: u8, kind_param: &str, tok: sealed::Token) -> Result<(), TijoriError>;
    /// §11.2 step 6: target validation and pin match against the row pins.
    #[doc(hidden)]
    fn check_target(
        target: &Self::Target,
        pins: &[String],
        tok: sealed::Token,
    ) -> Result<(), TijoriError>;
    /// Checks on the decrypted material that decide whether a delivery can be built at all (an expired OAuth2
    /// access token, an invalid TOTP configuration, an `Opaque` value that is not UTF-8), so that a use that cannot
    /// happen never reaches the host's `UseGate` and `deliver` cannot fail after the gate recorded the use.
    #[doc(hidden)]
    fn check_material(ctx: &DeliverCtx<'_>, tok: sealed::Token) -> Result<(), TijoriError> {
        let _ = (ctx, tok);
        Ok(())
    }
    /// §11.2 step 10: the delivery.
    #[doc(hidden)]
    fn deliver(
        target: &Self::Target,
        ctx: &DeliverCtx<'_>,
        tok: sealed::Token,
    ) -> Result<Self::Delivered, TijoriError>;
}

/// An HTTP request target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpTarget {
    /// The URL about to be requested (one hop; never follow redirects with a credential).
    pub url: String,
    /// The method.
    pub method: String,
}

/// A browser field's role.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FieldRole {
    /// User name or e-mail field.
    Username,
    /// Password field.
    Password,
    /// One-time code field.
    Otp,
}

/// A browser fill target, re-read by the host from the live page immediately before the fill (spec 04 §11.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserFillTarget {
    /// URL of the frame that owns the input.
    pub frame_url: String,
    /// Top-level page first, then each parent frame; empty = the host asserts the frame is top-level.
    pub ancestor_urls: Vec<String>,
    /// Resolved absolute action of the owning form.
    pub form_action: Option<String>,
    /// Resolved formaction of the form's default button.
    pub submit_override: Option<String>,
    /// The field's role.
    pub role: FieldRole,
    /// Lowercase `type` attribute (`""` = text).
    pub input_type: String,
    /// The host's document id (echoed in events only).
    pub document_id: String,
}

/// An environment variable target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvTarget {
    /// Variable name; needs an `env:` pin with exactly this name.
    pub name: String,
}

/// A header to send.
#[allow(missing_debug_implementations)] // plaintext: no Debug (spec 04 §11.1)
pub struct HeaderDelivery {
    /// Header name (lowercase).
    pub name: HeaderName,
    /// Header value.
    pub value: SecretString,
}
impl ZeroizeOnDrop for HeaderDelivery {}

/// A value to type into a field.
#[allow(missing_debug_implementations)] // plaintext: no Debug (spec 04 §11.1)
pub struct FillDelivery {
    /// The role it was released for.
    pub role: FieldRole,
    /// The value.
    pub value: SecretString,
}
impl ZeroizeOnDrop for FillDelivery {}

/// A TOTP code to type.
#[allow(missing_debug_implementations)] // plaintext: no Debug (spec 04 §11.1)
pub struct TotpDelivery {
    /// The code.
    pub code: SecretString,
    /// Its time step.
    pub step: u64,
    /// End of its validity.
    pub valid_until_ms: i64,
}
impl ZeroizeOnDrop for TotpDelivery {}

/// An environment variable to set.
#[allow(missing_debug_implementations)] // plaintext: no Debug (spec 04 §11.1)
pub struct EnvDelivery {
    /// Variable name.
    pub name: String,
    /// Value.
    pub value: SecretString,
}
impl ZeroizeOnDrop for EnvDelivery {}

/// What an OAuth2 refresh request needs; pass `version` back to `oauth2_commit_refresh`.
#[allow(missing_debug_implementations)] // plaintext: no Debug (spec 04 §11.1)
pub struct OAuth2RefreshDelivery {
    /// The version the refresh token belongs to.
    pub version: u32,
    /// Client id.
    pub client_id: SecretString,
    /// Client secret.
    pub client_secret: Option<SecretString>,
    /// Refresh token.
    pub refresh_token: SecretString,
}
impl ZeroizeOnDrop for OAuth2RefreshDelivery {}

/// `authorization: Bearer …`, `<header>: …` or an OAuth2 access token as Bearer.
#[derive(Copy, Clone, Debug, Default)]
pub struct HttpHeaderSink;
/// `authorization: Basic base64(user:password)`.
#[derive(Copy, Clone, Debug, Default)]
pub struct BasicAuthSink;
/// A WebLogin username or password into a checked browser field.
#[derive(Copy, Clone, Debug, Default)]
pub struct BrowserFillSink;
/// A WebLogin TOTP code into a checked browser field.
#[derive(Copy, Clone, Debug, Default)]
pub struct TotpSink;
/// A value into a child environment variable with a matching `env:` pin.
#[derive(Copy, Clone, Debug, Default)]
pub struct EnvVarSink;
/// The refresh token and client credentials for a request to a pinned token endpoint.
#[derive(Copy, Clone, Debug, Default)]
pub struct OAuth2RefreshSink;

impl sealed::Sealed for HttpHeaderSink {}
impl sealed::Sealed for BasicAuthSink {}
impl sealed::Sealed for BrowserFillSink {}
impl sealed::Sealed for TotpSink {}
impl sealed::Sealed for EnvVarSink {}
impl sealed::Sealed for OAuth2RefreshSink {}

fn mismatch(kind: u8, sink: &'static str) -> TijoriError {
    TijoriError::KindMismatch {
        kind: kind_name(kind),
        sink,
    }
}

fn allow(kind: u8, allowed: &[u8], sink: &'static str) -> Result<(), TijoriError> {
    if allowed.contains(&kind) {
        Ok(())
    } else {
        Err(mismatch(kind, sink))
    }
}

fn http_origin(url: &str) -> String {
    Url::parse(url).map(|u| origin_of(&u)).unwrap_or_default()
}

fn check_http(target: &HttpTarget, pins: &[String]) -> Result<(), TijoriError> {
    match_origin(pins, &target.url).map(|_| ())
}

fn prefixed(prefix: &str, value: &[u8]) -> Result<SecretString, TijoriError> {
    let mut v = Zeroizing::new(Vec::with_capacity(prefix.len() + value.len()));
    v.extend_from_slice(prefix.as_bytes());
    v.extend_from_slice(value);
    secret_string_from_utf8(&v).ok_or(TijoriError::Integrity(crate::error::IntegrityWhat::Payload))
}

fn wrong_material() -> TijoriError {
    TijoriError::Integrity(crate::error::IntegrityWhat::Payload)
}

impl Sink for HttpHeaderSink {
    type Target = HttpTarget;
    type Delivered = HeaderDelivery;
    const NAME: &'static str = "http_header";

    fn target_origin(target: &HttpTarget) -> String {
        http_origin(&target.url)
    }

    fn check_kind(kind: u8, _kind_param: &str, _tok: sealed::Token) -> Result<(), TijoriError> {
        allow(kind, &[1, 2, 5], Self::NAME)
    }

    fn check_target(
        target: &HttpTarget,
        pins: &[String],
        _tok: sealed::Token,
    ) -> Result<(), TijoriError> {
        check_http(target, pins)
    }

    fn check_material(ctx: &DeliverCtx<'_>, _tok: sealed::Token) -> Result<(), TijoriError> {
        match ctx.material {
            SecretMaterial::ApiKeyHeader { .. } if HeaderName::parse(ctx.kind_param).is_err() => {
                Err(wrong_material())
            }
            SecretMaterial::OAuth2Refresh {
                access_token,
                access_expires_at_ms,
                ..
            } if access_token.is_none()
                || access_expires_at_ms.is_some_and(|e| e <= ctx.now_ms) =>
            {
                Err(TijoriError::AccessTokenExpired)
            }
            _ => Ok(()),
        }
    }

    fn deliver(
        _target: &HttpTarget,
        ctx: &DeliverCtx<'_>,
        _tok: sealed::Token,
    ) -> Result<HeaderDelivery, TijoriError> {
        match ctx.material {
            SecretMaterial::BearerToken { token } => Ok(HeaderDelivery {
                name: HeaderName::authorization(),
                value: prefixed("Bearer ", token.expose().as_bytes())?,
            }),
            SecretMaterial::ApiKeyHeader { value } => Ok(HeaderDelivery {
                name: HeaderName::parse(ctx.kind_param).map_err(|_| wrong_material())?,
                value: value.duplicate(),
            }),
            SecretMaterial::OAuth2Refresh {
                access_token: Some(a),
                access_expires_at_ms,
                ..
            } if access_expires_at_ms.is_none_or(|e| e > ctx.now_ms) => Ok(HeaderDelivery {
                name: HeaderName::authorization(),
                value: prefixed("Bearer ", a.expose().as_bytes())?,
            }),
            SecretMaterial::OAuth2Refresh { .. } => Err(TijoriError::AccessTokenExpired),
            _ => Err(wrong_material()),
        }
    }
}

impl Sink for BasicAuthSink {
    type Target = HttpTarget;
    type Delivered = HeaderDelivery;
    const NAME: &'static str = "basic_auth";

    fn target_origin(target: &HttpTarget) -> String {
        http_origin(&target.url)
    }

    fn check_kind(kind: u8, _kind_param: &str, _tok: sealed::Token) -> Result<(), TijoriError> {
        allow(kind, &[3], Self::NAME)
    }

    fn check_target(
        target: &HttpTarget,
        pins: &[String],
        _tok: sealed::Token,
    ) -> Result<(), TijoriError> {
        check_http(target, pins)
    }

    fn deliver(
        _target: &HttpTarget,
        ctx: &DeliverCtx<'_>,
        _tok: sealed::Token,
    ) -> Result<HeaderDelivery, TijoriError> {
        let SecretMaterial::BasicAuth { username, password } = ctx.material else {
            return Err(wrong_material());
        };
        let mut up = Zeroizing::new(Vec::with_capacity(username.len() + 1 + password.len()));
        up.extend_from_slice(username.expose().as_bytes());
        up.push(b':');
        up.extend_from_slice(password.expose().as_bytes());
        let b64 = encode::base64(&up, B64::Std, true);
        Ok(HeaderDelivery {
            name: HeaderName::authorization(),
            value: prefixed("Basic ", &b64)?,
        })
    }
}

/// Browser fill checks (spec 04 §11.3).
fn check_browser(t: &BrowserFillTarget, pins: &[String], otp: bool) -> Result<(), TijoriError> {
    let reject = |reason| TijoriError::FieldRejected { reason };
    // (1) the frame that owns the input matches a pin (path prefix applies).
    match_origin(pins, &t.frame_url)?;
    let frame = parse_target(&t.frame_url)?;
    if (t.role == FieldRole::Otp) != otp {
        return Err(reject(FieldRejectReason::RoleSink));
    }
    // (2) every ancestor has the frame's scheme, host and port.
    for a in &t.ancestor_urls {
        let Ok(u) = Url::parse(a) else {
            return Err(reject(FieldRejectReason::AncestorOrigin));
        };
        if u.scheme() != frame.url.scheme()
            || u.host_str() != frame.url.host_str()
            || u.port_or_known_default() != frame.url.port_or_known_default()
        {
            return Err(reject(FieldRejectReason::AncestorOrigin));
        }
    }
    // (3) form action and submit override: not javascript:, and matching an origin pin (path prefix ignored).
    for (value, reason) in [
        (&t.form_action, FieldRejectReason::FormAction),
        (&t.submit_override, FieldRejectReason::SubmitOverride),
    ] {
        let Some(v) = value else { continue };
        if Url::parse(v).is_ok_and(|u| u.scheme() == "javascript") {
            return Err(reject(FieldRejectReason::JavascriptAction));
        }
        let Ok(tgt) = parse_target(v) else {
            return Err(reject(reason));
        };
        let any = pins
            .iter()
            .filter(|p| !p.starts_with("env:"))
            .any(|p| pin_matches(p, &tgt.url, false));
        if !any {
            return Err(reject(reason));
        }
    }
    // (4) role vs input type.
    let ok = match t.role {
        FieldRole::Password => t.input_type == "password",
        FieldRole::Username => matches!(t.input_type.as_str(), "text" | "email" | "tel" | ""),
        FieldRole::Otp => matches!(
            t.input_type.as_str(),
            "text" | "tel" | "number" | "password"
        ),
    };
    if !ok {
        return Err(reject(FieldRejectReason::InputType));
    }
    Ok(())
}

impl Sink for BrowserFillSink {
    type Target = BrowserFillTarget;
    type Delivered = FillDelivery;
    const NAME: &'static str = "browser_fill";

    fn target_origin(target: &BrowserFillTarget) -> String {
        http_origin(&target.frame_url)
    }

    fn check_kind(kind: u8, _kind_param: &str, _tok: sealed::Token) -> Result<(), TijoriError> {
        allow(kind, &[4], Self::NAME)
    }

    fn check_target(
        target: &BrowserFillTarget,
        pins: &[String],
        _tok: sealed::Token,
    ) -> Result<(), TijoriError> {
        check_browser(target, pins, false)
    }

    fn deliver(
        target: &BrowserFillTarget,
        ctx: &DeliverCtx<'_>,
        _tok: sealed::Token,
    ) -> Result<FillDelivery, TijoriError> {
        let SecretMaterial::WebLogin {
            username, password, ..
        } = ctx.material
        else {
            return Err(wrong_material());
        };
        let value = match target.role {
            FieldRole::Username => username.duplicate(),
            FieldRole::Password => password.duplicate(),
            FieldRole::Otp => {
                return Err(TijoriError::FieldRejected {
                    reason: FieldRejectReason::RoleSink,
                });
            }
        };
        Ok(FillDelivery {
            role: target.role,
            value,
        })
    }
}

impl Sink for TotpSink {
    type Target = BrowserFillTarget;
    type Delivered = TotpDelivery;
    const NAME: &'static str = "totp";

    fn target_origin(target: &BrowserFillTarget) -> String {
        http_origin(&target.frame_url)
    }

    fn check_kind(kind: u8, kind_param: &str, _tok: sealed::Token) -> Result<(), TijoriError> {
        allow(kind, &[4], Self::NAME)?;
        if kind_param == "totp" {
            Ok(())
        } else {
            Err(TijoriError::NoTotp)
        }
    }

    fn check_target(
        target: &BrowserFillTarget,
        pins: &[String],
        _tok: sealed::Token,
    ) -> Result<(), TijoriError> {
        check_browser(target, pins, true)
    }

    fn check_material(ctx: &DeliverCtx<'_>, _tok: sealed::Token) -> Result<(), TijoriError> {
        let SecretMaterial::WebLogin {
            totp: Some(cfg), ..
        } = ctx.material
        else {
            return Err(TijoriError::NoTotp);
        };
        cfg.validate()?;
        if ctx.now_ms < 0 {
            return Err(TijoriError::InvalidInput("totp time"));
        }
        Ok(())
    }

    fn deliver(
        _target: &BrowserFillTarget,
        ctx: &DeliverCtx<'_>,
        _tok: sealed::Token,
    ) -> Result<TotpDelivery, TijoriError> {
        let SecretMaterial::WebLogin {
            totp: Some(cfg), ..
        } = ctx.material
        else {
            return Err(wrong_material());
        };
        let c = totp_at(cfg, ctx.now_ms)?;
        Ok(TotpDelivery {
            code: c.code,
            step: c.step,
            valid_until_ms: c.valid_until_ms,
        })
    }
}

impl Sink for EnvVarSink {
    type Target = EnvTarget;
    type Delivered = EnvDelivery;
    const NAME: &'static str = "env_var";

    fn target_origin(target: &EnvTarget) -> String {
        format!("env:{}", target.name)
    }

    fn check_kind(kind: u8, _kind_param: &str, _tok: sealed::Token) -> Result<(), TijoriError> {
        allow(kind, &[1, 2, 6], Self::NAME)
    }

    fn check_target(
        target: &EnvTarget,
        pins: &[String],
        _tok: sealed::Token,
    ) -> Result<(), TijoriError> {
        let origin = format!("env:{}", target.name);
        if !valid_env_name(&target.name) {
            return Err(TijoriError::TargetRejected {
                reason: TargetRejectReason::EnvName,
                target_origin: String::new(),
            });
        }
        if pins.contains(&origin) {
            Ok(())
        } else {
            Err(TijoriError::PinViolation {
                handle: None,
                sink: Some(Self::NAME),
                target_origin: origin,
            })
        }
    }

    fn check_material(ctx: &DeliverCtx<'_>, _tok: sealed::Token) -> Result<(), TijoriError> {
        match ctx.material {
            SecretMaterial::Opaque { bytes } if std::str::from_utf8(bytes.expose()).is_err() => {
                Err(TijoriError::Unsupported("opaque value is not UTF-8"))
            }
            _ => Ok(()),
        }
    }

    fn deliver(
        target: &EnvTarget,
        ctx: &DeliverCtx<'_>,
        _tok: sealed::Token,
    ) -> Result<EnvDelivery, TijoriError> {
        let value = match ctx.material {
            SecretMaterial::BearerToken { token } => token.duplicate(),
            SecretMaterial::ApiKeyHeader { value } => value.duplicate(),
            SecretMaterial::Opaque { bytes } => secret_string_from_utf8(bytes.expose())
                .ok_or(TijoriError::Unsupported("opaque value is not UTF-8"))?,
            _ => return Err(wrong_material()),
        };
        Ok(EnvDelivery {
            name: target.name.clone(),
            value,
        })
    }
}

impl Sink for OAuth2RefreshSink {
    type Target = HttpTarget;
    type Delivered = OAuth2RefreshDelivery;
    const NAME: &'static str = "oauth2_refresh";

    fn target_origin(target: &HttpTarget) -> String {
        http_origin(&target.url)
    }

    fn check_kind(kind: u8, _kind_param: &str, _tok: sealed::Token) -> Result<(), TijoriError> {
        allow(kind, &[5], Self::NAME)
    }

    fn check_target(
        target: &HttpTarget,
        pins: &[String],
        _tok: sealed::Token,
    ) -> Result<(), TijoriError> {
        check_http(target, pins)
    }

    fn deliver(
        _target: &HttpTarget,
        ctx: &DeliverCtx<'_>,
        _tok: sealed::Token,
    ) -> Result<OAuth2RefreshDelivery, TijoriError> {
        let SecretMaterial::OAuth2Refresh {
            client_id,
            client_secret,
            refresh_token,
            ..
        } = ctx.material
        else {
            return Err(wrong_material());
        };
        Ok(OAuth2RefreshDelivery {
            version: ctx.version,
            client_id: client_id.duplicate(),
            client_secret: client_secret.as_ref().map(SecretString::duplicate),
            refresh_token: refresh_token.duplicate(),
        })
    }
}

/// The token parameter for the hidden `Sink` methods.
pub(crate) fn token() -> sealed::Token {
    sealed::Token(())
}
