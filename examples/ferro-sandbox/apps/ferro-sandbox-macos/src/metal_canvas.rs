//! Shared Metal plumbing for full-screen shader views (the weather sky and the visualizer).
//!
//! A [`ShaderRenderer`] owns a `CAMetalLayer` configured for colour-managed, wide-gamut output:
//! half-float pixels in extended linear Display P3, with extended dynamic range so highlights can
//! exceed SDR white on EDR displays. It draws one full-screen triangle with a fragment shader fed
//! by a small uniform block. The free functions keep GPU work proportionate: frames are paced by a
//! `CADisplayLink`, slowed in Low Power Mode, skipped while the view is hidden or occluded, and
//! frozen when Reduce Motion is on.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2_app_kit::{NSView, NSWindowOcclusionState, NSWorkspace};
use objc2_core_foundation::CGSize;
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceExtendedLinearDisplayP3};
use objc2_foundation::{NSProcessInfo, NSRunLoop, NSRunLoopCommonModes, NSString};
use objc2_metal::{
    MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice,
    MTLLibrary, MTLLoadAction, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLStoreAction,
};
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange, CAMetalDrawable, CAMetalLayer};

/// A compiled full-screen fragment shader and the layer it presents to.
pub struct ShaderRenderer {
    pub layer: Retained<CAMetalLayer>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
}

impl ShaderRenderer {
    /// Compiles `source` with the system's Metal compiler and builds a pipeline from its
    /// `vertex` and `fragment` functions.
    ///
    /// # Errors
    ///
    /// Returns a readable reason when this Mac has no Metal device or the shader is invalid.
    pub fn new(source: &str, vertex: &str, fragment: &str) -> Result<Self, String> {
        let device = MTLCreateSystemDefaultDevice().ok_or("this Mac has no Metal device")?;
        let queue = device
            .newCommandQueue()
            .ok_or("Metal could not create a command queue")?;
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(source), None)
            .map_err(|error| {
                format!("shader failed to compile: {}", error.localizedDescription())
            })?;
        let function = |name: &str| {
            library
                .newFunctionWithName(&NSString::from_str(name))
                .ok_or_else(|| format!("shader has no `{name}` function"))
        };
        let descriptor = MTLRenderPipelineDescriptor::new();
        let vertex = function(vertex)?;
        let fragment = function(fragment)?;
        descriptor.setVertexFunction(Some(&vertex));
        descriptor.setFragmentFunction(Some(&fragment));
        // SAFETY: index 0 is the colour attachment every render pipeline has.
        unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) }
            .setPixelFormat(MTLPixelFormat::RGBA16Float);
        let pipeline = device
            .newRenderPipelineStateWithDescriptor_error(&descriptor)
            .map_err(|error| format!("pipeline failed: {}", error.localizedDescription()))?;

        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::RGBA16Float);
        layer.setColorspace(
            // SAFETY: the extended linear Display P3 name constant is provided by Core Graphics.
            CGColorSpace::with_name(Some(unsafe { kCGColorSpaceExtendedLinearDisplayP3 }))
                .as_deref(),
        );
        layer.setWantsExtendedDynamicRangeContent(true);
        layer.setFramebufferOnly(true);
        layer.setOpaque(true);
        Ok(Self {
            layer,
            queue,
            pipeline,
        })
    }

    /// Draws one frame. `uniforms` must be a `#[repr(C)]` value matching the shader's
    /// `buffer(0)` struct; Metal copies its bytes, which must stay under 4 KB.
    pub fn draw<U: Copy>(&self, uniforms: &U) {
        let Some(drawable) = self.layer.nextDrawable() else {
            return;
        };
        let pass = MTLRenderPassDescriptor::renderPassDescriptor();
        // SAFETY: index 0 is the colour attachment every render pass has.
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(&drawable.texture()));
        attachment.setLoadAction(MTLLoadAction::DontCare);
        attachment.setStoreAction(MTLStoreAction::Store);
        let Some(commands) = self.queue.commandBuffer() else {
            return;
        };
        let Some(encoder) = commands.renderCommandEncoderWithDescriptor(&pass) else {
            return;
        };
        encoder.setRenderPipelineState(&self.pipeline);
        // SAFETY: `uniforms` is a plain `Copy` value read for `size_of::<U>()` bytes, which Metal
        // copies before returning; the full-screen triangle uses three generated vertices.
        unsafe {
            encoder.setFragmentBytes_length_atIndex(
                NonNull::from(uniforms).cast::<c_void>(),
                size_of::<U>(),
                0,
            );
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
        encoder.endEncoding();
        commands.presentDrawable(ProtocolObject::from_ref(&*drawable));
        commands.commit();
    }

    /// Sizes the drawable to `view` at `scale` of its backing resolution.
    pub fn fit(&self, view: &NSView, scale: f64) {
        let factor = view
            .window()
            .map_or(2.0, |window| window.backingScaleFactor())
            * scale;
        let size = view.bounds().size;
        self.layer.setDrawableSize(CGSize::new(
            (size.width * factor).max(1.0),
            (size.height * factor).max(1.0),
        ));
    }

    /// Drawable size in pixels, as the shader's `resolution`.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "GPU uniforms are single precision"
    )]
    pub fn resolution(&self) -> [f32; 2] {
        let size = self.layer.drawableSize();
        [size.width as f32, size.height as f32]
    }
}

/// Whether the user asked macOS to reduce motion.
pub fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// Whether `view` can currently be seen: in a visible window and not hidden.
pub fn is_on_screen(view: &NSView) -> bool {
    view.window().is_some_and(|window| {
        window
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible)
    }) && !view.isHiddenOrHasHiddenAncestor()
}

/// How far above SDR white the screen showing `view` can currently go (1 without EDR).
#[allow(
    clippy::cast_possible_truncation,
    reason = "GPU uniforms are single precision"
)]
pub fn headroom(view: &NSView) -> f32 {
    view.window()
        .and_then(|window| window.screen())
        .map_or(1.0, |screen| {
            screen.maximumExtendedDynamicRangeColorComponentValue()
        }) as f32
}

/// Creates a display link calling `selector` on `target` for every frame of `view`'s screen.
///
/// # Safety
///
/// `target` must implement `selector` taking one `CADisplayLink` argument. The link retains
/// `target`; invalidate it when the view leaves its window to release both.
pub unsafe fn display_link(
    view: &NSView,
    target: &AnyObject,
    selector: Sel,
) -> Retained<CADisplayLink> {
    // SAFETY: guaranteed by the caller.
    let link = unsafe { view.displayLinkWithTarget_selector(target, selector) };
    // SAFETY: the main run loop outlives the link; common modes keep frames coming while the
    // user scrolls or resizes the window.
    unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
    link
}

/// Paces `link` at `frames_per_second` (two thirds of it in Low Power Mode) and pauses it unless
/// `running`.
pub fn pace(link: &CADisplayLink, frames_per_second: f32, running: bool) {
    let frames = if NSProcessInfo::processInfo().isLowPowerModeEnabled() {
        frames_per_second * 2.0 / 3.0
    } else {
        frames_per_second
    };
    link.setPreferredFrameRateRange(CAFrameRateRange {
        minimum: 15.0,
        maximum: frames,
        preferred: frames,
    });
    link.setPaused(!running);
}
