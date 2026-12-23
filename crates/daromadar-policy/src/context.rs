//! The Cedar context of one request (spec 07 §3 `Ctx`, §4.2, §4.3 rules 2 and 5).
//!
//! Built from the run's facts ([`RunPolicyState`](crate::RunPolicyState)), its budget counters
//! ([`BudgetView`](crate::BudgetView)) and the normalised binding. Absent facts are omitted, never empty
//! strings; `u64` counters saturate at `i64::MAX`. Free text from the model never enters the context (rule 4):
//! the binding carries only normalised values.

use cedar_policy::{Context, RestrictedExpression};

use crate::action::PolicyAction;
use crate::entities::{MAX_URL_PATH_CHARS, detail, normalise_ip};
use crate::request::{ConnSource, EvalInput, NormOrigin, ResourceBinding};

/// The `op` of a workspace file tool (spec 07 §4.2): `read_file`, `list_dir`, `glob`, `grep`, `write_file`,
/// `edit_file`. The policy `ResourceBinding::File` carries only the path, so the op comes from the tool name;
/// a `paths` forbid's ancestor term (§6.4) reads it.
pub fn workspace_op(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "workspace_read_file" => "read_file",
        "workspace_list_dir" => "list_dir",
        "workspace_glob" => "glob",
        "workspace_grep" => "grep",
        "workspace_write_file" => "write_file",
        "workspace_edit_file" => "edit_file",
        _ => return None,
    })
}

/// The `op` fact of a `workspace_read` or `workspace_write` call: the op of its tool, which must fit the
/// action (`read_file`, `list_dir`, `glob` or `grep` for `workspace_read`; `write_file` or `edit_file` for
/// `workspace_write`, spec 07 §4.2). A missing or other tool is a construction error (§4.3 rule 3): without
/// the fact, a `paths` forbid's ancestor term (§6.4) could not match a recursive read.
fn file_op(action: PolicyAction, tool: Option<&str>) -> Result<&'static str, &'static str> {
    let op = tool.and_then(workspace_op).ok_or(detail::OP)?;
    let fits = match action {
        PolicyAction::WorkspaceRead => matches!(op, "read_file" | "list_dir" | "glob" | "grep"),
        PolicyAction::WorkspaceWrite => matches!(op, "write_file" | "edit_file"),
        _ => false,
    };
    if fits { Ok(op) } else { Err(detail::OP) }
}

fn string(s: &str) -> RestrictedExpression {
    RestrictedExpression::new_string(s.to_owned())
}

fn long(n: u64) -> RestrictedExpression {
    RestrictedExpression::new_long(i64::try_from(n).unwrap_or(i64::MAX))
}

/// The first `MAX_URL_PATH_CHARS` characters (spec 07 §4.4: truncated to 2,048 characters).
fn truncate_chars(s: &str, max: usize) -> &str {
    s.char_indices().nth(max).map_or(s, |(i, _)| &s[..i])
}

struct Facts(Vec<(String, RestrictedExpression)>);

impl Facts {
    fn put(&mut self, key: &str, value: RestrictedExpression) {
        self.0.push((key.to_owned(), value));
    }

    /// `origin`, and for a non-opaque origin `host` and `port` (the opaque `null` has no host or port).
    fn origin(&mut self, origin: &NormOrigin) {
        self.put("origin", string(origin.as_str()));
        if !origin.is_null() {
            self.put("host", string(origin.host()));
            self.put("port", long(u64::from(origin.port())));
        }
    }
}

