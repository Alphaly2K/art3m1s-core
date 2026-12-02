// SPDX-License-Identifier: MPL-2.0

#![cfg(target_os = "macos")]
#![deny(unsafe_op_in_unsafe_fn)]

mod assets;
mod audio;
mod session;
mod translation;

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use session::Session;

// Metal objects and the game session stay on the thread that owns them.
type Operation = Box<dyn FnOnce(&mut Session) + Send>;
struct Worker {
    sender: mpsc::Sender<Operation>,
    thread: JoinHandle<()>,
}

static WORKERS: LazyLock<Mutex<HashMap<usize, Worker>>> = LazyLock::new(Mutex::default);
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

fn start(root: PathBuf) -> Result<usize, String> {
    let id = NEXT_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| "session IDs exhausted")?;
    let (sender, operations) = mpsc::channel::<Operation>();
    let (ready, initialized) = mpsc::sync_channel(0);
    let thread = thread::Builder::new()
        .name("rnscripter-host".into())
        .spawn(move || {
            objc2::rc::autoreleasepool(|_| {
                let Ok(mut session) = Session::open(&root).map_err(|error| {
                    let _ = ready.send(Err(error));
                }) else {
                    return;
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                while let Ok(operation) = operations.recv() {
                    // A panic can interrupt a render pass. Discard that session.
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        objc2::rc::autoreleasepool(|_| operation(&mut session));
                    }));
                    if result.is_err() {
                        return;
                    }
                }
                if let Err(error) = session.flush() {
                    report_error(&error);
                }
            });
        })
        .map_err(|error| error.to_string())?;
    match initialized.recv() {
        Ok(Ok(())) => {
            WORKERS
                .lock()
                .map_err(|_| "host registry poisoned")?
                .insert(id, Worker { sender, thread });
            Ok(id)
        }
        result => {
            let _ = thread.join();
            Err(result
                .ok()
                .and_then(Result::err)
                .unwrap_or_else(|| "host initialization stopped".into()))
        }
    }
}

fn call<R: Send + 'static>(
    handle: *mut c_void,
    op: impl FnOnce(&mut Session) -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
    let sender = WORKERS
        .lock()
        .map_err(|_| "host registry poisoned")?
        .get(&handle.addr())
        .ok_or("unknown host session")?
        .sender
        .clone();
    let (reply, result) = mpsc::sync_channel(1);
    sender
        .send(Box::new(move |session| {
            let _ = reply.send(op(session));
        }))
        .map_err(|_| "host session stopped")?;
    result.recv().map_err(|_| "host session stopped")?
}

fn ffi<R: Copy>(default: R, f: impl FnOnce() -> Result<R, String>) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            report_error(&error);
            default
        }
        Err(_) => default,
    }
}

pub(crate) fn report_error(error: &str) {
    let _ = std::io::Write::write_fmt(
        &mut io::stderr().lock(),
        format_args!("RNScripter Host: {error}\n"),
    );
}

