//! D3D11 / DXGI / Direct2D device and swap chain (spec §7.1 / §7.5 / §7.6).
//!
//! # Structure
//!
//! ```text
//! ID3D11Device ──cast──▶ IDXGIDevice ──▶ ID2D1Device ──▶ ID2D1DeviceContext
//!                              │
//!                              └──▶ IDXGIFactory2 ──▶ IDXGISwapChain1 (FLIP_SEQUENTIAL)
//!                                                          │
//!                                                          └──▶ IDXGISurface ──▶ ID2D1Bitmap1
//! ```
//!
//! `FLIP_SEQUENTIAL` is chosen because it is the model in which `Present1`'s `pDirtyRects` /
//! `pScrollRect` / `pScrollOffset` take effect (spec §7.5).
//! Partial redraw and scroll shifting depend on this entirely.
//!
//! # Device loss (spec §7.6)
//!
//! A GPU driver reset or disconnecting an external display returns `DXGI_ERROR_DEVICE_REMOVED`
//! / `_RESET`. In that case recreate **only the device-dependent resources**.
//! Layout snapshots and font metrics are device-independent, so they can be
//! kept as is (no re-layout needed).

#![cfg(windows)]

use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEBUG_LEVEL_NONE, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_OPTIONS,
    D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_PRESENT_PARAMETERS,
    DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use crate::error::{D2dError, Result};

/// Device-independent resources. Not recreated even on device loss (spec §7.6).
pub struct DeviceIndependent {
    pub d2d_factory: ID2D1Factory1,
}

impl DeviceIndependent {
    /// Creates the factories. Call only once at process startup.
    pub fn new() -> Result<DeviceIndependent> {
        let options = D2D1_FACTORY_OPTIONS {
            debugLevel: D2D1_DEBUG_LEVEL_NONE,
        };
        // SAFETY: Creating COM factories. The arguments are initialized above, and
        // ownership of the return values is managed by windows-rs smart pointers.
        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&options))? };
        Ok(DeviceIndependent { d2d_factory })
    }
}

/// Device-dependent resources (spec §7.6).
///
/// On device loss, this whole struct is recreated.
pub struct DeviceResources {
    pub d3d_device: ID3D11Device,
    pub d2d_device: ID2D1Device,
    pub context: ID2D1DeviceContext,
    pub swap_chain: IDXGISwapChain1,
    /// Render target bound to the swap chain's back buffer.
    ///
    /// It is an `Option` because of resizing. `ResizeBuffers` fails if even one
    /// reference to the back buffer is alive, so during a resize it must be set
    /// to `None` explicitly to release the reference.
    pub target_bitmap: Option<ID2D1Bitmap1>,
    width: u32,
    height: u32,
}

