/// A machine-readable problem detected while planning or evaluating a query.
///
/// N-23: this module used to also host a `TypeCoercionPolicy` /
/// `StrictComparator` / `Evaluator` trio that duplicated `infra::dsl_engine`
/// without ever being wired up, so the two implementations silently drifted
/// apart. The parallel implementation is gone; the diagnostic type below is
/// the part the application layer actually consumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryDiagnostic {
    pub code: &'static str,
    pub message: String,
}
