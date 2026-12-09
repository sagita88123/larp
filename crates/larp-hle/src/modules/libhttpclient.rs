//! Offline `libHttpClient.GDK.dll` fallback when the title's DLL is absent.
//!
//! All HTTP call handles and setters succeed in-memory while network execution
//! completes immediately offline with `ERROR_WINHTTP_CANNOT_CONNECT`, matching
//! [`super::net`] without trapping or stalling `XAsyncBlock` waiters.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Arc, Mutex};

use super::xasync::{self, AsyncBlock, E_INVALIDARG};
use super::xgameruntime::{HRESULT, S_OK, put};
use crate::{HleModule, hle_export};

/// `HRESULT_FROM_WIN32(ERROR_WINHTTP_CANNOT_CONNECT)`.
pub const E_HTTP_OFFLINE: HRESULT = 0x8007_2EFD_u32 as i32;
const ERROR_WINHTTP_CANNOT_CONNECT: u32 = 12029;

/// Returns `true` when `LARP_OFFLINE=1` overrides title `libHttpClient.GDK.dll`
/// to complete all HTTP calls immediately offline without exponential retry waits.
pub(crate) fn forced_offline() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_OFFLINE").is_ok_and(|v| v.trim() == "1"))
}
static CALL_IDENTITY: u8 = 0;
static CLEANUP_IDENTITY: u8 = 0;

struct CallState {
    method: Option<CString>,
    url: Option<CString>,
    headers: Vec<(CString, CString)>,
    body: Vec<u8>,
    retry_allowed: bool,
    retry_cache_id: u32,
    retry_delay_sec: u32,
    timeout_sec: u32,
    timeout_window_sec: u32,
    network_error: HRESULT,
    platform_error: u32,
}

impl Default for CallState {
    fn default() -> Self {
        Self {
            method: None,
            url: None,
            headers: Vec::new(),
            body: Vec::new(),
            retry_allowed: true,
            retry_cache_id: 0,
            retry_delay_sec: 2,
            timeout_sec: 30,
            timeout_window_sec: 0,
            network_error: S_OK,
            platform_error: 0,
        }
    }
}

/// Opaque handle behind `HCCallHandle` pointers.
pub struct CallHandle {
    state: Mutex<CallState>,
}

fn c_str(ptr: *const c_char) -> Option<CString> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: title callers pass NUL-terminated ASCII/UTF-8 strings.
    Some(unsafe { CStr::from_ptr(ptr) }.to_owned())
}

fn with_call<R>(
    call: *const CallHandle,
    f: impl FnOnce(&mut CallState) -> Result<R, HRESULT>,
) -> Result<R, HRESULT> {
    if call.is_null() {
        return Err(E_INVALIDARG);
    }
    // SAFETY: handle created by `HCHttpCallCreate` and retained by caller.
    let guard = unsafe { &*call }.state.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = guard;
    f(&mut state)
}

fn call_hr(call: *const CallHandle, f: impl FnOnce(&mut CallState) -> HRESULT) -> HRESULT {
    match with_call(call, |s| Ok(f(s))) {
        Ok(hr) => hr,
        Err(hr) => hr,
    }
}

fn empty_cstr() -> *const c_char {
    c"".as_ptr()
}

pub extern "system" fn HCInitialize(_args: *const c_void) -> HRESULT {
    tracing::info!("libHttpClient offline initialized");
    S_OK
}

pub extern "system" fn HCCleanupAsync(async_block: *mut AsyncBlock) -> HRESULT {
    if async_block.is_null() {
        return E_INVALIDARG;
    }
    xasync::finished(async_block, (&raw const CLEANUP_IDENTITY).cast(), S_OK)
}

pub extern "system" fn HCHttpCallCreate(call: *mut *const CallHandle) -> HRESULT {
    if call.is_null() {
        return E_INVALIDARG;
    }
    let handle = Arc::into_raw(Arc::new(CallHandle {
        state: Mutex::default(),
    }));
    put(call, handle)
}

pub extern "system" fn HCHttpCallDuplicateHandle(call: *const CallHandle) -> *const CallHandle {
    if call.is_null() {
        return std::ptr::null();
    }
    // SAFETY: `call` is an active `Arc::into_raw` handle until closed.
    unsafe { Arc::increment_strong_count(call) };
    call
}

