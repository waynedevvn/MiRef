//! Windows glue for the warm activation handoff: named mutex/pipe primary election and the
//! bounded, acknowledged exchange. The wire format, queue and retry loop are shared with macOS in
//! [`crate::platform::activation`].
#![cfg(target_os = "windows")]
#![allow(dead_code)]

pub use crate::platform::activation::{
    PendingActivations, WarmActivation, handoff_enabled_from_process, take_pending, wake_receiver,
};


use std::path::Path;
use std::ptr;
use std::time::Instant;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SE_OBJECT_TYPE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SYNCHRONIZE, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, OpenMutexW, OpenProcessToken,
    WaitForSingleObject,
};

use crate::platform::activation::{
    HandoffAttempt, MAX_PAYLOAD_BYTES, PIPE_CLIENT_QOS, RetryOutcome, RetryPlan,
    decode, instance_names, pipe_owned_by_user,
    queue, retry_handoff,
};

/// How long the fast path waits for a running primary's pipe before trying the election. The
/// losing launch's bounded retry ([`RetryPlan`]) covers a primary that is still starting.
const INSTANCE_WAIT_MS: u32 = 500;

/// Deadline for the request read and for the acknowledgement write: a client that connects and
/// then stops sending or reading cannot park the only listener forever.
const READ_TIMEOUT_MS: u32 = 2_000;
const WRITE_TIMEOUT_MS: u32 = 1_000;

/// How long the listener waits for the client to read the acknowledgement and close its end
/// before it reuses the instance. Disconnecting with ack bytes still buffered would discard them,
/// and the secondary would mistake the unread acknowledgement for a failed handoff. A well-behaved
/// client closes within microseconds of reading the ack; this only bounds a broken one.
const ACK_DRAIN_TIMEOUT_MS: u32 = 500;

/// Why the caller starts as a normal process instead of handing off.
pub enum WarmStart {
    /// The running primary acknowledged the payload; exit without opening a window.
    Forwarded,
    /// This process owns the instance; listen on the pipe and drain `take_pending`.
    Primary(PrimaryGuard),
    /// Handoff is disabled (screenshot/check/gallery/dev flags) or Win32 refused the objects.
    Unavailable,
}

/// Keeps the instance mutex alive for the process lifetime. Closing it (or exiting) lets the
/// next launch take over; while held, every other launch forwards.
pub struct PrimaryGuard {
    mutex: HANDLE,
    listening: bool,
}

impl PrimaryGuard {
    /// Whether the pipe listener is established. `false` means `CreateNamedPipeW` failed (the
    /// name is squatted or resources ran out): the app still runs as the normal instance, but
    /// without warm handoff, so a later launch cannot be told apart from a second workspace.
    pub fn listening(&self) -> bool {
        self.listening
    }
}

impl Drop for PrimaryGuard {
    fn drop(&mut self) {
        if !self.mutex.is_null() {
            unsafe {
                CloseHandle(self.mutex);
            }
            self.mutex = ptr::null_mut();
        }
    }
}

/// Owns a Win32 handle for the lifetime of one connection or thread.
struct Handle(HANDLE);

// SAFETY: a Win32 handle is a plain kernel object index. The value is moved exactly once (into
// the listener thread that owns it, or into a guard on the thread that opened it) and no other
// thread touches it, so it can cross the thread boundary the way Windows expects.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    /// Owner-only DACL (`D:P(A;;GA;;;<SID>)`): protected, a single ACE for the current user.
    fn owner_only(user_sid: &str) -> Option<Self> {
        let sddl = format!("D:P(A;;GA;;;{user_sid})");
        let wide = wide(&sddl);
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let mut size = 0u32;
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                &mut size,
            )
        };
        (ok != 0 && !descriptor.is_null()).then_some(Self(descriptor))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                LocalFree(self.0 as HLOCAL);
            }
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// SID text (`S-1-5-21-…`) of a SID inside an allocated descriptor. The caller frees the
/// descriptor; the returned string owns its own bytes.
fn sid_to_text(sid: PSID) -> Option<String> {
    if sid.is_null() {
        return None;
    }
    let mut text: *mut u16 = ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 || text.is_null() {
        return None;
    }
    let mut length = 0usize;
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    let string = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
    let _ = unsafe { LocalFree(text as HLOCAL) };
    Some(string)
}

