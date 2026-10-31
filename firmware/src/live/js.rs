//! The JavaScript engine for live programs (QuickJS-ng behind `components/w7c_js`): one runtime
//! per program, values crossing as JSON, memory from PSRAM with a limit, a stack limit, and a time
//! budget (time spent in host calls doesn't count). The script reaches the device only through
//! `__host(name, args)`, answered by the closure given to [`Js::new`].

use std::ffi::{CStr, CString, c_char, c_void};
use std::time::Duration;

use anyhow::{Result, anyhow};
use esp_idf_svc::sys;
use serde_json::Value;

/// Answers a host call: its name and arguments, the answer or an error message.
pub type Host = dyn FnMut(&str, &Value) -> Result<Value, String>;

pub struct Js {
    raw: *mut sys::w7c_js,
    /// Owned here; the C side holds a pointer to it.
    _host: Box<Box<Host>>,
}

impl Js {
    pub fn new(memory: usize, stack: usize, host: impl FnMut(&str, &Value) -> Result<Value, String> + 'static) -> Result<Self> {
        let mut host: Box<Box<Host>> = Box::new(Box::new(host));
        let ctx = (&mut *host as *mut Box<Host>).cast::<c_void>();
        // SAFETY: the context outlives the runtime (both owned by `Js`, the runtime freed first).
        let raw = unsafe { sys::w7c_js_new(memory, stack, Some(trampoline), ctx) };
        if raw.is_null() {
            return Err(anyhow!("not enough memory for a JavaScript runtime"));
        }
        Ok(Self { raw, _host: host })
    }

    /// Evaluates `source` (functions the program's script will use), named `filename` in errors.
    pub fn eval(&mut self, source: &str, filename: &str, budget: Duration) -> Result<(), String> {
        let filename = CString::new(filename).map_err(|_| "bad file name".to_owned())?;
        let mut error: *mut c_char = std::ptr::null_mut();
        // SAFETY: valid runtime; the strings live across the call; the out-pointer is ours.
        let status = unsafe {
            sys::w7c_js_eval(
                self.raw,
                source.as_ptr().cast(),
                source.len(),
                filename.as_ptr(),
                budget.as_millis().min(u128::from(u32::MAX)) as u32,
                &mut error,
            )
        };
        if status == 0 {
            return Ok(());
        }
        let message = if error.is_null() {
            "the program failed".to_owned()
        } else {
            // SAFETY: a NUL-terminated string malloc'd by the glue, freed right after copying.
            let s = unsafe { CStr::from_ptr(error) }.to_string_lossy().into_owned();
            unsafe { sys::w7c_js_free_string(error) };
            s
        };
        Err(message)
    }

    /// Runs `source`, then calls `function(...args)` (`args` a JSON array); its return value.
    pub fn run(&mut self, source: &str, function: &str, args: &Value, budget: Duration) -> Result<Value, String> {
        let function = CString::new(function).map_err(|_| "bad function name".to_owned())?;
        let args = CString::new(args.to_string()).map_err(|_| "bad arguments".to_owned())?;
        let mut result: *mut c_char = std::ptr::null_mut();
        let mut error: *mut c_char = std::ptr::null_mut();
        // SAFETY: valid runtime; the strings live across the call; out-pointers are ours.
        let status = unsafe {
            sys::w7c_js_run(
                self.raw,
                source.as_ptr().cast(),
                source.len(),
                function.as_ptr(),
                args.as_ptr(),
                budget.as_millis().min(u128::from(u32::MAX)) as u32,
                &mut result,
                &mut error,
            )
        };
        let take = |p: *mut c_char| -> Option<String> {
            if p.is_null() {
                return None;
            }
            // SAFETY: a NUL-terminated string malloc'd by the glue, freed right after copying.
            let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
            unsafe { sys::w7c_js_free_string(p) };
            Some(s)
        };
        let (result, error) = (take(result), take(error));
        if status == 0 {
            let text = result.unwrap_or_else(|| "null".into());
            serde_json::from_str(&text).map_err(|e| format!("the result isn't JSON: {e}"))
        } else {
            Err(error.unwrap_or_else(|| "the program failed".into()))
        }
    }

    /// Memory the runtime holds now.
    pub fn memory(&self) -> usize {
        // SAFETY: valid runtime.
        unsafe { sys::w7c_js_memory(self.raw) }
    }
}

impl Drop for Js {
    fn drop(&mut self) {
        // SAFETY: created by w7c_js_new, freed once.
        unsafe { sys::w7c_js_free(self.raw) };
    }
}

/// A string the glue frees with `free()`.
fn c_string(s: &str) -> *mut c_char {
    // SAFETY: plain allocation, filled and NUL-terminated below.
    let p = unsafe { sys::malloc((s.len() + 1) as _) }.cast::<u8>();
    if !p.is_null() {
        // SAFETY: `p` has room for the bytes and the NUL.
        unsafe {
            std::ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
            *p.add(s.len()) = 0;
        }
    }
    p.cast()
}

unsafe extern "C" fn trampoline(ctx: *mut c_void, name: *const c_char, args: *const c_char, error: *mut *mut c_char) -> *mut c_char {
    // SAFETY: `ctx` is the `Box<Host>` given to w7c_js_new, used by one thread at a time; the
    // strings are NUL-terminated and live for the call.
    let host = unsafe { &mut *ctx.cast::<Box<Host>>() };
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    let args = unsafe { CStr::from_ptr(args) }.to_string_lossy();
    let args: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
    match host(&name, &args) {
        Ok(value) => c_string(&value.to_string()),
        Err(message) => {
            // SAFETY: the glue passes a valid out-pointer.
            unsafe { *error = c_string(&message) };
            std::ptr::null_mut()
        }
    }
}
