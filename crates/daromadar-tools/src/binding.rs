//! The tool-side resource binding (spec 16 §7.3) and its value types.
//!
//! A [`ResourceBinding`] holds the live facts that policy and the call digest need: the origin an HTTP call goes
//! to, the frame a browser action targets, the workspace path a file tool touches. `ToolRegistry::bind` produces
//! it; the runtime converts it into spec 07's policy binding, and [`crate::digest::call_digest`] encodes it under
//! one `daromadar.binding.<variant>.v1` record per variant (spec 16 §7.5).
//!
//! The value types validate on construction, so a binding never holds an unnormalised origin, handle or path.
//! Parsing them out of model input (URLs, relative workspace paths) belongs to the handler of each tool and
//! arrives with that tool (`m5-egress`, `m5-sandbox`, `m5-browser`).

use daromadar_types::{ArtifactId, RunId, ScheduleId, WorkspaceId};
use std::fmt;
use std::net::Ipv6Addr;

/// What a call acts on, as policy and the call digest see it (spec 16 §7.3).
///
/// `#[non_exhaustive]` because `DevLog` exists only with feature `dev-tools` (and in this crate's own unit
/// tests): a crate that converts this type keeps a fail-closed arm, so it compiles whatever features unification
/// turns on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ResourceBinding {
    /// The workspace's memory (`memory_recall`, `memory_remember`, `memory_timeline`).
    Memory {
        /// The workspace.
        workspace: WorkspaceId,
    },
    /// One memory item (`memory_forget`).
    MemoryItem {
        /// The item id as the model gave it.
        id: String,
    },
    /// A vault namespace (`vault_list_handles`); `None` = all namespaces.
    VaultNamespace {
        /// The namespace, or `None` for all.
        namespace: Option<String>,
    },
    /// One HTTP request (`http_request`).
    Http {
        /// The request method.
        method: HttpMethod,
        /// The target origin.
        origin: Origin,
        /// The URL path (no query or fragment).
        path: String,
        /// The vault handle whose secret the request carries, if any.
        vault_handle: Option<VaultHandle>,
    },
    /// A browser action (`browser_*` except `browser_fill_secret`).
    Browser {
        /// The top-level page origin.
        top_origin: Option<Origin>,
        /// The origin of the frame the action targets.
        frame_origin: Option<Origin>,
        /// The destination origin of a navigation.
        target: Option<Origin>,
        /// The tab index.
        tab_index: Option<u32>,
        /// The tab's document id (spec 06 §14.5).
        document_id: Option<String>,
    },
    /// A secret fill (`browser_fill_secret`).
    BrowserSecret {
        /// The top-level page origin.
        top_origin: Origin,
        /// The origin of the frame holding the field.
        frame_origin: Origin,
        /// The frame's path in the frame tree.
        frame_path: String,
        /// The ancestor frame origins, top-level page first, then each parent frame.
        ancestor_origins: Vec<Origin>,
        /// The origin of the form's action, if the field is in a form.
        form_action_origin: Option<Origin>,
        /// The origins of every `formaction` override in the form (a set).
        formaction_origins: Vec<Origin>,
        /// The tab index.
        tab_index: u32,
        /// The tab's document id.
        document_id: String,
        /// The vault handle of the secret.
        handle: VaultHandle,
    },
    /// A workspace file or directory (`workspace_read_file`, `workspace_write_file`, …).
    WorkspacePath {
        /// The normalised path.
        path: WorkspacePath,
    },
    /// A workspace command (`workspace_exec`).
    WorkspaceExec {
        /// The working directory.
        cwd: WorkspacePath,
        /// SHA-256 of the command bytes.
        command_sha256: [u8; 32],
    },
    /// A schedule (`schedule_*`).
    Schedule {
        /// The schedule name (create).
        name: Option<String>,
        /// The schedule id (cancel).
        id: Option<ScheduleId>,
    },
    /// The owner (`ask_user`, `notify_user`).
    Owner,
    /// A stored artifact (`artifact_read`).
    Artifact {
        /// The artifact.
        id: ArtifactId,
        /// The run that owns the artifact.
        run_id: RunId,
    },
    /// The dev effects log (`dev_effect_append`, feature `dev-tools` only).
    #[cfg(any(test, feature = "dev-tools"))]
    DevLog,
}