pub extern "system" fn HCHttpCallCloseHandle(call: *const CallHandle) -> HRESULT {
    if call.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: balances `HCHttpCallCreate` or `HCHttpCallDuplicateHandle`.
    unsafe { Arc::decrement_strong_count(call) };
    S_OK
}

pub extern "system" fn HCHttpCallPerformAsync(
    call: *const CallHandle,
    async_block: *mut AsyncBlock,
) -> HRESULT {
    if async_block.is_null() {
        return E_INVALIDARG;
    }
    let hr = call_hr(call, |s| {
        s.network_error = E_HTTP_OFFLINE;
        s.platform_error = ERROR_WINHTTP_CANNOT_CONNECT;
        let url = s
            .url
            .as_ref()
            .and_then(|u| u.to_str().ok())
            .unwrap_or("<unset>");
        tracing::info!(%url, "HCHttpCallPerformAsync: offline");
        S_OK
    });
    if hr < 0 {
        return hr;
    }
    xasync::finished(async_block, (&raw const CALL_IDENTITY).cast(), S_OK)
}

pub extern "system" fn HCHttpCallSetTracing(_call: *const CallHandle, _enabled: bool) -> HRESULT {
    S_OK
}

pub extern "system" fn HCHttpCallRequestSetUrl(
    call: *const CallHandle,
    method: *const c_char,
    url: *const c_char,
) -> HRESULT {
    let (Some(method), Some(url)) = (c_str(method), c_str(url)) else {
        return E_INVALIDARG;
    };
    call_hr(call, |s| {
        s.method = Some(method);
        s.url = Some(url);
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestGetUrl(
    call: *const CallHandle,
    method: *mut *const c_char,
    url: *mut *const c_char,
) -> HRESULT {
    call_hr(call, |s| {
        if !method.is_null() {
            // SAFETY: caller output pointer for static/handle-lifetime CStr.
            unsafe {
                method.write(
                    s.method
                        .as_ref()
                        .map_or_else(empty_cstr, |m| m.as_ptr()),
                );
            }
        }
        if !url.is_null() {
            // SAFETY: as above.
            unsafe { url.write(s.url.as_ref().map_or_else(empty_cstr, |u| u.as_ptr())) };
        }
        S_OK
    })
}

pub extern "system" fn HCHttpCallGetRequestUrl(
    call: *const CallHandle,
    url: *mut *const c_char,
) -> HRESULT {
    if url.is_null() {
        return E_INVALIDARG;
    }
    HCHttpCallRequestGetUrl(call, std::ptr::null_mut(), url)
}

pub extern "system" fn HCHttpCallRequestSetHeader(
    call: *const CallHandle,
    name: *const c_char,
    value: *const c_char,
    _allow_tracing: bool,
) -> HRESULT {
    let (Some(name), Some(value)) = (c_str(name), c_str(value)) else {
        return E_INVALIDARG;
    };
    call_hr(call, |s| {
        if let Some(slot) = s
            .headers
            .iter_mut()
            .find(|(k, _)| k.as_bytes().eq_ignore_ascii_case(name.as_bytes()))
        {
            slot.1 = value;
        } else {
            s.headers.push((name, value));
        }
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestGetNumHeaders(
    call: *const CallHandle,
    num_headers: *mut u32,
) -> HRESULT {
    if num_headers.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |s| put(num_headers, s.headers.len() as u32))
}

pub extern "system" fn HCHttpCallRequestGetHeaderAtIndex(
    call: *const CallHandle,
    index: u32,
    name: *mut *const c_char,
    value: *mut *const c_char,
) -> HRESULT {
    call_hr(call, |s| {
        let Some((k, v)) = s.headers.get(index as usize) else {
            return E_INVALIDARG;
        };
        if !name.is_null() {
            // SAFETY: caller output pointer for header key string.
            unsafe { name.write(k.as_ptr()) };
        }
        if !value.is_null() {
            // SAFETY: caller output pointer for header value string.
            unsafe { value.write(v.as_ptr()) };
        }
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestSetRequestBodyBytes(
    call: *const CallHandle,
    body_bytes: *const u8,
    body_size: u32,
) -> HRESULT {
    if body_size > 0 && body_bytes.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: caller guarantees `body_bytes[..body_size]` is readable.
    let data = if body_size == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(body_bytes, body_size as usize) }
    };
    call_hr(call, |s| {
        s.body.clear();
        s.body.extend_from_slice(data);
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestSetRequestBodyString(
    call: *const CallHandle,
    body_string: *const c_char,
) -> HRESULT {
    let Some(body) = c_str(body_string) else {
        return E_INVALIDARG;
    };
    call_hr(call, |s| {
        s.body = body.into_bytes();
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestGetRequestBodyBytes(
    call: *const CallHandle,
    body_bytes: *mut *const u8,
    body_size: *mut u32,
) -> HRESULT {
    call_hr(call, |s| {
        if !body_bytes.is_null() {
            // SAFETY: caller output pointer for request body pointer.
            unsafe {
                body_bytes.write(if s.body.is_empty() {
                    std::ptr::null()
                } else {
                    s.body.as_ptr()
                });
            }
        }
        if !body_size.is_null() {
            // SAFETY: caller output pointer for body byte count.
            unsafe { body_size.write(s.body.len() as u32) };
        }
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestSetRetryAllowed(
    call: *const CallHandle,
    allowed: bool,
) -> HRESULT {
    call_hr(call, |s| {
        s.retry_allowed = allowed;
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestGetRetryAllowed(
    call: *const CallHandle,
    allowed: *mut bool,
) -> HRESULT {
    if allowed.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |s| put(allowed, s.retry_allowed))
}

pub extern "system" fn HCHttpCallRequestSetRetryCacheId(
    call: *const CallHandle,
    retry_after_cache_id: u32,
) -> HRESULT {
    call_hr(call, |s| {
        s.retry_cache_id = retry_after_cache_id;
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestGetRetryCacheId(
    call: *const CallHandle,
    retry_after_cache_id: *mut u32,
) -> HRESULT {
    if retry_after_cache_id.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |s| put(retry_after_cache_id, s.retry_cache_id))
}

pub extern "system" fn HCHttpCallRequestSetRetryDelay(
    call: *const CallHandle,
    retry_delay_in_seconds: u32,
) -> HRESULT {
    call_hr(call, |s| {
        s.retry_delay_sec = retry_delay_in_seconds;
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestGetRetryDelay(
    call: *const CallHandle,
    retry_delay_in_seconds: *mut u32,
) -> HRESULT {
    if retry_delay_in_seconds.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |s| put(retry_delay_in_seconds, s.retry_delay_sec))
}

pub extern "system" fn HCHttpCallRequestSetTimeout(
    call: *const CallHandle,
    timeout_in_seconds: u32,
) -> HRESULT {
    call_hr(call, |s| {
        s.timeout_sec = timeout_in_seconds;
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestGetTimeout(
    call: *const CallHandle,
    timeout_in_seconds: *mut u32,
) -> HRESULT {
    if timeout_in_seconds.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |s| put(timeout_in_seconds, s.timeout_sec))
}

pub extern "system" fn HCHttpCallRequestSetTimeoutWindow(
    call: *const CallHandle,
    timeout_window_in_seconds: u32,
) -> HRESULT {
    call_hr(call, |s| {
        s.timeout_window_sec = timeout_window_in_seconds;
        S_OK
    })
}

pub extern "system" fn HCHttpCallRequestGetTimeoutWindow(
    call: *const CallHandle,
    timeout_window_in_seconds: *mut u32,
) -> HRESULT {
    if timeout_window_in_seconds.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |s| put(timeout_window_in_seconds, s.timeout_window_sec))
}

pub extern "system" fn HCHttpCallResponseGetStatusCode(
    call: *const CallHandle,
    status_code: *mut u32,
) -> HRESULT {
    if status_code.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |_| put(status_code, 0))
}

pub extern "system" fn HCHttpCallResponseGetNetworkErrorCode(
    call: *const CallHandle,
    network_error_code: *mut HRESULT,
    platform_network_error_code: *mut u32,
) -> HRESULT {
    call_hr(call, |s| {
        if !network_error_code.is_null() {
            // SAFETY: caller output pointer for HRESULT error code.
            unsafe { network_error_code.write(s.network_error) };
        }
        if !platform_network_error_code.is_null() {
            // SAFETY: caller output pointer for platform Win32 error code.
            unsafe { platform_network_error_code.write(s.platform_error) };
        }
        S_OK
    })
}

pub extern "system" fn HCHttpCallResponseGetPlatformNetworkErrorMessage(
    call: *const CallHandle,
    platform_network_error_message: *mut *const c_char,
) -> HRESULT {
    if platform_network_error_message.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |_| {
        put(platform_network_error_message, c"offline".as_ptr())
    })
}

pub extern "system" fn HCHttpCallResponseGetHeader(
    call: *const CallHandle,
    header_name: *const c_char,
    header_value: *mut *const c_char,
) -> HRESULT {
    if header_name.is_null() || header_value.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |_| put(header_value, std::ptr::null()))
}

pub extern "system" fn HCHttpCallResponseGetNumHeaders(
    call: *const CallHandle,
    num_headers: *mut u32,
) -> HRESULT {
    if num_headers.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |_| put(num_headers, 0))
}

pub extern "system" fn HCHttpCallResponseGetHeaderAtIndex(
    call: *const CallHandle,
    _header_index: u32,
    header_name: *mut *const c_char,
    header_value: *mut *const c_char,
) -> HRESULT {
    if call.is_null() {
        return E_INVALIDARG;
    }
    if !header_name.is_null() {
        // SAFETY: caller output pointer.
        unsafe { header_name.write(std::ptr::null()) };
    }
    if !header_value.is_null() {
        // SAFETY: caller output pointer.
        unsafe { header_value.write(std::ptr::null()) };
    }
    E_INVALIDARG
}

pub extern "system" fn HCHttpCallResponseGetResponseBodyBytesSize(
    call: *const CallHandle,
    buffer_size: *mut usize,
) -> HRESULT {
    if buffer_size.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |_| put(buffer_size, 0))
}

pub extern "system" fn HCHttpCallResponseGetResponseBodyBytes(
    call: *const CallHandle,
    _buffer_size: usize,
    _buffer: *mut u8,
    buffer_used: *mut usize,
) -> HRESULT {
    call_hr(call, |_| {
        if !buffer_used.is_null() {
            // SAFETY: caller may pass null `buffer_used` (observed at title+0x5630380).
            unsafe { buffer_used.write(0) };
        }
        S_OK
    })
}

pub extern "system" fn HCHttpCallResponseGetResponseString(
    call: *const CallHandle,
    response_string: *mut *const c_char,
) -> HRESULT {
    if response_string.is_null() {
        return E_INVALIDARG;
    }
    call_hr(call, |_| put(response_string, empty_cstr()))
}

pub extern "system" fn HCSettingsGetTraceLevel(trace_level: *mut u32) -> HRESULT {
    if trace_level.is_null() {
        return E_INVALIDARG;
    }
    put(trace_level, 0)
}

pub extern "C" fn HCTraceImplMessage(
    _area: *const c_void,
    _level: u32,
    message: *const c_char,
) {
    if let Some(text) = c_str(message) {
        tracing::trace!(msg = %text.to_string_lossy(), "HCTraceImplMessage");
    }
}

pub extern "system" fn HCTraceSetEtwEnabled(_enabled: bool) {}

/// Fallback exports for `libHttpClient.GDK.dll`.
pub(crate) fn fallback_module() -> HleModule {
    HleModule {
        name: "libhttpclient",
        dlls: &["libhttpclient.gdk.dll"],
        exports: vec![
            hle_export!(HCInitialize),
            hle_export!(HCCleanupAsync),
            hle_export!(HCHttpCallCreate),
            hle_export!(HCHttpCallDuplicateHandle),
            hle_export!(HCHttpCallCloseHandle),
            hle_export!(HCHttpCallPerformAsync),
            hle_export!(HCHttpCallSetTracing),
            hle_export!(HCHttpCallRequestSetUrl),
            hle_export!(HCHttpCallRequestGetUrl),
            hle_export!(HCHttpCallGetRequestUrl),
            hle_export!(HCHttpCallRequestSetHeader),
            hle_export!(HCHttpCallRequestGetNumHeaders),
            hle_export!(HCHttpCallRequestGetHeaderAtIndex),
            hle_export!(HCHttpCallRequestSetRequestBodyBytes),
            hle_export!(HCHttpCallRequestSetRequestBodyString),
            hle_export!(HCHttpCallRequestGetRequestBodyBytes),
            hle_export!(HCHttpCallRequestSetRetryAllowed),
            hle_export!(HCHttpCallRequestGetRetryAllowed),
            hle_export!(HCHttpCallRequestSetRetryCacheId),
            hle_export!(HCHttpCallRequestGetRetryCacheId),
            hle_export!(HCHttpCallRequestSetRetryDelay),
            hle_export!(HCHttpCallRequestGetRetryDelay),
            hle_export!(HCHttpCallRequestSetTimeout),
            hle_export!(HCHttpCallRequestGetTimeout),
            hle_export!(HCHttpCallRequestSetTimeoutWindow),
            hle_export!(HCHttpCallRequestGetTimeoutWindow),
            hle_export!(HCHttpCallResponseGetStatusCode),
            hle_export!(HCHttpCallResponseGetNetworkErrorCode),
            hle_export!(HCHttpCallResponseGetPlatformNetworkErrorMessage),
            hle_export!(HCHttpCallResponseGetHeader),
            hle_export!(HCHttpCallResponseGetNumHeaders),
            hle_export!(HCHttpCallResponseGetHeaderAtIndex),
            hle_export!(HCHttpCallResponseGetResponseBodyBytesSize),
            hle_export!(HCHttpCallResponseGetResponseBodyBytes),
            hle_export!(HCHttpCallResponseGetResponseString),
            hle_export!(HCSettingsGetTraceLevel),
            hle_export!(HCTraceImplMessage),
            hle_export!(HCTraceSetEtwEnabled),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn async_block() -> AsyncBlock {
        AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        }
    }

    #[test]
    fn http_call_round_trips_offline_and_completes_async() {
        assert_eq!(HCInitialize(std::ptr::null()), S_OK);
        let mut call = std::ptr::null();
        assert_eq!(HCHttpCallCreate(&mut call), S_OK);
        assert!(!call.is_null());

        assert_eq!(
            HCHttpCallRequestSetUrl(call, c"POST".as_ptr(), c"https://example.invalid/api".as_ptr()),
            S_OK
        );
        assert_eq!(
            HCHttpCallRequestSetHeader(call, c"Content-Type".as_ptr(), c"application/json".as_ptr(), true),
            S_OK
        );
        assert_eq!(
            HCHttpCallRequestSetRequestBodyString(call, c"{}".as_ptr()),
            S_OK
        );
        let (mut m, mut u) = (std::ptr::null(), std::ptr::null());
        assert_eq!(HCHttpCallRequestGetUrl(call, &mut m, &mut u), S_OK);
        // SAFETY: strings live in `call` while handle is held.
        assert_eq!(unsafe { CStr::from_ptr(u) }.to_str().unwrap(), "https://example.invalid/api");
        let mut hdr_count = 0;
        assert_eq!(HCHttpCallRequestGetNumHeaders(call, &mut hdr_count), S_OK);
        assert_eq!(hdr_count, 1);

        let dup = HCHttpCallDuplicateHandle(call);
        assert_eq!(dup, call);
        assert_eq!(HCHttpCallCloseHandle(call), S_OK);

        let mut block = async_block();
        assert_eq!(HCHttpCallPerformAsync(dup, &mut block), S_OK);
        assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);

        let (mut net_hr, mut plat_err) = (0, 0);
        assert_eq!(
            HCHttpCallResponseGetNetworkErrorCode(dup, &mut net_hr, &mut plat_err),
            S_OK
        );
        assert_eq!(net_hr, E_HTTP_OFFLINE);
        assert_eq!(plat_err, ERROR_WINHTTP_CANNOT_CONNECT);

        let mut size = 99usize;
        assert_eq!(HCHttpCallResponseGetResponseBodyBytesSize(dup, &mut size), S_OK);
        assert_eq!(size, 0);
        assert_eq!(
            HCHttpCallResponseGetResponseBodyBytes(dup, 0, std::ptr::null_mut(), std::ptr::null_mut()),
            S_OK
        );
        assert_eq!(HCHttpCallCloseHandle(dup), S_OK);

        let mut cleanup = async_block();
        assert_eq!(HCCleanupAsync(&mut cleanup), S_OK);
        assert_eq!(xasync::XAsyncGetStatus(&mut cleanup, true), S_OK);
    }
}
