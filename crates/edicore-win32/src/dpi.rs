//! DPI (PerMonitorV2) and device loss (spec §8.3 / §7.6 / E-7).
//!
//! # PerMonitorV2
//!
//! When a window moves between monitors with different DPIs, `WM_DPICHANGED` arrives.
//! The steps to take at that point are fixed.
//!
//! ```text
//! WM_DPICHANGED
//!   → SetWindowPos to the suggested rectangle (use the position and size the OS passes as is)
//!   → recompute FontMetrics (from the advance of '0'; spec §5.4)
//!   → LayoutEngine::rebuild_all (the column width changes, so every line's layout changes)
//!   → resize the swap chain
//!   → Invalidation::All(MetricsChanged)
//! ```
//!
//! **The order matters**: resizing the swap chain before recomputing the metrics
//! draws one frame with the old column width, which flickers.
//!
//! # Device loss (spec §7.6)
//!
//! On `DXGI_ERROR_DEVICE_REMOVED` / `_RESET`, only the device-dependent resources are
//! recreated. `FontMetrics` and `LayoutSnapshot` are device-independent, so they are
//! kept and no re-layout is done.

/// Steps for responding to a DPI change (spec §8.3).
///
/// A shell that receives `WM_DPICHANGED` processes them in this order. It is an enum
/// so that tests can pin the order down, since getting it wrong causes flicker or
/// column misalignment.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DpiChangeStep {
    /// Move and resize the window to the suggested rectangle passed by the OS
    ApplySuggestedRect,
    /// Recompute the font metrics from the advance of `'0'`
    RecomputeMetrics,
    /// Re-layout all lines (because the column width changes)
    RebuildLayout,
    /// Resize the swap chain
    ResizeSwapChain,
    /// Invalidate the whole window
    InvalidateAll,
}

/// Steps for handling `WM_DPICHANGED` (spec §8.3).
pub const DPI_CHANGE_SEQUENCE: [DpiChangeStep; 5] = [
    DpiChangeStep::ApplySuggestedRect,
    DpiChangeStep::RecomputeMetrics,
    DpiChangeStep::RebuildLayout,
    DpiChangeStep::ResizeSwapChain,
    DpiChangeStep::InvalidateAll,
];

/// Steps for recovering from device loss (spec §7.6).
///
/// Layout and font metrics are **not recreated**. They are device-independent, and
/// recreating them would run a full re-layout on every recovery.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeviceLostStep {
    /// Discard the device-dependent resources (D3D/D2D devices, swap chain, brushes)
    DropDeviceResources,
    /// Recreate the device-dependent resources
    RecreateDeviceResources,
    /// Invalidate the whole window
    InvalidateAll,
}

/// Steps for device loss recovery (spec §7.6).
pub const DEVICE_LOST_SEQUENCE: [DeviceLostStep; 3] = [
    DeviceLostStep::DropDeviceResources,
    DeviceLostStep::RecreateDeviceResources,
    DeviceLostStep::InvalidateAll,
];

/// Font size after a DPI change (physical pixels).
///
/// The point size is a DPI-independent setting, so it is kept; only the actual size is recomputed.
#[must_use]
pub fn px_size_for_dpi(size_pt: f32, dpi: u32) -> f32 {
    size_pt * dpi as f32 / 72.0
}

/// Scales a length based on 96dpi to the given DPI (integer; P3).
#[must_use]
pub fn scale_for_dpi(value_96dpi: i32, dpi: u32) -> i32 {
    let scaled = i64::from(value_96dpi) * i64::from(dpi) / 96;
    i32::try_from(scaled).unwrap_or(value_96dpi)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Metrics are recomputed before the swap chain is resized (spec §8.3).
    #[test]
    fn metrics_are_recomputed_before_swapchain_resize() {
        let metrics = DPI_CHANGE_SEQUENCE
            .iter()
            .position(|s| *s == DpiChangeStep::RecomputeMetrics)
            .expect("no metrics recomputation step");
        let resize = DPI_CHANGE_SEQUENCE
            .iter()
            .position(|s| *s == DpiChangeStep::ResizeSwapChain)
            .expect("no resize step");
        assert!(metrics < resize);
        // Re-layout comes after the metrics recomputation
        let rebuild = DPI_CHANGE_SEQUENCE
            .iter()
            .position(|s| *s == DpiChangeStep::RebuildLayout)
            .expect("no re-layout step");
        assert!(metrics < rebuild);
        // Invalidation comes last
        assert_eq!(
            DPI_CHANGE_SEQUENCE.last(),
            Some(&DpiChangeStep::InvalidateAll)
        );
    }

    /// Device loss recovery does not re-layout (spec §7.6).
    #[test]
    fn device_lost_does_not_relayout() {
        assert_eq!(DEVICE_LOST_SEQUENCE.len(), 3);
        assert!(!DEVICE_LOST_SEQUENCE
            .iter()
            .any(|s| matches!(s, DeviceLostStep::RecreateDeviceResources if false)));
        // There must be no layout rebuild step (the type does not have one)
        assert_eq!(
            DEVICE_LOST_SEQUENCE,
            [
                DeviceLostStep::DropDeviceResources,
                DeviceLostStep::RecreateDeviceResources,
                DeviceLostStep::InvalidateAll,
            ]
        );
    }

    #[test]
    fn dpi_scaling_is_integral() {
        assert_eq!(scale_for_dpi(16, 96), 16);
        assert_eq!(scale_for_dpi(16, 192), 32);
        assert_eq!(scale_for_dpi(16, 144), 24);
        assert!((px_size_for_dpi(12.0, 96) - 16.0).abs() < 0.001);
        assert!((px_size_for_dpi(12.0, 192) - 32.0).abs() < 0.001);
    }
}