/// An HTTP request method `http_request` accepts (spec 16 §5.4.6).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HttpMethod {
    /// `GET`.
    Get,
    /// `HEAD`.
    Head,
    /// `POST`.
    Post,
    /// `PUT`.
    Put,
    /// `PATCH`.
    Patch,
    /// `DELETE`.
    Delete,
}

impl HttpMethod {
    /// Every method, in schema order.
    pub const ALL: [HttpMethod; 6] = [
        HttpMethod::Get,
        HttpMethod::Head,
        HttpMethod::Post,
        HttpMethod::Put,
        HttpMethod::Patch,
        HttpMethod::Delete,
    ];

    /// The upper-case method token.
    pub const fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Head => "HEAD",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
            HttpMethod::Patch => "PATCH",
            HttpMethod::Delete => "DELETE",
        }
    }

    /// The method for an upper-case token, `None` for any other text.
    pub fn parse(token: &str) -> Option<HttpMethod> {
        Self::ALL.into_iter().find(|m| m.as_str() == token)
    }

    /// `true` for `GET` and `HEAD`, the methods `http_request` runs as class Read (spec 16 §5.1).
    pub const fn is_read(self) -> bool {
        matches!(self, HttpMethod::Get | HttpMethod::Head)
    }
}

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a value type refused its input. Carries no input text.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum BindingValueError {
    /// The scheme is not `http` or `https`.
    #[error("the scheme must be http or https")]
    Scheme,
    /// The host is empty, not ASCII, or holds a character a host name cannot.
    #[error("the host is not a valid ASCII host name or IP address")]
    Host,
    /// Port 0.
    #[error("the port must be between 1 and 65535")]
    Port,
    /// The vault handle does not match the handle rule.
    #[error("the vault handle does not match vault://<namespace>/<key>")]
    Handle,
    /// The workspace path is not a normalised absolute path under `/workspace`.
    #[error("the path is not a normalised absolute path under /workspace")]
    WorkspacePath,
}

/// `scheme://host[:port]` (spec 16 §7.3, spec 07 §4.4): scheme `http` or `https`, lower-case ASCII host without
/// a trailing dot, an IPv6 host stored without brackets (and written with them), an IPv4-mapped IPv6 address
/// stored as IPv4, and the default port removed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Origin {
    scheme: &'static str,
    host: String,
    port: Option<u16>,
}

impl Origin {
    /// Builds a normalised origin. `host` may be a bracketed or bare IPv6 address. Non-ASCII hosts are refused:
    /// IDNA conversion belongs to URL parsing, which arrives with the first tool that takes a URL.
    ///
    /// ```
    /// use daromadar_tools::Origin;
    /// let o = Origin::new("HTTPS", "Example.COM.", Some(443)).unwrap();
    /// assert_eq!(o.to_string(), "https://example.com");
    /// assert_eq!(o.effective_port(), 443);
    /// let v6 = Origin::new("https", "[2001:DB8::1]", Some(8443)).unwrap();
    /// assert_eq!(v6.to_string(), "https://[2001:db8::1]:8443");
    /// ```
    ///
    /// # Errors
    ///
    /// [`BindingValueError::Scheme`], [`BindingValueError::Host`] or [`BindingValueError::Port`].
    pub fn new(scheme: &str, host: &str, port: Option<u16>) -> Result<Origin, BindingValueError> {
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "http" => "http",
            "https" => "https",
            _ => return Err(BindingValueError::Scheme),
        };
        let host = normalise_host(host)?;
        let port = match port {
            Some(0) => return Err(BindingValueError::Port),
            Some(p) if p == default_port(scheme) => None,
            other => other,
        };
        Ok(Origin { scheme, host, port })
    }

    /// `http` or `https`.
    pub fn scheme(&self) -> &str {
        self.scheme
    }

    /// The lower-case host, IPv6 without brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port when it is not the scheme's default.
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// The port with the default filled in (80 or 443), as the call digest encodes it.
    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or_else(|| default_port(self.scheme))
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://", self.scheme)?;
        if self.host.contains(':') {
            write!(f, "[{}]", self.host)?;
        } else {
            f.write_str(&self.host)?;
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        Ok(())
    }
}

fn default_port(scheme: &str) -> u16 {
    if scheme == "http" { 80 } else { 443 }
}

