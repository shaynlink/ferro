//! Metal-rendered animated sky behind the forecast page.
//!
//! Rendering goes through [`ShaderRenderer`] (wide-gamut, EDR-capable output). GPU work stays
//! proportionate to a background: the sky renders at half resolution (it is soft by nature) at
//! 30 fps, nothing is drawn while the view is hidden or occluded, and Reduce Motion freezes the
//! animation on a single frame.

use std::cell::{Cell, OnceCell, RefCell};
use std::time::Instant;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{NSScrollView, NSView};
use objc2_foundation::MainThreadMarker;
use objc2_quartz_core::{CADisplayLink, CALayer};

use crate::metal_canvas::{
    ShaderRenderer, display_link, headroom, is_on_screen, pace, reduce_motion,
};

/// Metal Shading Language source, compiled once at runtime by the system's Metal compiler.
const SHADER: &str = include_str!("sky.metal");
/// Fraction of the backing resolution the sky renders at; the layer scales it up smoothly.
const RENDER_SCALE: f64 = 0.5;
/// Frame rate of the animated sky.
const FRAMES_PER_SECOND: f32 = 30.0;

/// Weather inputs for the shader, all normalised to 0...1 except `sun_progress`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SkyParams {
    /// 0 at sunrise, 1 at sunset, outside that range at night.
    pub sun_progress: f32,
    pub cloud_cover: f32,
    pub rain: f32,
    pub snow: f32,
    pub storm: f32,
    pub fog: f32,
    pub is_day: f32,
}

/// Mirrors `SkyUniforms` in `sky.metal`; field order and `repr(C)` keep the layouts equal.
#[repr(C)]
#[derive(Clone, Copy)]
struct Uniforms {
    resolution: [f32; 2],
    time: f32,
    sun_progress: f32,
    cloud_cover: f32,
    rain: f32,
    snow: f32,
    storm: f32,
    fog: f32,
    is_day: f32,
    headroom: f32,
    scroll: f32,
}

pub struct SkyIvars {
    renderer: OnceCell<ShaderRenderer>,
    params: Cell<SkyParams>,
    /// Page whose scroll position drives a gentle parallax.
    page: OnceCell<Retained<NSScrollView>>,
    started: Instant,
    /// Animation time when Reduce Motion froze the sky.
    frozen_at: Cell<Option<f32>>,
    /// Exists only while the view is in a window: the link retains its target, so it is
    /// invalidated when the view leaves the window to break that cycle.
    link: RefCell<Option<Retained<CADisplayLink>>>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = SkyIvars]
    pub struct SkyView;

    impl SkyView {
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<CALayer> {
            match self.ivars().renderer.get() {
                Some(renderer) => Retained::into_super(renderer.layer.clone()),
                None => CALayer::new(),
            }
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            if self.window().is_some() {
                self.install_link();
            } else if let Some(link) = self.ivars().link.borrow_mut().take() {
                link.invalidate();
            }
            self.update_link();
        }

        #[unsafe(method(setHidden:))]
        fn set_hidden(&self, hidden: bool) {
            // SAFETY: forwards to NSView's implementation with the same signature.
            let () = unsafe { msg_send![super(self), setHidden: hidden] };
            self.update_link();
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: forwards to NSView's implementation with the same signature.
            let () = unsafe { msg_send![super(self), layout] };
            if let Some(renderer) = self.ivars().renderer.get() {
                renderer.fit(self, RENDER_SCALE);
            }
            self.render_frame();
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            if let Some(renderer) = self.ivars().renderer.get() {
                renderer.fit(self, RENDER_SCALE);
            }
        }

        #[unsafe(method(step:))]
        fn step(&self, _link: &CADisplayLink) {
            self.render_frame();
        }
    }
);

impl SkyView {
    /// Creates the sky. When Metal is unavailable the view stays a plain layer and the page
    /// keeps its standard background.
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let ivars = SkyIvars {
            renderer: OnceCell::new(),
            params: Cell::new(SkyParams::default()),
            page: OnceCell::new(),
            started: Instant::now(),
            frozen_at: Cell::new(None),
            link: RefCell::new(None),
        };
        match ShaderRenderer::new(SHADER, "sky_vertex", "sky_fragment") {
            Ok(renderer) => assert!(ivars.renderer.set(renderer).is_ok(), "renderer is set once"),
            // The page stays usable on its standard background; the reason goes to the log.
            Err(reason) => eprintln!("Project Notebook: animated sky disabled: {reason}"),
        }
        // SAFETY: NSView's `init` fully initialises the view once the ivars are set.
        let this: Retained<Self> =
            unsafe { msg_send![super(Self::alloc(mtm).set_ivars(ivars)), init] };
        this.setWantsLayer(true);
        this
    }

    fn install_link(&self) {
        if self.ivars().link.borrow().is_some() || self.ivars().renderer.get().is_none() {
            return;
        }
        // SAFETY: `step:` takes the display link; the link is invalidated when the view leaves
        // its window.
        let link = unsafe { display_link(self, self, sel!(step:)) };
        *self.ivars().link.borrow_mut() = Some(link);
    }

    /// Updates the weather the sky depicts.
    pub fn set_params(&self, params: SkyParams) {
        if self.ivars().params.replace(params) != params {
            self.render_frame();
        }
    }

    /// Uses `page`'s scroll position for a gentle parallax.
    pub fn follow_scrolling(&self, page: &NSScrollView) {
        assert!(
            self.ivars().page.set(page.retain()).is_ok(),
            "the sky follows one page"
        );
    }

    fn scroll_fraction(&self) -> f32 {
        let Some(page) = self.ivars().page.get() else {
            return 0.0;
        };
        let visible = page.contentView().bounds();
        let total = page
            .documentView()
            .map_or(0.0, |document| document.frame().size.height);
        let range = total - visible.size.height;
        if range <= 1.0 {
            return 0.0;
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "GPU uniforms are single precision"
        )]
        let fraction = (visible.origin.y / range).clamp(0.0, 1.0) as f32;
        fraction
    }

    /// Runs the display link only while the sky is shown and motion is allowed.
    fn update_link(&self) {
        if let Some(link) = self.ivars().link.borrow().as_ref() {
            let running = self.ivars().renderer.get().is_some()
                && self.window().is_some()
                && !reduce_motion()
                && !self.isHiddenOrHasHiddenAncestor();
            pace(link, FRAMES_PER_SECOND, running);
        }
    }

    fn render_frame(&self) {
        let Some(renderer) = self.ivars().renderer.get() else {
            return;
        };
        if !is_on_screen(self) {
            return;
        }
        let elapsed = self.ivars().started.elapsed().as_secs_f32();
        let time = if reduce_motion() {
            *self.ivars().frozen_at.get().get_or_insert(elapsed)
        } else {
            self.ivars().frozen_at.set(None);
            elapsed
        };
        let params = self.ivars().params.get();
        renderer.draw(&Uniforms {
            resolution: renderer.resolution(),
            time,
            sun_progress: params.sun_progress,
            cloud_cover: params.cloud_cover,
            rain: params.rain,
            snow: params.snow,
            storm: params.storm,
            fog: params.fog,
            is_day: params.is_day,
            headroom: headroom(self),
            scroll: self.scroll_fraction(),
        });
    }
}
