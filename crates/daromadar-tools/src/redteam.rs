//! Compile-fail red-team rows of spec 14 that live in this crate (SEC-DSP-01), and the other compile-time
//! properties of the permit gate (spec 16 §7.2 Tests). Rustdoc collects doctests only from items it sees, so this
//! module exists under `cfg(doctest)` alone (spec 11 §5.1). Each block names the error code it must fail with,
//! so it cannot pass by failing for another reason.

/// SEC-DSP-01: a `DispatchPermit` cannot be built outside `daromadar-tools`; its fields are private.
///
/// ```compile_fail,E0451
/// let call_id: daromadar_types::CallId = "0190f3a2-7b1c-7def-8000-0123456789ab".parse().unwrap();
/// let _permit = daromadar_tools::DispatchPermit { call_id, call_digest: [0u8; 32] };
/// ```
///
/// Nor can a `PermitMint`, the only source of permits.
///
/// ```compile_fail,E0451
/// let _mint = daromadar_tools::PermitMint { _seal: () };
/// ```
///
/// A permit cannot be cloned (it implements neither `Clone` nor `Copy`).
///
/// ```compile_fail,E0599
/// fn twice(p: &daromadar_tools::DispatchPermit) -> daromadar_tools::DispatchPermit {
///     p.clone()
/// }
/// ```
///
/// Nor can the mint.
///
/// ```compile_fail,E0599
/// fn two_mints(m: &daromadar_tools::PermitMint) -> daromadar_tools::PermitMint {
///     m.clone()
/// }
/// ```
pub fn sec_dsp_01_permit_not_constructible() {}

/// A handler is not reachable outside the crate: the `ToolHandler` trait is crate-private.
///
/// ```compile_fail,E0603
/// use daromadar_tools::registry::ToolHandler;
/// ```
///
/// Nor is the registry constructor that takes handlers.
///
/// ```compile_fail,E0624
/// let (_registry, _mint) = daromadar_tools::ToolRegistry::from_handlers(Vec::new());
/// ```
pub fn handler_not_reachable_outside_crate() {}

/// A permit is consumed by `execute`: it moves by value, so it cannot be used twice.
///
/// ```compile_fail,E0382
/// async fn run(
///     registry: &daromadar_tools::ToolRegistry,
///     permit: daromadar_tools::DispatchPermit,
///     call: &daromadar_tools::ParsedCall,
///     binding: &daromadar_tools::ResourceBinding,
///     ctx: &daromadar_tools::ToolCtx,
/// ) {
///     let _ = registry.execute(permit, call, binding, ctx).await;
///     let _ = registry.execute(permit, call, binding, ctx).await;
/// }
/// ```
pub fn permit_is_single_use() {}
