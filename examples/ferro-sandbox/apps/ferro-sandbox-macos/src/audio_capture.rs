//! Live capture of the Mac's sound output with `ScreenCaptureKit`.
//!
//! `ScreenCaptureKit` delivers the audio mixed for the display, excluding this app's own sounds,
//! on a private serial queue. Each buffer is mixed to mono and analysed there; the latest
//! [`AudioFrame`] is published through [`AudioTap`] for the renderer to read at display rate.
//! Lifecycle changes (started, refused, stopped by the system) reach the portable reducer as
//! events through [`AppEventProxy`]; samples never do.
//!
//! macOS asks the user for Screen & System Audio Recording permission the first time.

use std::mem::size_of;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use ferro_sdk::AppEventProxy;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, kAudioFormatFlagIsFloat};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer, CMTime,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamErrorCode, SCStreamErrorDomain, SCStreamOutput, SCStreamOutputType,
};
use ferro_sandbox_audio::{Analyzer, AudioFrame};
use ferro_sandbox_core::Event;

/// Sample rate requested from `ScreenCaptureKit`.
const SAMPLE_RATE: u16 = 48_000;
/// Most buffers a capture delivers at once: one per channel when non-interleaved.
const MAX_BUFFERS: usize = 8;
/// Debug-only capture outcome injected by native UI automation (`success` or `failure`).
const UI_TEST_AUDIO_CAPTURE_ENV: &str = "FERRO_UI_TEST_AUDIO_CAPTURE";

enum TestCaptureOutcome {
    Started,
    Failed,
}

/// The latest analysis of the captured sound, shared between the capture queue and the UI.
pub struct AudioTap {
    analysis: Mutex<Analysis>,
    latest: Mutex<AudioFrame>,
}

struct Analysis {
    analyzer: Analyzer,
    sample_rate: f64,
    mono: Vec<f32>,
}

impl AudioTap {
    fn new() -> Self {
        Self {
            analysis: Mutex::new(Analysis {
                analyzer: Analyzer::new(f64_to_f32(f64::from(SAMPLE_RATE))),
                sample_rate: f64::from(SAMPLE_RATE),
                mono: Vec::new(),
            }),
            latest: Mutex::new(AudioFrame::default()),
        }
    }

    /// A copy of the most recent analysis.
    pub fn frame(&self) -> AudioFrame {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn reset(&self) {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = AudioFrame::default();
    }

    /// Mixes `channels` to mono, analyses it, and publishes the result.
    fn push(&self, sample_rate: f64, channels: &[&[f32]], interleaved: usize) {
        let mut analysis = self.analysis.lock().unwrap_or_else(PoisonError::into_inner);
        if (analysis.sample_rate - sample_rate).abs() > f64::EPSILON {
            analysis.analyzer = Analyzer::new(f64_to_f32(sample_rate));
            analysis.sample_rate = sample_rate;
        }
        let Analysis { analyzer, mono, .. } = &mut *analysis;
        mono.clear();
        if let [single] = channels {
            // One buffer: `interleaved` channels share it, frame by frame.
            let width = interleaved.max(1);
            mono.extend(
                single
                    .chunks_exact(width)
                    .map(|frame| frame.iter().sum::<f32>() / usize_to_f32(width)),
            );
        } else {
            let frames = channels
                .iter()
                .map(|channel| channel.len())
                .min()
                .unwrap_or(0);
            mono.extend((0..frames).map(|index| {
                channels.iter().map(|channel| channel[index]).sum::<f32>()
                    / usize_to_f32(channels.len())
            }));
        }
        if analyzer.push(mono) {
            *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = analyzer.frame().clone();
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "audio sample rates fit f32 exactly"
)]
const fn f64_to_f32(value: f64) -> f32 {
    value as f32
}

#[allow(clippy::cast_precision_loss, reason = "channel counts are tiny")]
const fn usize_to_f32(value: usize) -> f32 {
    value as f32
}

/// `AudioBufferList` with room for several buffers, laid out like the C variable-length struct.
#[repr(C)]
struct BufferList {
    count: u32,
    buffers: [AudioBuffer; MAX_BUFFERS],
}

/// Reads a captured sample buffer as 32-bit float PCM and feeds it to `tap`.
fn consume(tap: &AudioTap, sample: &CMSampleBuffer) {
    // SAFETY: reading the format of a valid sample buffer delivered by ScreenCaptureKit.
    let Some(format) = (unsafe { sample.format_description() }) else {
        return;
    };
    // SAFETY: audio sample buffers carry an audio format description; null means "unknown".
    let Some(description) =
        (unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref() })
    else {
        return;
    };
    if description.mFormatFlags & kAudioFormatFlagIsFloat == 0 || description.mBitsPerChannel != 32
    {
        return;
    }
    let mut list = BufferList {
        count: 0,
        buffers: [AudioBuffer {
            mNumberChannels: 0,
            mDataByteSize: 0,
            mData: null_mut(),
        }; MAX_BUFFERS],
    };
    // Core Media requires the exact size of the list it will fill, so ask for it first.
    let mut needed = 0_usize;
    // SAFETY: only the required size is written; no list or block buffer is requested.
    let probe = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            &raw mut needed,
            null_mut(),
            0,
            None,
            None,
            0,
            null_mut(),
        )
    };
    if probe != 0 || needed > size_of::<BufferList>() {
        return;
    }
    let mut block: *mut CMBlockBuffer = null_mut();
    // SAFETY: `list` is a correctly aligned `AudioBufferList` with room for `needed` bytes, the
    // size Core Media asked for; it returns a retained block buffer backing the data.
    let status = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            null_mut(),
            (&raw mut list).cast::<AudioBufferList>(),
            needed,
            None,
            None,
            0,
            &raw mut block,
        )
    };
    // SAFETY: on success Core Media handed over one reference to `block`, released on drop.
    let _block = NonNull::new(block).map(|block| unsafe { CFRetained::from_raw(block) });
    if status != 0 {
        return;
    }
    let count = usize::try_from(list.count).unwrap_or(0).min(MAX_BUFFERS);
    let channels = list.buffers[..count]
        .iter()
        .filter(|buffer| !buffer.mData.is_null())
        .map(|buffer| {
            let samples = usize::try_from(buffer.mDataByteSize).unwrap_or(0) / size_of::<f32>();
            // SAFETY: Core Media guarantees `mData` holds `mDataByteSize` bytes of float samples,
            // kept alive by `_block` for the duration of this function.
            unsafe { std::slice::from_raw_parts(buffer.mData.cast::<f32>(), samples) }
        })
        .collect::<Vec<_>>();
    let interleaved = list.buffers.first().map_or(1, |buffer| {
        usize::try_from(buffer.mNumberChannels).unwrap_or(1)
    });
    tap.push(description.mSampleRate, &channels, interleaved);
}