/// The current user's SID as text (`S-1-5-21-…`) from the process token.
fn user_sid() -> Option<String> {
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0
            || token.is_null()
        {
            return None;
        }
        let _token = Handle(token);

        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
        if needed < size_of::<TOKEN_USER>() as u32 {
            return None;
        }
        let mut buffer = vec![0u8; needed as usize];
        if GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), needed, &mut needed)
            == 0
        {
            return None;
        }
        // `TOKEN_USER` is a header whose `SID` points into the same buffer; copy it by value
        // (the buffer is byte-aligned) and keep the buffer alive while converting.
        let user = ptr::read_unaligned(buffer.as_ptr().cast::<TOKEN_USER>());
        sid_to_text(user.User.Sid)
    }
}

/// Owner SID of an open kernel object: the named pipe instance we created or connected to.
///
/// Pipe handles answer `GetSecurityInfo` as kernel objects; the file-object type is the fallback
/// Windows documents for pipe handles, so one of the two always answers before the check fails
/// closed.
fn handle_owner_sid(handle: HANDLE) -> Option<String> {
    owner_sid_of(handle, SE_KERNEL_OBJECT).or_else(|| owner_sid_of(handle, SE_FILE_OBJECT))
}

fn owner_sid_of(handle: HANDLE, object_type: SE_OBJECT_TYPE) -> Option<String> {
    let mut owner: PSID = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let status = unsafe {
        GetSecurityInfo(
            handle,
            object_type,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if descriptor.is_null() {
        return None;
    }
    // Copy the SID text out before freeing the descriptor: `owner` points into it.
    let owner = if status == 0 { sid_to_text(owner) } else { None };
    unsafe {
        LocalFree(descriptor as HLOCAL);
    }
    owner
}

fn create_instance_mutex(name: &str, descriptor: &SecurityDescriptor) -> Option<HANDLE> {
    let attributes = descriptor.attributes();
    let name = wide(name);
    let handle = unsafe { CreateMutexW(&attributes, 0, name.as_ptr()) };
    if handle.is_null() {
        return None;
    }
    // `ERROR_ALREADY_EXISTS` means another live process owns the instance.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(handle);
        }
        return None;
    }
    Some(handle)
}

/// Whether the instance mutex is still held by a live process.
fn instance_held(name: &str) -> bool {
    let name = wide(name);
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    unsafe {
        CloseHandle(handle);
    }
    true
}

/// Create the primary's listening instance.
///
/// `FILE_FLAG_FIRST_PIPE_INSTANCE` makes creation fail instead of joining a pipe another process
/// created under this name, and the owner check refuses an instance that is not ours even if the
/// kernel ever answered differently.
fn create_pipe(name: &str, user_sid: &str, descriptor: &SecurityDescriptor) -> Option<HANDLE> {
    let attributes = descriptor.attributes();
    let name = wide(name);
    let buffer = MAX_PAYLOAD_BYTES as u32 + 1;
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            buffer,
            buffer,
            0,
            &attributes,
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    if !pipe_owned_by_user(handle_owner_sid(handle).as_deref(), user_sid) {
        unsafe {
            CloseHandle(handle);
        }
        return None;
    }
    Some(handle)
}

fn event_handle() -> Option<HANDLE> {
    let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    (!event.is_null()).then_some(event)
}

/// Wait for one pending overlapped operation, cancelling it on timeout.
///
/// The cancellation is followed by a blocking `GetOverlappedResult` so no kernel thread still
/// references the caller's stack `OVERLAPPED` after this returns.
fn wait_overlapped(
    handle: HANDLE,
    event: HANDLE,
    overlapped: &mut OVERLAPPED,
    timeout_ms: u32,
) -> Option<u32> {
    let wait = unsafe { WaitForSingleObject(event, timeout_ms) };
    let mut transferred = 0u32;
    let completed = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 0) } != 0;
    if wait == WAIT_OBJECT_0 && completed {
        return Some(transferred);
    }
    unsafe {
        CancelIoEx(handle, overlapped);
        GetOverlappedResult(handle, overlapped, &mut transferred, 1);
    }
    None
}

/// Wait for the next client. Waiting for a client is the listener's job, so this wait is not
/// bounded (the handle is overlapped, so the wait is explicit); the exchange itself is what has
/// deadlines.
fn connect_overlapped(handle: HANDLE) -> bool {
    const INFINITE: u32 = 0xFFFF_FFFF;
    let Some(event) = event_handle() else { return false };
    let _event = Handle(event);
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event;
    if unsafe { ConnectNamedPipe(handle, &mut overlapped) } != 0 {
        return true;
    }
    match unsafe { GetLastError() } {
        // A client connected between the create and this call.
        ERROR_PIPE_CONNECTED => true,
        ERROR_IO_PENDING => {
            wait_overlapped(handle, event, &mut overlapped, INFINITE).is_some()
        }
        _ => false,
    }
}