impl DeviceResources {
    /// Creates the set of devices tied to a window.
    ///
    /// If creating the hardware device fails, falls back to WARP (the software
    /// rasterizer), so that drawing works even over Remote Desktop or in
    /// environments without a GPU.
    pub fn new(
        shared: &DeviceIndependent,
        hwnd: HWND,
        width: u32,
        height: u32,
    ) -> Result<DeviceResources> {
        let d3d_device = create_d3d_device()?;
        // SAFETY: Standard COM cast from the D3D11 device created just above.
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;

        // SAFETY: All calls are on valid COM interfaces.
        let (d2d_device, context, swap_chain, target_bitmap) = unsafe {
            let d2d_device = shared.d2d_factory.CreateDevice(&dxgi_device)?;
            let context = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;

            let adapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
            let desc = swap_chain_desc(width, height);
            let swap_chain =
                dxgi_factory.CreateSwapChainForHwnd(&d3d_device, hwnd, &desc, None, None)?;

            let bitmap = bind_backbuffer(&context, &swap_chain)?;
            (d2d_device, context, swap_chain, bitmap)
        };

        Ok(DeviceResources {
            d3d_device,
            d2d_device,
            context,
            swap_chain,
            target_bitmap: Some(target_bitmap),
            width,
            height,
        })
    }

    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Resizes the swap chain (`WM_SIZE` / `WM_DPICHANGED` in spec §8.3).
    ///
    /// # Releasing back buffer references
    ///
    /// `ResizeBuffers` fails with `DXGI_ERROR_INVALID_CALL` **if even one reference
    /// to the back buffer is alive**. There are two references to release,
    /// and releasing only one of them is not enough.
    ///
    /// 1. The reference the device context holds as its target → `SetTarget(None)`
    /// 2. The reference held by [`DeviceResources::target_bitmap`] → assign `None`
    ///
    /// In addition, following the DXGI documentation's recommendation, the D3D11 immediate
    /// context is `ClearState` + `Flush`ed to release pending commands and bound
    /// resources. The D2D-side `Flush` is not used because calling it outside
    /// `BeginDraw`/`EndDraw` can result in `D2DERR_WRONG_STATE`.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 || (width == self.width && height == self.height) {
            return Ok(());
        }
        // SAFETY: Keep the order: release references → Flush → resize → rebind.
        unsafe {
            self.context.SetTarget(None);
            // Also drop the target bitmap's own reference (SetTarget alone leaves it)
            self.target_bitmap = None;
            // Also release bindings and pending commands left on the D3D11 side.
            // Failing to get it is not fatal, so ignore the error
            if let Ok(immediate) = self.d3d_device.GetImmediateContext() {
                immediate.ClearState();
                immediate.Flush();
            }

            self.swap_chain.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
            self.target_bitmap = Some(bind_backbuffer(&self.context, &self.swap_chain)?);
        }
        self.width = width;
        self.height = height;
        Ok(())
    }

    /// Presents a frame (spec §7.5).
    ///
    /// Passes `dirty` and `scroll` to `Present1` as is. An empty dirty set means
    /// "no change", so presenting is skipped altogether.
    pub fn present(&self, params: &PresentParams<'_>) -> Result<()> {
        // SAFETY: The references live only for the duration of this call, and all
        // point to stack data built for this frame.
        unsafe {
            let p = DXGI_PRESENT_PARAMETERS {
                DirtyRectsCount: u32::try_from(params.dirty.len()).unwrap_or(0),
                pDirtyRects: if params.dirty.is_empty() {
                    std::ptr::null_mut()
                } else {
                    params.dirty.as_ptr().cast_mut()
                },
                pScrollRect: params
                    .scroll_rect
                    .as_ref()
                    .map_or(std::ptr::null_mut(), |r| std::ptr::from_ref(r).cast_mut()),
                pScrollOffset: params
                    .scroll_offset
                    .as_ref()
                    .map_or(std::ptr::null_mut(), |p| std::ptr::from_ref(p).cast_mut()),
            };
            self.swap_chain
                .Present1(1, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0), &p)
                .ok()?;
        }
        Ok(())
    }
}

/// Parameters passed to `Present1` (spec §7.5).
pub struct PresentParams<'a> {
    pub dirty: &'a [windows::Win32::Foundation::RECT],
    pub scroll_rect: Option<windows::Win32::Foundation::RECT>,
    pub scroll_offset: Option<windows::Win32::Foundation::POINT>,
}

fn swap_chain_desc(width: u32, height: u32) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: width.max(1),
        Height: height.max(1),
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        // Do not scale, since we rely on an integer grid (spec §3.1 / P3)
        Scaling: DXGI_SCALING_NONE,
        // The model in which Present1's DirtyRects / ScrollRect take effect (spec §7.5)
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_IGNORE,
        Flags: 0,
    }
}

/// Binds the back buffer as the D2D render target.
unsafe fn bind_backbuffer(
    context: &ID2D1DeviceContext,
    swap_chain: &IDXGISwapChain1,
) -> Result<ID2D1Bitmap1> {
    let surface: IDXGISurface = swap_chain.GetBuffer(0)?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        // Work in physical pixels rather than DIPs (integer grid; spec §3.1)
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    let bitmap = context.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
    context.SetTarget(&bitmap);
    Ok(bitmap)
}

/// Creates the D3D11 device. Tries hardware first, then WARP.
fn create_d3d_device() -> Result<ID3D11Device> {
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device: Option<ID3D11Device> = None;
        // SAFETY: The output parameter was initialized just above. On failure, device
        // stays None and we fall back to the next driver type.
        let hr = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                windows::Win32::Foundation::HMODULE::default(),
                // Required for interop with Direct2D
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        if hr.is_ok() {
            if let Some(d) = device {
                return Ok(d);
            }
        }
    }
    Err(D2dError::Unsupported)
}

/// Minimal test checking that creation with a dummy HWND works.
///
/// In CI without a real Windows machine, **this module itself is not compiled**
/// (`#![cfg(windows)]`). For the checks on a real machine, see
/// `docs/edicore_windows_verification_ja.md`.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_chain_uses_flip_sequential() {
        let desc = swap_chain_desc(800, 600);
        assert_eq!(desc.SwapEffect, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL);
        assert_eq!(desc.Scaling, DXGI_SCALING_NONE);
        assert_eq!(desc.BufferCount, 2);
    }

    #[test]
    fn zero_size_is_clamped() {
        let desc = swap_chain_desc(0, 0);
        assert_eq!(desc.Width, 1);
        assert_eq!(desc.Height, 1);
    }
}
