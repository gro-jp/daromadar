//! The call digest, `daromadar.call.digest.v1` (spec 16 §7.5, normative).
//!
//! `call_digest = SHA-256(canon bytes)` of: tag 1 `Str` tool name, tag 2 `Json` normalised arguments, tag 3
//! `Record` resource binding with one sub-domain per variant. Approvals, `AllowOnce` grants and the
//! pre-execution check all compare this value. It omits the call id by design: an identical sibling call has the
//! same digest and needs its own approval (spec 07 §11.2 rule 5, spec 14 INV-08).

use crate::binding::{Origin, ResourceBinding};
use crate::parse::ParsedCall;
use daromadar_types::canon::{self, CanonError, Encoder, Record, Value};

/// The canon domain of the call digest.
pub const CALL_DIGEST_DOMAIN: &str = "daromadar.call.digest.v1";

/// The call digest of a parsed call and its binding.
pub fn call_digest(call: &ParsedCall, binding: &ResourceBinding) -> [u8; 32] {
    call_digest_of(call.tool.name, &call.normalized, binding)
}

/// The call digest from its three parts (the test vectors use tools that are not in the M2 catalog).
pub fn call_digest_of(
    tool: &str,
    normalized: &serde_json::Value,
    binding: &ResourceBinding,
) -> [u8; 32] {
    match call_digest_bytes(tool, normalized, binding) {
        Ok(bytes) => canon::sha256(&bytes),
        // Only `TooLarge` (over 16 MiB, four times the MCP request limit) is reachable. The fallback hashes the
        // same parts under another prefix, so distinct calls still get distinct digests and none equals a canon
        // digest; permits and once-grants bind the call id as well.
        Err(_) => fallback_digest(tool, normalized, binding),
    }
}

