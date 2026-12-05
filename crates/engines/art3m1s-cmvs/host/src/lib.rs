// SPDX-License-Identifier: MPL-2.0

#![cfg(target_os = "macos")]
#![deny(unsafe_op_in_unsafe_fn)]

mod input;
mod session;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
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

fn start(root: PathBuf, saves: PathBuf, profile: Option<String>) -> Result<usize, String> {
    let id = NEXT_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| "session IDs exhausted")?;
    let (sender, operations) = mpsc::channel::<Operation>();
    let (ready, initialized) = mpsc::sync_channel(0);
    let thread = thread::Builder::new()
        .name("cmvs-host".into())
        .spawn(move || {
            objc2::rc::autoreleasepool(|_| {
                let Ok(mut session) = Session::open(root, saves, profile).map_err(|error| {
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

thread_local! {
    static LAST_ERROR: RefCell<Option<CString>> = const { RefCell::new(None) };
}

fn remember_error(error: &str) {
    LAST_ERROR.with(|last| *last.borrow_mut() = CString::new(error.replace('\0', " ")).ok());
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_last_error() -> *const c_char {
    LAST_ERROR.with(|last| {
        last.borrow()
            .as_ref()
            .map_or(ptr::null(), |error| error.as_ptr())
    })
}

fn ffi<R: Copy>(default: R, f: impl FnOnce() -> Result<R, String>) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            remember_error(&error);
            report_error(&error);
            default
        }
        Err(_) => {
            remember_error("CMVS Host panicked");
            default
        }
    }
}

pub(crate) fn report_error(error: &str) {
    let _ = std::io::Write::write_fmt(
        &mut io::stderr().lock(),
        format_args!("CMVS Host: {error}\n"),
    );
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn acmvs_open(root: *const c_char, saves: *const c_char) -> *mut c_void {
    unsafe { acmvs_open_profile(root, saves, ptr::null()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn acmvs_open_profile(
    root: *const c_char,
    saves: *const c_char,
    profile: *const c_char,
) -> *mut c_void {
    ffi(ptr::null_mut(), || {
        if root.is_null() || saves.is_null() {
            return Err("missing resource or save directory".into());
        }
        // The caller owns the NUL-terminated path strings for the duration of the call.
        let root = unsafe { CStr::from_ptr(root) }
            .to_str()
            .map_err(|error| error.to_string())?;
        let saves = unsafe { CStr::from_ptr(saves) }
            .to_str()
            .map_err(|error| error.to_string())?;
        let profile = if profile.is_null() {
            None
        } else {
            let text = unsafe { CStr::from_ptr(profile) }
                .to_str()
                .map_err(|error| error.to_string())?;
            Some(text.to_owned())
        };
        start(PathBuf::from(root), PathBuf::from(saves), profile).map(ptr::without_provenance_mut)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_close(handle: *mut c_void) {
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
pub extern "C" fn acmvs_width(handle: *mut c_void) -> u32 {
    ffi(0, || call(handle, |session| Ok(session.extent.width)))
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_height(handle: *mut c_void) -> u32 {
    ffi(0, || call(handle, |session| Ok(session.extent.height)))
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_tick(handle: *mut c_void, delta_ms: u32) -> i32 {
    ffi(-1, || call(handle, move |session| session.tick(delta_ms)))
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_set_paused(handle: *mut c_void, paused: bool) {
    ffi((), || call(handle, move |session| session.pause(paused)));
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_input(
    handle: *mut c_void,
    kind: u32,
    x: f32,
    y: f32,
    code: i32,
    value: f32,
) {
    ffi((), || {
        call(handle, move |session| {
            session.input(kind, code, x, y, value)
        })
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn acmvs_read_rgba(
    handle: *mut c_void,
    output: *mut u8,
    length: usize,
) -> i32 {
    ffi(-1, || {
        if output.is_null() || length > isize::MAX as usize {
            return Err("invalid pixel buffer".into());
        }
        let pixels = call(handle, move |session| session.read_rgba(length))?;
        // The caller owns a writable buffer of at least `length` bytes.
        unsafe { ptr::copy_nonoverlapping(pixels.as_ptr(), output, pixels.len()) };
        Ok(0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_attach_iosurface(
    handle: *mut c_void,
    surface: *mut c_void,
    width: u32,
    height: u32,
) -> i32 {
    let address = surface.expose_provenance();
    ffi(-1, || {
        call(handle, move |session| {
            session.attach(address, width, height).map(|()| 0)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_detach_iosurface(handle: *mut c_void) {
    ffi((), || {
        call(handle, |session| {
            session.detach();
            Ok(())
        })
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn acmvs_present(handle: *mut c_void) -> i32 {
    ffi(-1, || call(handle, |session| session.present().map(|()| 0)))
}