/// The context of one request. The error is a fixed detail for `Deny(InvalidRequest)`.
pub(crate) fn build_context(
    inp: &EvalInput<'_>,
    destination_trusted: bool,
) -> Result<Context, &'static str> {
    let req = inp.request;
    let run = inp.run;
    let budget = inp.budget;
    let mut f = Facts(Vec::with_capacity(24));
    f.put("trigger_origin", string(run.trigger_origin.as_str()));
    f.put(
        "unattended",
        RestrictedExpression::new_bool(run.unattended()),
    );
    f.put(
        "taint",
        RestrictedExpression::new_set(run.taint.names().map(string)),
    );
    f.put(
        "tainted",
        RestrictedExpression::new_bool(!run.taint.is_empty()),
    );
    f.put("run_tokens_used", long(budget.tokens_used));
    f.put("run_tokens_reserved", long(budget.tokens_reserved_open));
    f.put("turn_count", long(u64::from(budget.turn_count)));
    f.put(
        "consecutive_tool_errors",
        long(u64::from(budget.consecutive_tool_errors)),
    );
    f.put(
        "destination_trusted",
        RestrictedExpression::new_bool(destination_trusted),
    );
    f.put(
        "provider",
        string(req.provider.as_ref().map_or("", |p| p.as_str())),
    );
    if let Some(tool) = req.tool.as_deref().filter(|t| !t.is_empty()) {
        f.put("tool", string(tool));
    }
    match &req.binding {
        ResourceBinding::Memory { op, .. } => f.put("op", string(op.as_str())),
        ResourceBinding::Workspace { op } => {
            if let Some(op) = op.as_deref().filter(|o| !o.is_empty()) {
                f.put("op", string(op));
            }
        }
        ResourceBinding::Web {
            origin,
            method,
            url_path,
            ip,
            operator_allowlisted,
            vault_handle,
            op,
            ..
        } => {
            if let Some(op) = op.as_deref().filter(|o| !o.is_empty()) {
                f.put("op", string(op));
            }
            if let Some(m) = method {
                f.put("http_method", string(m));
            }
            f.origin(origin);
            if let Some(p) = url_path.as_deref().filter(|p| !p.is_empty()) {
                f.put("url_path", string(truncate_chars(p, MAX_URL_PATH_CHARS)));
            }
            if let Some(ip) = ip {
                f.put(
                    "ip",
                    RestrictedExpression::new_ip(normalise_ip(*ip).to_string()),
                );
                f.put(
                    "operator_allowlisted",
                    RestrictedExpression::new_bool(*operator_allowlisted),
                );
            }
            if let Some(h) = vault_handle {
                f.put("vault_handle", string(&h.handle));
                f.put("pin_match", RestrictedExpression::new_bool(h.pin_match));
            }
        }
        ResourceBinding::SecretFill {
            handle,
            frame_origin,
        } => {
            f.origin(frame_origin);
            f.put("vault_handle", string(&handle.handle));
            f.put(
                "pin_match",
                RestrictedExpression::new_bool(handle.pin_match),
            );
        }
        ResourceBinding::Exec { interpreter } => f.put("binary", string(interpreter)),
        ResourceBinding::File { path } => {
            f.put("path", string(path));
            f.put("op", string(file_op(req.action, req.tool.as_deref())?));
        }
        ResourceBinding::Schedule { op, .. } => f.put("op", string(op.as_str())),
        ResourceBinding::Connection {
            origin,
            ip,
            source,
            method,
            provider_origin,
            operator_allowlisted,
        } => {
            f.put("source", string(source.as_str()));
            f.origin(origin);
            f.put(
                "ip",
                RestrictedExpression::new_ip(normalise_ip(*ip).to_string()),
            );
            f.put(
                "operator_allowlisted",
                RestrictedExpression::new_bool(*operator_allowlisted),
            );
            if let Some(m) = method {
                f.put("http_method", string(m));
            }
            if *source == ConnSource::Provider {
                f.put(
                    "provider_origin",
                    RestrictedExpression::new_bool(*provider_origin),
                );
            }
        }
    }
    Context::from_pairs(f.0).map_err(|_| detail::CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_ops_from_tool_names() {
        for (tool, op) in [
            ("workspace_read_file", "read_file"),
            ("workspace_list_dir", "list_dir"),
            ("workspace_glob", "glob"),
            ("workspace_grep", "grep"),
            ("workspace_write_file", "write_file"),
            ("workspace_edit_file", "edit_file"),
        ] {
            assert_eq!(workspace_op(tool), Some(op));
        }
        assert_eq!(workspace_op("workspace_exec"), None);
        assert_eq!(workspace_op("artifact_read"), None);
    }

    #[test]
    fn file_op_fits_the_action() {
        use PolicyAction::{Interact, WorkspaceRead, WorkspaceWrite};
        assert_eq!(file_op(WorkspaceRead, Some("workspace_glob")), Ok("glob"));
        assert_eq!(
            file_op(WorkspaceWrite, Some("workspace_edit_file")),
            Ok("edit_file")
        );
        for (action, tool) in [
            (WorkspaceRead, None),
            (WorkspaceRead, Some("workspace_write_file")),
            (WorkspaceWrite, Some("workspace_list_dir")),
            (WorkspaceWrite, Some("http_request")),
            (Interact, Some("workspace_read_file")),
        ] {
            assert_eq!(file_op(action, tool), Err(detail::OP), "{action} {tool:?}");
        }
    }

    #[test]
    fn url_path_truncation_counts_characters() {
        let long_path = format!("/{}", "é".repeat(MAX_URL_PATH_CHARS + 5));
        let cut = truncate_chars(&long_path, MAX_URL_PATH_CHARS);
        assert_eq!(cut.chars().count(), MAX_URL_PATH_CHARS);
        assert_eq!(truncate_chars("/short", MAX_URL_PATH_CHARS), "/short");
    }
}