/// The digest of a call whose canon encoding failed: SHA-256 over the same parts under a prefix no canon
/// encoding starts with.
fn fallback_digest(
    tool: &str,
    normalized: &serde_json::Value,
    binding: &ResourceBinding,
) -> [u8; 32] {
    let mut bytes = b"daromadar.call.digest.v1/unencodable\0".to_vec();
    bytes.extend_from_slice(tool.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(normalized.to_string().as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(format!("{binding:?}").as_bytes());
    canon::sha256(&bytes)
}

/// The canon bytes the call digest hashes.
///
/// # Errors
///
/// [`CanonError::TooLarge`] past 16 MiB.
pub fn call_digest_bytes(
    tool: &str,
    normalized: &serde_json::Value,
    binding: &ResourceBinding,
) -> Result<Vec<u8>, CanonError> {
    let mut e = Encoder::new(CALL_DIGEST_DOMAIN)?;
    e.field(1, Value::Str(tool))?
        .field(2, Value::Json(normalized))?
        .field(3, Value::Record(binding_record(binding)?))?;
    Ok(e.finish())
}

fn origin_record(o: &Origin) -> Result<Record, CanonError> {
    let mut e = Encoder::new("daromadar.binding.origin.v1")?;
    e.field(1, Value::Str(o.scheme()))?
        .field(2, Value::Str(o.host()))?
        .field(3, Value::U32(u32::from(o.effective_port())))?;
    Ok(e.finish_record())
}

fn opt_origin(o: Option<&Origin>) -> Result<Option<Value<'static>>, CanonError> {
    o.map(|o| origin_record(o).map(Value::Record)).transpose()
}

/// The binding record of spec 16 §7.5's table.
fn binding_record(binding: &ResourceBinding) -> Result<Record, CanonError> {
    let record = match binding {
        ResourceBinding::Memory { workspace } => {
            let mut e = Encoder::new("daromadar.binding.memory.v1")?;
            e.field(1, workspace.to_canon())?;
            e.finish_record()
        }
        ResourceBinding::MemoryItem { id } => {
            let mut e = Encoder::new("daromadar.binding.memory_item.v1")?;
            e.field(1, Value::Str(id))?;
            e.finish_record()
        }
        ResourceBinding::VaultNamespace { namespace } => {
            let mut e = Encoder::new("daromadar.binding.vault_ns.v1")?;
            e.opt_field(1, namespace.as_deref().map(Value::Str))?;
            e.finish_record()
        }
        ResourceBinding::Http {
            method,
            origin,
            path,
            vault_handle,
        } => {
            let mut e = Encoder::new("daromadar.binding.http.v1")?;
            e.field(1, Value::Str(method.as_str()))?
                .field(2, Value::Record(origin_record(origin)?))?
                .field(3, Value::Str(path))?
                .opt_field(4, vault_handle.as_ref().map(|h| Value::Str(h.as_str())))?;
            e.finish_record()
        }
        ResourceBinding::Browser {
            top_origin,
            frame_origin,
            target,
            tab_index,
            document_id,
        } => {
            let mut e = Encoder::new("daromadar.binding.browser.v1")?;
            e.opt_field(1, opt_origin(top_origin.as_ref())?)?
                .opt_field(2, opt_origin(frame_origin.as_ref())?)?
                .opt_field(3, opt_origin(target.as_ref())?)?
                .opt_field(4, tab_index.map(Value::U32))?
                .opt_field(5, document_id.as_deref().map(Value::Str))?;
            e.finish_record()
        }
        ResourceBinding::BrowserSecret {
            top_origin,
            frame_origin,
            frame_path,
            ancestor_origins,
            form_action_origin,
            formaction_origins,
            tab_index,
            document_id,
            handle,
        } => {
            let ancestors = ancestor_origins
                .iter()
                .map(|o| origin_record(o).map(Value::Record))
                .collect::<Result<Vec<_>, _>>()?;
            // A set: duplicates collapse (canon refuses a duplicate set element).
            let mut formactions = formaction_origins.clone();
            formactions.sort();
            formactions.dedup();
            let formactions = formactions
                .iter()
                .map(|o| origin_record(o).map(Value::Record))
                .collect::<Result<Vec<_>, _>>()?;
            let mut e = Encoder::new("daromadar.binding.browser_secret.v1")?;
            e.field(1, Value::Record(origin_record(top_origin)?))?
                .field(2, Value::Record(origin_record(frame_origin)?))?
                .field(3, Value::Str(frame_path))?
                .field(4, Value::List(ancestors))?
                .opt_field(5, opt_origin(form_action_origin.as_ref())?)?
                .field(6, Value::Set(formactions))?
                .field(7, Value::U32(*tab_index))?
                .field(8, Value::Str(document_id))?
                .field(9, Value::Str(handle.as_str()))?;
            e.finish_record()
        }
        ResourceBinding::WorkspacePath { path } => {
            let mut e = Encoder::new("daromadar.binding.workspace_path.v1")?;
            e.field(1, Value::Str(path.as_str()))?;
            e.finish_record()
        }
        ResourceBinding::WorkspaceExec {
            cwd,
            command_sha256,
        } => {
            let mut e = Encoder::new("daromadar.binding.workspace_exec.v1")?;
            e.field(1, Value::Str(cwd.as_str()))?
                .field(2, Value::Digest(command_sha256))?;
            e.finish_record()
        }
        ResourceBinding::Schedule { name, id } => {
            let mut e = Encoder::new("daromadar.binding.schedule.v1")?;
            e.opt_field(1, name.as_deref().map(Value::Str))?
                .opt_field(2, id.map(|id| id.to_canon()))?;
            e.finish_record()
        }
        ResourceBinding::Owner => Encoder::new("daromadar.binding.owner.v1")?.finish_record(),
        ResourceBinding::Artifact { id, run_id } => {
            let mut e = Encoder::new("daromadar.binding.artifact.v1")?;
            e.field(1, id.to_canon())?.field(2, run_id.to_canon())?;
            e.finish_record()
        }
        #[cfg(any(test, feature = "dev-tools"))]
        ResourceBinding::DevLog => Encoder::new("daromadar.binding.dev_log.v1")?.finish_record(),
    };
    Ok(record)
}

/// Lower-case hex of `bytes` (for debug output and golden tests).
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests;