/// Read one message, refusing anything larger than the cap instead of buffering it and giving up
/// after [`READ_TIMEOUT_MS`] instead of blocking the only listener.
fn read_message(handle: HANDLE) -> Option<Vec<WarmActivation>> {
    let mut buffer = vec![0u8; MAX_PAYLOAD_BYTES + 1];
    let readable = read_overlapped(handle, &mut buffer, READ_TIMEOUT_MS)?;
    if readable > MAX_PAYLOAD_BYTES {
        // A message-mode read whose message is larger than the 16 KiB + 1 buffer fails with
        // ERROR_MORE_DATA; the byte check refuses anything that still slips through.
        return None;
    }
    buffer.truncate(readable);
    decode(&buffer).ok()
}

fn read_overlapped(handle: HANDLE, buffer: &mut [u8], timeout_ms: u32) -> Option<usize> {
    let event = event_handle()?;
    let _event = Handle(event);
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event;
    let mut read = 0u32;
    let started = unsafe {
        ReadFile(
            handle,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut read,
            &mut overlapped,
        )
    };
    if started != 0 {
        return Some(read as usize);
    }
    if unsafe { GetLastError() } != ERROR_IO_PENDING {
        return None;
    }
    wait_overlapped(handle, event, &mut overlapped, timeout_ms).map(|n| n as usize)
}

fn write_overlapped(handle: HANDLE, bytes: &[u8], timeout_ms: u32) -> bool {
    let Some(event) = event_handle() else { return false };
    let _event = Handle(event);
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event;
    let mut written = 0u32;
    let started = unsafe {
        WriteFile(
            handle,
            bytes.as_ptr().cast(),
            bytes.len() as u32,
            &mut written,
            &mut overlapped,
        )
    };
    if started != 0 {
        return written as usize == bytes.len();
    }
    if unsafe { GetLastError() } != ERROR_IO_PENDING {
        return false;
    }
    wait_overlapped(handle, event, &mut overlapped, timeout_ms)
        .is_some_and(|n| n as usize == bytes.len())
}

/// Remaining budget of an exchange that started at `started`.
fn remaining_ms(started: Instant, deadline_ms: u32) -> Option<u32> {
    crate::platform::activation::exchange_budget(started.elapsed().as_millis() as u64, deadline_ms)
}

/// Send one payload and wait for the primary's acknowledgement.
///
/// `deadline_ms` bounds the **whole** exchange (wait for the instance, connect, write, read the
/// ack): a primary that connects and then stalls cannot keep the secondary waiting forever. The
/// owner of the connected pipe is verified before the first payload byte is written.
pub fn forward(pipe: &str, user_sid: &str, payload: &[u8], deadline_ms: u32) -> bool {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return false;
    }
    let started = Instant::now();
    let name = wide(pipe);
    let handle = unsafe {
        if WaitNamedPipeW(name.as_ptr(), deadline_ms) == 0 {
            return false;
        }
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            ptr::null(),
            OPEN_EXISTING,
            // The server may only identify this client: it can never impersonate us and act with
            // our token.
            FILE_FLAG_OVERLAPPED | PIPE_CLIENT_QOS,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return false;
    }
    let _pipe = Handle(handle);
    // Never write a path or an invitation link into a pipe another user owns: the DACL is ours
    // only on the instance we created, and a pipe name is first-come, first-served.
    if !pipe_owned_by_user(handle_owner_sid(handle).as_deref(), user_sid) {
        return false;
    }
    let Some(budget) = remaining_ms(started, deadline_ms) else { return false };
    if !write_overlapped(handle, payload, budget) {
        return false;
    }
    let Some(budget) = remaining_ms(started, deadline_ms) else { return false };
    let mut ack = [0u8; 8];
    let Some(read) = read_overlapped(handle, &mut ack, budget) else { return false };
    &ack[..read.min(ack.len())] == b"OK\n"
}

/// Primary listener: one message per connection, acked only after the bounded queue accepted it.
///
/// The first instance is created here, on the calling thread, so `WarmStart::Primary` states
/// readiness only once the pipe really exists; the owning [`Handle`] moves into the thread (and
/// closes the instance if the thread cannot be spawned).
fn start_listener(pipe: &str, user_sid: &str, descriptor: &SecurityDescriptor) -> bool {
    let Some(handle) = create_pipe(pipe, user_sid, descriptor) else { return false };
    let owned = Handle(handle);
    std::thread::Builder::new()
        .name("miref-activation".into())
        .spawn(move || serve(owned))
        .is_ok()
}