fn describe(error: Option<&NSError>) -> String {
    let Some(error) = error else {
        return "The system did not provide a reason.".to_owned();
    };
    // SAFETY: the error domain constant is provided by ScreenCaptureKit.
    let declined = error
        .domain()
        .isEqualToString(unsafe { SCStreamErrorDomain })
        && error.code() == SCStreamErrorCode::UserDeclined.0;
    if declined {
        "Ferro Sandbox needs permission to record your Mac's sound. Allow it in System Settings, \
         under Privacy & Security › Screen & System Audio Recording."
            .to_owned()
    } else {
        error.localizedDescription().to_string()
    }
}

pub struct OutputIvars {
    tap: Arc<AudioTap>,
    proxy: AppEventProxy<Event>,
}

define_class!(
    /// Receives captured buffers on the capture queue and stream failures from the system.
    #[unsafe(super = NSObject)]
    #[ivars = OutputIvars]
    struct CaptureOutput;

    unsafe impl NSObjectProtocol for CaptureOutput {}

    unsafe impl SCStreamOutput for CaptureOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            // Screen frames are requested at 2×2 pixels, once a second, and ignored: the stream
            // only exists for its audio.
            if kind == SCStreamOutputType::Audio {
                consume(&self.ivars().tap, sample);
            }
        }
    }

    unsafe impl SCStreamDelegate for CaptureOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            // A send error means the application is terminating; nothing is left to update.
            self.ivars()
                .proxy
                .send(Event::CaptureFailed(describe(Some(error))))
                .ok();
        }
    }
);

impl CaptureOutput {
    fn new(tap: Arc<AudioTap>, proxy: AppEventProxy<Event>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars { tap, proxy });
        // SAFETY: NSObject's `init` has its declared Objective-C signature.
        unsafe { msg_send![super(this), init] }
    }
}

/// A running stream and the object receiving its output.
struct Running {
    stream: Retained<SCStream>,
    _output: Retained<CaptureOutput>,
}

// SAFETY: ScreenCaptureKit streams may be started and stopped from any thread (they report on
// queues of their own), and `CaptureOutput` only holds thread-safe ivars.
unsafe impl Send for Running {}

impl Default for AudioCapture {
    fn default() -> Self {
        Self::new()
    }
}

/// Starts and stops system audio capture for the visualizer.
pub struct AudioCapture {
    tap: Arc<AudioTap>,
    running: Arc<Mutex<Option<Running>>>,
    /// Incremented by every start and stop, so a stream that finishes starting after the user
    /// left is discarded.
    generation: Arc<AtomicU64>,
}