/// Open a game folder. The path must point to a NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arns_open(game_dir: *const c_char) -> *mut c_void {
    ffi(ptr::null_mut(), || {
        if game_dir.is_null() {
            return Err("missing game directory".into());
        }
        // SAFETY: The caller supplies a live NUL-terminated path for this call.
        let dir = unsafe { CStr::from_ptr(game_dir) }
            .to_str()
            .map_err(|e| e.to_string())?;
        start(PathBuf::from(dir)).map(ptr::without_provenance_mut)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn arns_close(handle: *mut c_void) {
    ffi((), || {
        let worker = WORKERS
            .lock()
            .map_err(|_| "host registry poisoned")?
            .remove(&handle.addr());
        if let Some(Worker { sender, thread }) = worker {
            drop(sender);
            let _ = thread.join();
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn arns_width(handle: *mut c_void) -> u32 {
    ffi(0, || call(handle, |session| Ok(session.extent.width)))
}

#[unsafe(no_mangle)]
pub extern "C" fn arns_height(handle: *mut c_void) -> u32 {
    ffi(0, || call(handle, |session| Ok(session.extent.height)))
}

/// Report the current window state for script queries.
#[unsafe(no_mangle)]
pub extern "C" fn arns_set_fullscreen(handle: *mut c_void, fullscreen: bool) {
    ffi((), || {
        call(handle, move |session| {
            session.set_fullscreen(fullscreen);
            Ok(())
        })
    });
}

/// Take the pending window request. Returns 1 for fullscreen, 0 for windowed or -1 if absent.
#[unsafe(no_mangle)]
pub extern "C" fn arns_take_fullscreen_request(handle: *mut c_void) -> i32 {
    ffi(-1, || {
        call(handle, |session| {
            Ok(session.take_fullscreen_request().map_or(-1, i32::from))
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn arns_tick(handle: *mut c_void, delta_ms: u32) -> i32 {
    ffi(-1, || call(handle, move |session| session.tick(delta_ms)))
}

#[unsafe(no_mangle)]
pub extern "C" fn arns_click(handle: *mut c_void, x: i32, y: i32) {
    ffi((), || {
        call(handle, move |session| {
            session.click(x, y);
            Ok(())
        })
    });
}

/// Supply a pointer position in the session's stage coordinates.
/// An out-of-stage position clears hover and keeps the last script position.
#[unsafe(no_mangle)]
pub extern "C" fn arns_pointer_move(handle: *mut c_void, x: i32, y: i32) {
    ffi((), || {
        call(handle, move |session| {
            session.move_pointer(x, y);
            Ok(())
        })
    });
}

/// Refresh game hover at a stage position. Menu selection and script waits are preserved.
#[unsafe(no_mangle)]
pub extern "C" fn arns_sync_pointer(handle: *mut c_void, x: i32, y: i32) {
    ffi((), || {
        call(handle, move |session| {
            session.sync_pointer(x, y);
            Ok(())
        })
    });
}

/// Report a primary (1), secondary (2), or middle (3) button transition at a stage position.
#[unsafe(no_mangle)]
pub extern "C" fn arns_pointer_button(
    handle: *mut c_void,
    button: u32,
    pressed: bool,
    x: i32,
    y: i32,
) {
    ffi((), || {
        call(handle, move |session| {
            session.pointer_button(button, pressed, x, y);
            Ok(())
        })
    });
}

/// Cancel pending pointer releases without activating a script button.
#[unsafe(no_mangle)]
pub extern "C" fn arns_cancel_pointer_buttons(handle: *mut c_void) {
    ffi((), || {
        call(handle, |session| {
            session.cancel_pointer_buttons();
            Ok(())
        })
    });
}

/// Report one vertical scroll step.
#[unsafe(no_mangle)]
pub extern "C" fn arns_wheel(handle: *mut c_void, up: bool) {
    ffi((), || {
        call(handle, move |session| {
            session.wheel(up);
            Ok(())
        })
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn arns_key(handle: *mut c_void, key: u32) {
    ffi((), || {
        call(handle, move |session| {
            session.key(key);
            Ok(())
        })
    });
}

/// Report a keyboard transition using the same key codes as `arns_key`.
#[unsafe(no_mangle)]
pub extern "C" fn arns_key_event(handle: *mut c_void, key: u32, pressed: bool) {
    ffi((), || {
        call(handle, move |session| {
            session.key_event(key, pressed);
            Ok(())
        })
    });
}

/// Attach a BGRA IOSurface at the session's stage size. Returns zero on success.
///
/// # Safety
/// `surface` must point to a live BGRA IOSurface with the advertised dimensions.
/// The Host must detach it or close the session before releasing it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arns_attach_iosurface(
    handle: *mut c_void,
    surface: *mut c_void,
    width: u32,
    height: u32,
) -> i32 {
    ffi(-1, || {
        let address = surface.expose_provenance();
        call(handle, move |session| {
            // SAFETY: The caller keeps the surface alive until detach or close.
            unsafe {
                session.attach_iosurface(address, art3m1s_render::Extent2D::new(width, height))
            }?;
            Ok(0)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn arns_detach_iosurface(handle: *mut c_void) {
    ffi((), || {
        call(handle, |session| {
            session.detach_iosurface();
            Ok(())
        })
    });
}

/// Publish the latest rendered frame, waiting for the IOSurface to be ready.
#[unsafe(no_mangle)]
pub extern "C" fn arns_present(handle: *mut c_void) -> i32 {
    ffi(-1, || {
        call(handle, |session| {
            session.present()?;
            Ok(0)
        })
    })
}

/// Copy the latest frame. `output` must be writable for `length` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arns_read_rgba(
    handle: *mut c_void,
    output: *mut u8,
    length: usize,
) -> i32 {
    ffi(-1, || {
        if output.is_null() || length > isize::MAX as usize {
            return Err("invalid pixel buffer".into());
        }
        let pixels = call(handle, move |session| session.read_rgba(length))?;
        // SAFETY: The caller provides a live, independent output buffer. The worker
        // checked its advertised capacity before reading back the frame.
        unsafe { ptr::copy_nonoverlapping(pixels.as_ptr(), output, pixels.len()) };
        Ok(0)
    })
}

/// Replace translations from a NUL-terminated JSON object of string pairs.
/// A null pointer clears the dictionary.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arns_set_translation(handle: *mut c_void, json: *const c_char) -> i32 {
    ffi(-1, || {
        let values = if json.is_null() {
            HashMap::new()
        } else {
            // SAFETY: The caller supplies a live NUL-terminated JSON string for this call.
            serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes())
                .map_err(|e| e.to_string())?
        };
        call(handle, move |session| {
            session.set_translation(values);
            Ok(0)
        })
    })
}

/// Configure this game's save folder before the first tick. The directory path
/// must be a live NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arns_set_save_directory(
    handle: *mut c_void,
    directory: *const c_char,
) -> i32 {
    ffi(-1, || {
        if directory.is_null() {
            return Err("missing save directory".into());
        }
        // SAFETY: The caller supplies a live NUL-terminated path for this call.
        let path = unsafe { CStr::from_ptr(directory) }
            .to_str()
            .map_err(|error| error.to_string())?;
        let path = PathBuf::from(path);
        call(handle, move |session| {
            session.set_save_directory(&path)?;
            Ok(0)
        })
    })
}

/// Pause or resume the script and audio. Ticks and input are ignored while paused.
/// Pass only active playback time to `arns_tick` after resuming.
#[unsafe(no_mangle)]
pub extern "C" fn arns_set_paused(handle: *mut c_void, paused: bool) {
    ffi((), || {
        call(handle, move |session| {
            session.set_paused(paused);
            Ok(())
        })
    });
}

/// Enable or disable new translation requests for this session.
#[unsafe(no_mangle)]
pub extern "C" fn arns_set_online_translation(handle: *mut c_void, enabled: bool) -> i32 {
    ffi(-1, || {
        call(handle, move |session| {
            session.set_online_translation(enabled);
            Ok(0)
        })
    })
}

/// Copy the next UTF-8 request without a NUL terminator, up to 65536 bytes.
/// Returns zero for an empty queue and a negative value on failure. A short
/// buffer leaves the request queued.
///
/// # Safety
/// `output` must be writable for `capacity` bytes during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arns_take_translation_request(
    handle: *mut c_void,
    output: *mut u8,
    capacity: usize,
) -> isize {
    ffi(-1, || {
        if output.is_null() || capacity > isize::MAX as usize {
            return Err("invalid translation request buffer".into());
        }
        let request = call(handle, move |session| {
            session.take_translation_request(capacity)
        })?;
        let Some(request) = request else {
            return Ok(0);
        };
        // SAFETY: The worker checked the length against the caller's capacity.
        unsafe { ptr::copy_nonoverlapping(request.as_ptr(), output, request.len()) };
        Ok(request.len() as isize)
    })
}
