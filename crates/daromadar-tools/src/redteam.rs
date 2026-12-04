//! Compile-fail red-team rows of spec 14 that live in this crate (SEC-DSP-01), and the other compile-time
//! properties of the permit gate (spec 16 §7.2 Tests). Rustdoc collects doctests only from items it sees, so this
//! module exists under `cfg(doctest)` alone (spec 11 §5.1).
//!
//! Each `compile_fail` block names the error code it is written to fail with, but rustdoc checks those codes only
//! on a nightly toolchain (or with `RUSTC_BOOTSTRAP=1`): on stable a block passes whatever the error. So each block
//! is one short statement whose only error is the named one, and [`allowed_forms_compile`] compiles the same paths
//! and calls in their allowed form, so a renamed or moved item fails that test instead of letting a
//! `compile_fail` block pass for the wrong reason.

/// SEC-DSP-01: a `DispatchPermit` cannot be built outside `daromadar-tools`; its fields are private. The literal
/// gives every field (the private `_seal` through `unreachable!()`, whose type `!` fits any field), so the only
/// error is the privacy one; a literal that leaves a field out fails with a different error that has no code.
///
/// ```compile_fail,E0451
/// let call_id: daromadar_types::CallId = "0190f3a2-7b1c-7def-8000-0123456789ab".parse().unwrap();
/// let _permit = daromadar_tools::DispatchPermit { call_id, call_digest: [0u8; 32], _seal: unreachable!() };
/// ```
///
/// Nor can a `PermitMint`, the only source of permits: its constructor is crate-private.
///
/// ```compile_fail,E0624
/// let _mint = daromadar_tools::PermitMint::new();
/// ```
///
/// Neither type has a `Default` that would build one.
///
/// ```compile_fail,E0277
/// let _permit: daromadar_tools::DispatchPermit = Default::default();
/// ```
///
/// ```compile_fail,E0277
/// let _mint: daromadar_tools::PermitMint = Default::default();
/// ```
///
/// A permit cannot be cloned (it implements neither `Clone` nor, therefore, `Copy`).
///
/// ```compile_fail,E0277
/// fn is_clone<T: Clone>() {}
/// is_clone::<daromadar_tools::DispatchPermit>();
/// ```
///
/// Nor can the mint.
///
/// ```compile_fail,E0277
/// fn is_clone<T: Clone>() {}
/// is_clone::<daromadar_tools::PermitMint>();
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

/// The allowed forms of the blocks above: the same paths, a generic bound check, minting through the mint and one
/// `execute` per permit all compile. If one of them stops compiling, this test fails, so a `compile_fail` block
/// above cannot pass only because a path broke.
///
/// ```
/// use daromadar_tools::registry::{ApprovalSummary, ToolRegistry};
/// use daromadar_tools::{DispatchPermit, ParsedCall, PermitMint, ResourceBinding, ToolCtx};
///
/// fn is_debug<T: std::fmt::Debug>() {}
/// is_debug::<DispatchPermit>();
/// is_debug::<PermitMint>();
/// is_debug::<ApprovalSummary>();
///
/// let call_id: daromadar_types::CallId = "0190f3a2-7b1c-7def-8000-0123456789ab".parse().unwrap();
///
/// fn remint(mint: &PermitMint, permit: &DispatchPermit) -> DispatchPermit {
///     let call_id: daromadar_types::CallId = permit.call_id();
///     mint.mint(call_id, *permit.call_digest())
/// }
///
/// async fn run_once(
///     registry: &ToolRegistry,
///     permit: DispatchPermit,
///     call: &ParsedCall,
///     binding: &ResourceBinding,
///     ctx: &ToolCtx,
/// ) {
///     let _ = registry.execute(permit, call, binding, ctx).await;
/// }
/// ```
pub fn allowed_forms_compile() {}