impl AudioCapture {
    fn new() -> Self {
        Self {
            tap: Arc::new(AudioTap::new()),
            running: Arc::new(Mutex::new(None)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The analysis the renderer reads from.
    pub fn tap(&self) -> Arc<AudioTap> {
        Arc::clone(&self.tap)
    }

    /// Asks for the shareable content (prompting for permission the first time), then starts an
    /// audio stream; the outcome arrives as [`Event::CaptureStarted`] or [`Event::CaptureFailed`].
    pub fn start(&self, proxy: AppEventProxy<Event>) {
        self.tap.reset();
        if let Some(outcome) = test_capture_outcome() {
            let event = match outcome {
                TestCaptureOutcome::Started => Event::CaptureStarted,
                TestCaptureOutcome::Failed => {
                    Event::CaptureFailed("Test audio capture failure".to_owned())
                }
            };
            proxy.send(event).ok();
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let current = Arc::clone(&self.generation);
        let running = Arc::clone(&self.running);
        let tap = Arc::clone(&self.tap);
        let handler = RcBlock::new(
            move |content: *mut SCShareableContent, error: *mut NSError| {
                if current.load(Ordering::SeqCst) != generation {
                    return;
                }
                // SAFETY: ScreenCaptureKit passes either valid objects or null.
                let (content, error) = unsafe { (content.as_ref(), error.as_ref()) };
                let result = content
                    .ok_or_else(|| describe(error))
                    .and_then(|content| open(content, Arc::clone(&tap), proxy.clone()));
                match result {
                    Ok(stream) => {
                        let started = proxy.clone();
                        let completion = RcBlock::new(move |error: *mut NSError| {
                            // SAFETY: ScreenCaptureKit passes either a valid error or null.
                            let event = match unsafe { error.as_ref() } {
                                None => Event::CaptureStarted,
                                Some(error) => Event::CaptureFailed(describe(Some(error))),
                            };
                            started.send(event).ok();
                        });
                        // SAFETY: starting a fully configured stream; the completion is retained by it.
                        unsafe {
                            stream
                                .stream
                                .startCaptureWithCompletionHandler(Some(&completion));
                        };
                        *running.lock().unwrap_or_else(PoisonError::into_inner) = Some(stream);
                    }
                    Err(reason) => {
                        proxy.send(Event::CaptureFailed(reason)).ok();
                    }
                }
            },
        );
        // SAFETY: the handler is retained by ScreenCaptureKit until it runs.
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    }

    /// Stops the stream, if any, and discards one that is still starting.
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(running) = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            // SAFETY: stopping a stream this capture started; no completion is needed.
            unsafe { running.stream.stopCaptureWithCompletionHandler(None) };
        }
        self.tap.reset();
    }
}

#[cfg(debug_assertions)]
fn test_capture_outcome() -> Option<TestCaptureOutcome> {
    match std::env::var(UI_TEST_AUDIO_CAPTURE_ENV).ok().as_deref() {
        Some("failure") => Some(TestCaptureOutcome::Failed),
        Some(_) => Some(TestCaptureOutcome::Started),
        None => None,
    }
}

#[cfg(not(debug_assertions))]
const fn test_capture_outcome() -> Option<TestCaptureOutcome> {
    None
}

/// Builds an audio stream over the main display, excluding this app's own sound.
fn open(
    content: &SCShareableContent,
    tap: Arc<AudioTap>,
    proxy: AppEventProxy<Event>,
) -> Result<Running, String> {
    // SAFETY: reading the displays of valid shareable content.
    let display = unsafe { content.displays() }
        .firstObject()
        .ok_or_else(|| "No display is available to capture sound from.".to_owned())?;
    // SAFETY: every call below configures freshly created ScreenCaptureKit objects.
    unsafe {
        let filter = SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            &display,
            &NSArray::new(),
        );
        let configuration = SCStreamConfiguration::new();
        configuration.setCapturesAudio(true);
        configuration
            .setSampleRate(isize::try_from(SAMPLE_RATE).expect("a 16-bit rate fits isize"));
        configuration.setChannelCount(2);
        configuration.setExcludesCurrentProcessAudio(true);
        configuration.setWidth(2);
        configuration.setHeight(2);
        configuration.setShowsCursor(false);
        configuration.setMinimumFrameInterval(CMTime::new(1, 1));
        let output = CaptureOutput::new(tap, proxy);
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &configuration,
            Some(ProtocolObject::from_ref(&*output)),
        );
        let queue = DispatchQueue::new("dev.ferro.ferro-sandbox.audio-capture", None);
        for kind in [SCStreamOutputType::Audio, SCStreamOutputType::Screen] {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    kind,
                    Some(&queue),
                )
                .map_err(|error| describe(Some(&error)))?;
        }
        Ok(Running {
            stream,
            _output: output,
        })
    }
}