fn normalise_host(host: &str) -> Result<String, BindingValueError> {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(v6) = bare.parse::<Ipv6Addr>() {
        return Ok(match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => v6.to_string(),
        });
    }
    if bare.len() != host.len() {
        // brackets around something that is not an IPv6 address
        return Err(BindingValueError::Host);
    }
    let lower = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let label_ok = |label: &str| {
        !label.is_empty()
            && label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    };
    if lower.is_empty() || !lower.split('.').all(label_ok) {
        return Err(BindingValueError::Host);
    }
    Ok(lower)
}

/// A vault handle, `vault://<namespace>/<key>` (brief §4):
/// `^vault://[a-z0-9][a-z0-9_-]{0,62}/[a-z0-9][a-z0-9_.-]{0,126}$`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VaultHandle(String);

impl VaultHandle {
    /// The handle prefix.
    pub const PREFIX: &'static str = "vault://";

    /// Validates `text` against the handle rule.
    ///
    /// ```
    /// use daromadar_tools::VaultHandle;
    /// let h = VaultHandle::parse("vault://github/api-token").unwrap();
    /// assert_eq!((h.namespace(), h.key()), ("github", "api-token"));
    /// assert!(VaultHandle::parse("vault://GitHub/token").is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// [`BindingValueError::Handle`].
    pub fn parse(text: &str) -> Result<VaultHandle, BindingValueError> {
        let rest = text
            .strip_prefix(Self::PREFIX)
            .ok_or(BindingValueError::Handle)?;
        let (ns, key) = rest.split_once('/').ok_or(BindingValueError::Handle)?;
        let head = |s: &str| {
            s.bytes()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        };
        let tail = |s: &str, extra: &[u8]| {
            s.bytes()
                .skip(1)
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || extra.contains(&c))
        };
        let ns_ok = head(ns) && ns.len() <= 63 && tail(ns, b"_-");
        let key_ok = head(key) && key.len() <= 127 && tail(key, b"_.-");
        if ns_ok && key_ok {
            Ok(VaultHandle(text.to_owned()))
        } else {
            Err(BindingValueError::Handle)
        }
    }

    /// The whole handle.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The namespace part.
    pub fn namespace(&self) -> &str {
        self.parts().0
    }

    /// The key part.
    pub fn key(&self) -> &str {
        self.parts().1
    }

    fn parts(&self) -> (&str, &str) {
        let rest = &self.0[Self::PREFIX.len()..];
        rest.split_once('/').unwrap_or((rest, ""))
    }
}

impl fmt::Display for VaultHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A lexically normalised absolute path under `/workspace` (spec 16 §7.3, §9.5): it is `/workspace` or starts
/// with `/workspace/`, has no empty, `.` or `..` component, no trailing `/` and no NUL.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkspacePath(String);

impl WorkspacePath {
    /// The workspace root.
    pub const ROOT: &'static str = "/workspace";

    /// Accepts an already normalised path. Joining a relative path and resolving `.` and `..` is the workspace
    /// handlers' job (spec 16 §9.5).
    ///
    /// ```
    /// use daromadar_tools::WorkspacePath;
    /// assert!(WorkspacePath::new("/workspace/src/main.rs").is_ok());
    /// assert!(WorkspacePath::new("/workspace/../etc").is_err());
    /// assert!(WorkspacePath::new("/etc/passwd").is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// [`BindingValueError::WorkspacePath`].
    pub fn new(path: &str) -> Result<WorkspacePath, BindingValueError> {
        let bad = Err(BindingValueError::WorkspacePath);
        if path.contains('\0') {
            return bad;
        }
        let rest = match path.strip_prefix(Self::ROOT) {
            Some("") => return Ok(WorkspacePath(path.to_owned())),
            Some(rest) => rest,
            None => return bad,
        };
        let Some(rest) = rest.strip_prefix('/') else {
            return bad;
        };
        if rest
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
        {
            Ok(WorkspacePath(path.to_owned()))
        } else {
            bad
        }
    }

