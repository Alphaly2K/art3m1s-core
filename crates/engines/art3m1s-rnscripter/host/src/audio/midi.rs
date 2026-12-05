// SPDX-License-Identifier: MPL-2.0

use std::ffi::{CStr, c_char, c_void};
use std::ptr::null_mut;
use std::slice;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use objc2::encode::{Encode, Encoding};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};

use super::{Fade, MAX_SAMPLES, Mixer, Track};

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {}

#[repr(C)]
struct AudioComponentDescription {
    component_type: u32,
    subtype: u32,
    manufacturer: u32,
    flags: u32,
    flags_mask: u32,
}

// SAFETY: This is the AudioToolbox C layout of five contiguous UInt32 fields.
unsafe impl Encode for AudioComponentDescription {
    const ENCODING: Encoding =
        Encoding::Struct("AudioComponentDescription", &[const { Encoding::UInt }; 5]);
}

const DLS_SYNTH: AudioComponentDescription = AudioComponentDescription {
    component_type: u32::from_be_bytes(*b"aumu"),
    subtype: u32::from_be_bytes(*b"dls "),
    manufacturer: u32::from_be_bytes(*b"appl"),
    flags: 0,
    flags_mask: 0,
};
const OFFLINE_MODE: isize = 0;
const RENDER_SUCCESS: isize = 0;
const BLOCK_FRAMES: u32 = 4096;

type Object = Retained<AnyObject>;

type AudioError = *mut AnyObject;

fn error_message(operation: &str, error: AudioError) -> String {
    if !error.is_null() {
        // SAFETY: The NSError is valid in the caller's active autorelease pool.
        unsafe {
            let description: *mut AnyObject = msg_send![error, localizedDescription];
            let utf8: *const c_char = msg_send![description, UTF8String];
            if !utf8.is_null() {
                return format!("{operation}: {}", CStr::from_ptr(utf8).to_string_lossy());
            }
        }
    }
    operation.into()
}

struct Request {
    bytes: Vec<u8>,
    path: String,
    repeat: bool,
    loop_start: usize,
    fade: Option<Fade>,
}

#[derive(Default)]
struct Queue {
    pending: Option<Request>,
    rendering: Option<u64>,
    generation: u64,
    closed: bool,
}

pub(super) struct Worker {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(super) fn start(
        mixer: Arc<Mutex<Mixer>>,
        rate: usize,
        channels: usize,
    ) -> Result<Self, String> {
        Self::spawn(mixer, move |bytes, cancelled| {
            render(bytes, rate, channels, cancelled)
        })
    }