/// Serve connections until the pipe is gone.
///
/// One client at a time, one message each. A client that connects and then stops talking is cut
/// off by the read deadline, so the next launch is accepted instead of waiting for it.
fn serve(pipe: Handle) {
    let handle = pipe.0;
    loop {
        if !connect_overlapped(handle) {
            // The instance itself is unusable (handle closed, pipe broken): stop instead of
            // spinning.
            break;
        }
        let ack: &[u8] = match read_message(handle) {
            Some(items) if queue(&items) => b"OK\n",
            _ => b"ERR\n",
        };
        // No `FlushFileBuffers`: on a local message-mode pipe the acknowledgement is readable as
        // soon as it is written, while `FlushFileBuffers` returns only after the client has read
        // it — which a client that connected and stopped reading never does. Instead wait for
        // the client to close its end (it closes right after reading the ack), so the disconnect
        // below cannot discard an unread acknowledgement; the deadline bounds a client that
        // never closes.
        let _ = write_overlapped(handle, ack, WRITE_TIMEOUT_MS);
        let mut probe = [0u8; 1];
        let _ = read_overlapped(handle, &mut probe, ACK_DRAIN_TIMEOUT_MS);
        unsafe {
            DisconnectNamedPipe(handle);
        }
    }
}

/// Forward this launch's targets to a running primary, or become the primary.
///
/// The caller keeps [`WarmStart::Primary`]'s guard for its whole lifetime and exits on
/// [`WarmStart::Forwarded`] only after the primary acknowledged the handoff.
pub fn begin(items: &[WarmActivation], config_root: &Path) -> WarmStart {
    if !handoff_enabled_from_process() {
        return WarmStart::Unavailable;
    }
    let Some(sid) = user_sid() else { return WarmStart::Unavailable };
    let names = instance_names(&sid, config_root);
    let Some(descriptor) = SecurityDescriptor::owner_only(&sid) else {
        return WarmStart::Unavailable;
    };
    // An oversized or otherwise invalid batch is an explicit local failure, never a truncated
    // handoff: the caller can still open the targets itself. An empty batch is the activate
    // handoff a plain second launch sends, so it is encoded like any other message.
    let Ok(payload) = crate::platform::activation::encode(items) else { return WarmStart::Unavailable };

    // Fast path: a primary is already listening.
    if forward(&names.pipe, &sid, &payload, INSTANCE_WAIT_MS) {
        return WarmStart::Forwarded;
    }

    // Elect the primary *before* touching the pipe: exactly one live process can create the
    // instance mutex, so two Explorer launches racing at startup cannot both start a workspace.
    if let Some(mutex) = create_instance_mutex(&names.mutex, &descriptor) {
        // Establish the pipe before reporting readiness, so the losing launch's retry finds the
        // listener instead of waiting out its deadline in front of nothing.
        let listening = start_listener(&names.pipe, &sid, &descriptor);
        return WarmStart::Primary(PrimaryGuard { mutex, listening });
    }

    // Another launch owns the instance. It may still be creating its listener, so retry the
    // handoff until a bounded deadline instead of opening a second workspace (a second full
    // process on the same home) and dropping what this launch was started with.
    let plan = RetryPlan::default();
    let started = Instant::now();
    let outcome = retry_handoff(
        plan,
        || started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        || {
            if forward(&names.pipe, &sid, &payload, plan.attempt_ms.max(1)) {
                HandoffAttempt::Forwarded
            } else if instance_held(&names.mutex) {
                HandoffAttempt::NotReady
            } else {
                HandoffAttempt::PrimaryGone
            }
        },
        || instance_held(&names.mutex),
    );
    match outcome {
        RetryOutcome::Forwarded => WarmStart::Forwarded,
        // The instance is free again (the primary exited, or it never managed to listen): take it
        // over rather than dropping this launch's targets on the floor.
        RetryOutcome::PrimaryGone | RetryOutcome::Deadline => {
            match create_instance_mutex(&names.mutex, &descriptor) {
                Some(mutex) => {
                    let listening = start_listener(&names.pipe, &sid, &descriptor);
                    WarmStart::Primary(PrimaryGuard { mutex, listening })
                }
                None => WarmStart::Unavailable,
            }
        }
    }
}