    /// The path text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkspacePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_normalisation() {
        let o = Origin::new("https", "EXAMPLE.com", Some(443)).unwrap();
        assert_eq!(
            (o.scheme(), o.host(), o.port()),
            ("https", "example.com", None)
        );
        assert_eq!(o, Origin::new("https", "example.com.", None).unwrap());
        let http = Origin::new("http", "example.com", Some(80)).unwrap();
        assert_eq!(
            (http.to_string(), http.effective_port()),
            ("http://example.com".to_owned(), 80)
        );
        let custom = Origin::new("http", "a-b_c.example", Some(8080)).unwrap();
        assert_eq!(custom.to_string(), "http://a-b_c.example:8080");
        assert_eq!(custom.effective_port(), 8080);
        // IPv6: brackets optional on input, compressed lower-case without brackets inside
        let v6 = Origin::new("https", "2001:0db8:0:0:0:0:0:1", None).unwrap();
        assert_eq!(
            (v6.host(), v6.to_string()),
            ("2001:db8::1", "https://[2001:db8::1]".to_owned())
        );
        // IPv4-mapped IPv6 becomes IPv4
        let mapped = Origin::new("https", "[::ffff:192.0.2.1]", None).unwrap();
        assert_eq!(mapped.host(), "192.0.2.1");
        assert_eq!(Origin::new("https", "192.0.2.1", None).unwrap(), mapped);
    }

    #[test]
    fn origin_rejections() {
        assert_eq!(
            Origin::new("ftp", "example.com", None),
            Err(BindingValueError::Scheme)
        );
        for host in [
            "",
            ".",
            "a..b",
            "exa mple.com",
            "bücher.example",
            "[example.com]",
            "a/b",
            "a:b",
        ] {
            assert_eq!(
                Origin::new("https", host, None),
                Err(BindingValueError::Host),
                "{host:?}"
            );
        }
        assert_eq!(
            Origin::new("https", "example.com", Some(0)),
            Err(BindingValueError::Port)
        );
    }

    #[test]
    fn http_methods() {
        for m in HttpMethod::ALL {
            assert_eq!(HttpMethod::parse(m.as_str()), Some(m));
            assert_eq!(m.to_string(), m.as_str());
        }
        assert_eq!(HttpMethod::parse("get"), None);
        assert!(HttpMethod::Get.is_read() && HttpMethod::Head.is_read());
        assert!(!HttpMethod::Post.is_read() && !HttpMethod::Delete.is_read());
    }

    #[test]
    fn vault_handles() {
        let longest = format!("vault://{}/{}", "a".repeat(63), "b".repeat(127));
        assert!(VaultHandle::parse(&longest).is_ok());
        for ok in ["vault://a/b", "vault://n_s-1/k.e_y-2", "vault://0/0"] {
            let h = VaultHandle::parse(ok).unwrap();
            assert_eq!((h.as_str(), h.to_string()), (ok, ok.to_owned()));
        }
        let too_long_ns = format!("vault://{}/b", "a".repeat(64));
        let too_long_key = format!("vault://a/{}", "b".repeat(128));
        for bad in [
            "vault:/a/b",
            "vault://a",
            "vault://-a/b",
            "vault://a/.b",
            "vault://a/b/c",
            "vault://a.b/c",
            "vault://A/b",
            "vault:///b",
            "vault://a/",
            too_long_ns.as_str(),
            too_long_key.as_str(),
        ] {
            assert_eq!(
                VaultHandle::parse(bad),
                Err(BindingValueError::Handle),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn workspace_paths() {
        for ok in [
            "/workspace",
            "/workspace/a",
            "/workspace/a/b.txt",
            "/workspace/.hidden",
        ] {
            let p = WorkspacePath::new(ok).unwrap();
            assert_eq!((p.as_str(), p.to_string()), (ok, ok.to_owned()));
        }
        for bad in [
            "/workspace/",
            "/workspacex",
            "/workspace//a",
            "/workspace/./a",
            "/workspace/a/..",
            "workspace/a",
            "/etc",
            "/workspace/a\0b",
        ] {
            assert_eq!(
                WorkspacePath::new(bad),
                Err(BindingValueError::WorkspacePath),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn error_messages_carry_no_input() {
        for e in [
            BindingValueError::Scheme,
            BindingValueError::Host,
            BindingValueError::Port,
            BindingValueError::Handle,
            BindingValueError::WorkspacePath,
        ] {
            assert!(!e.to_string().is_empty());
        }
    }
}