    fn spawn(
        mixer: Arc<Mutex<Mixer>>,
        prepare: impl Fn(&[u8], &dyn Fn() -> bool) -> Result<Option<Vec<f32>>, String> + Send + 'static,
    ) -> Result<Self, String> {
        let queue = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let shared = Arc::clone(&queue);
        let thread = thread::Builder::new()
            .name("rnscripter-midi".into())
            .spawn(move || {
                let (state, ready) = &*shared;
                loop {
                    let (request, generation) = {
                        let Ok(queue) = state.lock().and_then(|queue| {
                            ready
                                .wait_while(queue, |queue| queue.pending.is_none() && !queue.closed)
                        }) else {
                            return;
                        };
                        let mut queue = queue;
                        if queue.closed {
                            return;
                        }
                        queue.rendering = Some(queue.generation);
                        (queue.pending.take().unwrap(), queue.generation)
                    };
                    let cancelled = || {
                        state
                            .lock()
                            .map_or(true, |queue| queue.closed || queue.generation != generation)
                    };
                    let result = prepare(&request.bytes, &cancelled);
                    let Ok(mut queue) = state.lock() else { return };
                    if queue.closed || queue.generation != generation {
                        if queue.rendering == Some(generation) {
                            queue.rendering = None;
                        }
                        continue;
                    }
                    match result {
                        Ok(Some(samples)) => {
                            let track = Track::new(samples, request.repeat, request.loop_start)
                                .with_fade(request.fade);
                            // Publish while holding the queue lock, so Stop and Play can retire it atomically.
                            let previous = mixer
                                .lock()
                                .ok()
                                .and_then(|mut mixer| mixer.bgm.replace(track));
                            if queue.rendering == Some(generation) {
                                queue.rendering = None;
                            }
                            drop(queue);
                            drop(previous);
                        }
                        Ok(None) => {
                            if queue.rendering == Some(generation) {
                                queue.rendering = None;
                            }
                        }
                        Err(error) => {
                            if queue.rendering == Some(generation) {
                                queue.rendering = None;
                            }
                            drop(queue);
                            crate::report_error(&format!(
                                "cannot play {:?}: {error}",
                                request.path
                            ));
                        }
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            queue,
            thread: Some(thread),
        })
    }

    pub(super) fn prepare(
        &self,
        bytes: Vec<u8>,
        path: &str,
        repeat: bool,
        loop_start: usize,
        fade: Option<Fade>,
    ) -> Result<(), String> {
        let (state, ready) = &*self.queue;
        let mut queue = state.lock().map_err(|_| "MIDI worker is unavailable")?;
        queue.generation = queue.generation.wrapping_add(1);
        let previous = queue.pending.replace(Request {
            bytes,
            path: path.into(),
            repeat,
            loop_start,
            fade,
        });
        ready.notify_one();
        drop(queue);
        drop(previous);
        Ok(())
    }

    pub(super) fn is_active(&self) -> bool {
        self.queue.0.lock().is_ok_and(|queue| {
            !queue.closed
                && (queue.pending.is_some() || queue.rendering == Some(queue.generation))
        })
    }

    pub(super) fn cancel(&self) {
        self.clear(false);
    }

    fn clear(&self, closed: bool) {
        let (state, ready) = &*self.queue;
        if let Ok(mut queue) = state.lock() {
            queue.generation = queue.generation.wrapping_add(1);
            queue.closed = closed;
            let pending = queue.pending.take();
            if closed {
                ready.notify_one();
            }
            drop(queue);
            drop(pending);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.clear(true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) fn render(
    bytes: &[u8],
    rate: usize,
    channels: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Vec<f32>>, String> {
    if cancelled() {
        return Ok(None);
    }
    if rate == 0 || channels == 0 {
        return Err("invalid MIDI output format".into());
    }
    autoreleasepool(|_| {
        // SAFETY: The AVFAudio and Foundation selectors use their SDK argument types.
        // Owned objects and all borrowed track and buffer pointers stay inside this pool.
        unsafe {
            let engine: Object = msg_send![class!(AVAudioEngine), new];
            let synth: Option<Object> = msg_send![msg_send![class!(AVAudioUnitMIDIInstrument), alloc], initWithAudioComponentDescription: DLS_SYNTH];
            let synth = synth.ok_or("could not create the MIDI synthesizer")?;
            let format: Option<Object> = msg_send![msg_send![class!(AVAudioFormat), alloc],
                initStandardFormatWithSampleRate: rate as f64, channels: 2u32];
            let format = format.ok_or("could not create the MIDI rendering format")?;
            let mixer: *mut AnyObject = msg_send![&engine, mainMixerNode];
            let (): () = msg_send![&engine, attachNode: &*synth];
            let (): () = msg_send![&engine, connect: &*synth, to: mixer, format: &*format];

            let sequencer: Object = msg_send![msg_send![class!(AVAudioSequencer), alloc], initWithAudioEngine: &*engine];
            let data: *mut AnyObject = msg_send![class!(NSData), dataWithBytes: bytes.as_ptr().cast::<c_void>(), length: bytes.len()];
            let mut error = null_mut::<AnyObject>();
            let loaded: Bool = msg_send![&sequencer, loadFromData: data, options: 0usize, error: &mut error as *mut AudioError];
            if !loaded.as_bool() {
                return Err(error_message("could not load MIDI sequence", error));
            }
            let tracks: *mut AnyObject = msg_send![&sequencer, tracks];
            let count: usize = msg_send![tracks, count];
            let mut duration = 0.0f64;
            for index in 0..count {
                let track: *mut AnyObject = msg_send![tracks, objectAtIndex: index];
                let (): () = msg_send![track, setDestinationAudioUnit: &*synth];
                let length: f64 = msg_send![track, lengthInSeconds];
                duration = duration.max(length);
            }
            let frames = (duration * rate as f64).ceil();
            if !frames.is_finite() || frames < 1.0 || frames > (MAX_SAMPLES / channels) as f64 {
                return Err("MIDI output exceeds size limit or has no duration".into());
            }
            let frames = frames as usize;
            if cancelled() {
                return Ok(None);
            }

            error = null_mut();
            let enabled: Bool = msg_send![&engine, enableManualRenderingMode: OFFLINE_MODE,
                format: &*format, maximumFrameCount: BLOCK_FRAMES, error: &mut error as *mut AudioError];
            if !enabled.as_bool() {
                return Err(error_message("could not enable MIDI rendering", error));
            }
            error = null_mut();
            let started: Bool =
                msg_send![&engine, startAndReturnError: &mut error as *mut AudioError];
            if !started.as_bool() {
                return Err(error_message("could not start MIDI renderer", error));
            }
            error = null_mut();
            let playing: Bool =
                msg_send![&sequencer, startAndReturnError: &mut error as *mut AudioError];
            if !playing.as_bool() {
                return Err(error_message("could not start MIDI sequencer", error));
            }
            let pcm: Option<Object> = msg_send![msg_send![class!(AVAudioPCMBuffer), alloc],
                initWithPCMFormat: &*format, frameCapacity: BLOCK_FRAMES];
            let pcm = pcm.ok_or("could not allocate a MIDI sample buffer")?;
            let mut samples = Vec::with_capacity(frames * channels);
            let mut rendered = 0;
            while rendered < frames && !cancelled() {
                let block = (frames - rendered).min(BLOCK_FRAMES as usize) as u32;
                error = null_mut();
                let status: isize = msg_send![&engine, renderOffline: block, toBuffer: &*pcm, error: &mut error as *mut AudioError];
                if status != RENDER_SUCCESS || !error.is_null() {
                    return Err(error_message("could not render MIDI samples", error));
                }
                let len: u32 = msg_send![&pcm, frameLength];
                let planes: *const *const f32 = msg_send![&pcm, floatChannelData];
                if len == 0 || len > block || planes.is_null() {
                    return Err("invalid MIDI sample buffer".into());
                }
                // The standard format has two noninterleaved Float32 channels.
                let left = slice::from_raw_parts(*planes, len as usize);
                let right = slice::from_raw_parts(*planes.add(1), len as usize);
                for (&left, &right) in left.iter().zip(right) {
                    if channels == 1 {
                        samples.push((left + right) * 0.5);
                    } else {
                        samples.push(left);
                        samples.extend(std::iter::repeat_n(right, channels - 1));
                    }
                }
                rendered += len as usize;
            }
            let (): () = msg_send![&sequencer, stop];
            let (): () = msg_send![&engine, stop];
            Ok((rendered == frames).then_some(samples))
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn newest_midi_request_supersedes_running_and_queued_work() {
        let timeout = Duration::from_secs(3);
        let mixer = Arc::new(Mutex::new(Mixer::new()));
        mixer.lock().unwrap().paused = true;
        let (started, active) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let (cancelled, cancelled_status) = mpsc::channel();
        let worker = Worker::spawn(Arc::clone(&mixer), move |bytes, is_cancelled| {
            let id = bytes[0];
            started.send(id).unwrap();
            proceed
                .recv_timeout(timeout)
                .map_err(|error| error.to_string())?;
            cancelled.send(is_cancelled()).unwrap();
            Ok(Some(vec![f32::from(id) / 10.0]))
        })
        .unwrap();
        assert!(!worker.is_active());
        worker.prepare(vec![1], "first", true, 0, None).unwrap();
        assert!(worker.is_active());
        assert_eq!(active.recv_timeout(timeout).unwrap(), 1);
        assert!(worker.is_active());
        worker.prepare(vec![2], "queued", true, 0, None).unwrap();
        worker.prepare(vec![3], "latest", true, 0, None).unwrap();
        assert!(worker.is_active());
        release.send(()).unwrap();
        assert!(cancelled_status.recv_timeout(timeout).unwrap());
        assert_eq!(active.recv_timeout(timeout).unwrap(), 3);
        assert!(worker.is_active());
        assert!(mixer.lock().unwrap().bgm.is_none());
        release.send(()).unwrap();
        assert!(!cancelled_status.recv_timeout(timeout).unwrap());
        let until = Instant::now() + timeout;
        while (mixer.lock().unwrap().bgm.is_none() || worker.is_active())
            && Instant::now() < until
        {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!worker.is_active());
        {
            let mut mixer = mixer.lock().unwrap();
            assert!(mixer.bgm.is_some());
            let mut output = [0.0];
            mixer.mix(&mut output);
            assert_eq!(output, [0.0]);
            mixer.paused = false;
            mixer.mix(&mut output);
            assert_eq!(output, [0.3]);
        }
        worker.prepare(vec![4], "stopped", true, 0, None).unwrap();
        assert_eq!(active.recv_timeout(timeout).unwrap(), 4);
        worker.prepare(vec![5], "discarded", true, 0, None).unwrap();
        assert!(worker.is_active());
        worker.cancel();
        assert!(!worker.is_active());
        mixer.lock().unwrap().bgm = None;
        release.send(()).unwrap();
        assert!(cancelled_status.recv_timeout(timeout).unwrap());
        drop(worker);
        assert!(mixer.lock().unwrap().bgm.is_none());
        assert!(active.try_recv().is_err());
    }
}
