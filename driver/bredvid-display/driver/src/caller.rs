//! Bredvid: which Windows user sent a control request.
//!
//! The control device admits every interactive user (the INF's `Security`), because Bredvid's
//! host runs unelevated as whoever is logged in. So the driver asks the request itself who
//! sent it: `WdfRequestImpersonate` puts the client's token on this thread for the length of
//! [`open_token`], which only opens that token; its user SID is read once impersonation has
//! ended. A caller can't claim to be someone else, because nothing comes from the request's
//! bytes. The INF's `UmdfImpersonationLevel` allows impersonation, and the host's
//! `CreateFile` (no `SECURITY_SQOS_PRESENT`) grants it.
//!
//! See Microsoft's "Handling Client Impersonation in UMDF Drivers" and `WdfRequestImpersonate`.

use wdk_sys::{_SECURITY_IMPERSONATION_LEVEL, NTSTATUS, PVOID, WDFREQUEST};
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
use windows::core::PWSTR;

use crate::wdf::Request;
use crate::worker::OwnedHandle;

/// The string SID (`S-1-5-21-...`) of the user `request` came from. `Err` carries the status
/// to log; the caller refuses the request then (fail closed), since there is no user to scope
/// it to.
///
/// Impersonation level only, the level Bredvid's host grants: the token then opens as the
/// client, whose own token's DACL admits it. A client that grants less is refused.
/// Identification level isn't tried: its token would have to be opened as WUDFHost's own
/// LocalService account (`OpenAsSelf`), which a user token's default DACL doesn't list.
pub fn user_sid(request: &Request) -> Result<String, NTSTATUS> {
    let mut token: Option<OwnedHandle> = None;
    // SAFETY: `open_token` takes the context as `*mut Option<OwnedHandle>`, and `token` stays
    // alive and unborrowed until the synchronous call has returned.
    let st = unsafe {
        request.impersonate(
            _SECURITY_IMPERSONATION_LEVEL::SecurityImpersonation,
            Some(open_token),
            (&raw mut token).cast::<core::ffi::c_void>(),
        )
    };
    if st < 0 {
        return Err(st);
    }
    token
        .as_ref()
        .and_then(token_user_sid)
        .ok_or(crate::STATUS_ACCESS_DENIED)
}

/// `EvtRequestImpersonate`: open the impersonated thread's token for `TOKEN_QUERY`, as the
/// client (`OpenAsSelf = false`), and put it in the context's slot, nothing else. The
/// framework allows no framework call here.
unsafe extern "C" fn open_token(_request: WDFREQUEST, context: PVOID) {
    // SAFETY: `user_sid` passes a pointer to its live `Option<OwnedHandle>`, which nothing
    // else touches until `WdfRequestImpersonate` (and so this call) has returned.
    let slot = unsafe { &mut *context.cast::<Option<OwnedHandle>>() };
    let mut token = HANDLE::default();
    // SAFETY: the current-thread pseudo-handle needs no closing; `token` is a live
    // out-parameter.
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, false, &mut token) }.is_ok() {
        // SAFETY: the token handle just opened, which nothing else closes.
        *slot = Some(unsafe { OwnedHandle::from_raw(token) });
    }
}

/// The token's user as a string SID. No impersonation is needed for this: the handle
/// already carries `TOKEN_QUERY`.
fn token_user_sid(token: &OwnedHandle) -> Option<String> {
    let mut len = 0u32;
    // SAFETY: a size query (no buffer) into the live local `len`; it fails with
    // ERROR_INSUFFICIENT_BUFFER by design, so only `len` is used.
    let _ = unsafe { GetTokenInformation(token.as_raw(), TokenUser, None, 0, &mut len) };
    if (len as usize) < core::mem::size_of::<TOKEN_USER>() {
        return None;
    }
    // In u64 words: a TOKEN_USER starts with a pointer, so the buffer must be 8-byte aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` is live and at least `len` bytes long; `len` is a live local.
    unsafe {
        GetTokenInformation(
            token.as_raw(),
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
    }
    .ok()?;
    // SAFETY: the call filled `buf` with a TOKEN_USER (8-byte aligned, as `buf` is) whose SID
    // points into `buf`, which outlives `user`.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    let mut text = PWSTR::null();
    // SAFETY: `user.User.Sid` is the valid SID inside `buf`; `text` receives a LocalAlloc'd
    // string, freed below.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) }.ok()?;
    // SAFETY: `text` is the NUL-terminated string just allocated.
    let sid = unsafe { text.to_string() }.ok();
    // SAFETY: the string ConvertSidToStringSidW allocated, freed once.
    unsafe {
        let _ = LocalFree(HLOCAL(text.0.cast()));
    }
    sid
}
