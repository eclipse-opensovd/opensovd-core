// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! C ABI for registering read-only data resources with OpenSOVD Core.
//!
//! A Rust host creates a [`Registry`] and lends it to C or C++ components,
//! which register readers through `include/opensovd.h`. The host then moves
//! each entity's readers into a data provider. README.md has the contract.

#![expect(unsafe_code, reason = "this crate is the C ABI boundary")]

use std::ffi::{c_char, c_void};
use std::marker::{PhantomData, PhantomPinned};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use opensovd_core::DataError;
use opensovd_models::data::DataCategory;
use opensovd_providers::data::{DataProviderBuilder, ReadableDataResource};
use serde_json::Value;
use tokio::sync::oneshot;

/// Version of this ABI. Incremented on every incompatible change.
pub const OPENSOVD_ABI_VERSION: u32 = 1;

/// Result of a call into the library.
pub type OpensovdStatus = u8;
pub const OPENSOVD_OK: OpensovdStatus = 0;
pub const OPENSOVD_INVALID_ARGUMENT: OpensovdStatus = 1;
pub const OPENSOVD_ALREADY_REGISTERED: OpensovdStatus = 2;

/// Outcome of a read, reported by the component.
pub type OpensovdReadStatus = u8;
pub const OPENSOVD_READ_OK: OpensovdReadStatus = 0;
/// Domain error with a code, for example a UDS negative response code.
pub const OPENSOVD_READ_ERROR: OpensovdReadStatus = 1;
pub const OPENSOVD_READ_CANCELLED: OpensovdReadStatus = 2;
pub const OPENSOVD_READ_FAILED: OpensovdReadStatus = 3;
pub const OPENSOVD_READ_BUSY: OpensovdReadStatus = 4;
/// The requested data was not found.
pub const OPENSOVD_READ_NOT_FOUND: OpensovdReadStatus = 5;

/// UTF-8 text, not necessarily NUL-terminated. `data` may be NULL if `len` is 0.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OpensovdStr {
    pub data: *const c_char,
    pub len: usize,
}

/// Starts a read. Must return promptly; complete `request` exactly once,
/// on any thread, with `opensovd_read_complete`, also from within this call.
pub type OpensovdReadStart =
    Option<unsafe extern "C" fn(context: *mut c_void, request: *mut ReadRequest)>;

/// Core no longer needs the result of `request`, e.g. after a timeout. The
/// request stays valid and must still be completed. May arrive after completion.
pub type OpensovdReadCancel =
    Option<unsafe extern "C" fn(context: *mut c_void, request: *mut ReadRequest)>;

/// Called once when Core drops the reader, after its last read completed.
pub type OpensovdRelease = Option<unsafe extern "C" fn(context: *mut c_void)>;

/// Registration of one read-only data resource. Core copies all fields.
#[repr(C)]
pub struct OpensovdDataReader {
    /// `sizeof(opensovd_data_reader)` of the caller, for later extension.
    pub struct_size: usize,
    pub entity: OpensovdStr,
    pub id: OpensovdStr,
    pub name: OpensovdStr,
    /// For example `identData` or `currentData`.
    pub category: OpensovdStr,
    /// JSON schema of the value; empty for none.
    pub schema: OpensovdStr,
    /// Reads in flight at most; further reads fail as busy without a call to `start`.
    pub max_pending: u32,
    /// Cancels a read after this many milliseconds; 0 waits forever.
    pub timeout_ms: u32,
    pub context: *mut c_void,
    /// Required.
    pub start: OpensovdReadStart,
    /// Optional.
    pub cancel: OpensovdReadCancel,
    /// Optional.
    pub release: OpensovdRelease,
}

/// The registry as C sees it: opaque, only lent by the host. See [`Registry::as_ffi`].
/// cbindgen:no-export
#[repr(C)]
pub struct OpensovdRegistry {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Readers registered by components, kept until the host moves them into providers.
#[derive(Default)]
pub struct Registry {
    entries: Vec<Entry>,
}

struct Entry {
    entity: String,
    id: String,
    name: String,
    category: DataCategory,
    schema: Option<Value>,
    reader: Arc<Reader>,
}

struct Reader {
    context: *mut c_void,
    start: unsafe extern "C" fn(*mut c_void, *mut ReadRequest),
    cancel: OpensovdReadCancel,
    release: OpensovdRelease,
    max_pending: u32,
    timeout: Option<Duration>,
    pending: AtomicU32,
}

// SAFETY: the contract requires the context and callbacks to be usable from any thread.
unsafe impl Send for Reader {}
unsafe impl Sync for Reader {}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(release) = self.release {
            // SAFETY: called once, after the last request holding this reader was dropped.
            unsafe { release(self.context) };
        }
    }
}

/// One read in flight, owned by the component from `start` until it completes it.
// C holds one reference from `start` until completion; the waiting future holds
// another, so `cancel` always sees a live request.
pub struct ReadRequest {
    reader: Arc<Reader>,
    reply: Mutex<Option<oneshot::Sender<Result<Value, DataError>>>>,
}

impl Drop for ReadRequest {
    fn drop(&mut self) {
        self.reader.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ReadRequest {
    fn take_reply(&self) -> Option<oneshot::Sender<Result<Value, DataError>>> {
        self.reply
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

struct CancelOnDrop(Arc<ReadRequest>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let open = self
            .0
            .reply
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        if let (true, Some(cancel)) = (open, self.0.reader.cancel) {
            // SAFETY: this guard keeps the request alive during the call.
            unsafe { cancel(self.0.reader.context, Arc::as_ptr(&self.0).cast_mut()) };
        }
    }
}

struct Resource(Arc<Reader>);

#[async_trait]
impl ReadableDataResource for Resource {
    type Value = Value;

    async fn read(&self) -> Result<Value, DataError> {
        let reader = &self.0;
        reader
            .pending
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(1).filter(|m| *m <= reader.max_pending)
            })
            .map_err(|_| internal("reader busy"))?;
        let (sender, receiver) = oneshot::channel();
        let request = Arc::new(ReadRequest {
            reader: Arc::clone(reader),
            reply: Mutex::new(Some(sender)),
        });
        let guard = CancelOnDrop(Arc::clone(&request));
        // SAFETY: the reader was registered with a valid start callback; the
        // reference passed here is reclaimed by opensovd_read_complete.
        unsafe { (reader.start)(reader.context, Arc::into_raw(request).cast_mut()) };
        let reply = match reader.timeout {
            Some(timeout) => tokio::time::timeout(timeout, receiver)
                .await
                .map_err(|_| internal("read timed out"))?,
            None => receiver.await,
        };
        drop(guard);
        reply.unwrap_or_else(|_| Err(internal("read failed")))
    }
}

// Core's DataError has no variants for busy, timeout or domain errors yet
// (opensovd-core#288), so these failures are Internal and keep their cause in the message.
fn internal(message: impl Into<String>) -> DataError {
    DataError::Internal(message.into())
}

/// # Safety
/// Unless `text.len` is 0, `text.data` must be NULL or point to `text.len` readable bytes.
unsafe fn text(text: OpensovdStr) -> Option<String> {
    if text.len == 0 {
        return Some(String::new());
    }
    if text.data.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    let bytes = unsafe { std::slice::from_raw_parts(text.data.cast::<u8>(), text.len) };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

impl Registry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Lends the registry to C, for example to a component's registration function.
    #[must_use]
    pub fn as_ffi(&mut self) -> *mut OpensovdRegistry {
        std::ptr::from_mut(self).cast()
    }

    /// Entities with registered readers, in registration order.
    #[must_use]
    pub fn entities(&self) -> Vec<String> {
        let mut entities: Vec<String> = Vec::new();
        for entry in &self.entries {
            if !entities.contains(&entry.entity) {
                entities.push(entry.entity.clone());
            }
        }
        entities
    }

    /// Moves the readers of `entity` into `builder` as read-only data resources.
    #[must_use]
    pub fn drain_into(
        &mut self,
        entity: &str,
        mut builder: DataProviderBuilder,
    ) -> DataProviderBuilder {
        let (drained, kept) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition::<Vec<_>, _>(|entry| entry.entity == entity);
        self.entries = kept;
        for entry in drained {
            builder = builder.read_data(
                entry.id,
                entry.name,
                &entry.category,
                Resource(entry.reader),
            );
            if let Some(schema) = entry.schema {
                builder = builder.schema(schema);
            }
        }
        builder
    }

    /// # Safety
    /// The string fields of `reader` must satisfy the contract of [`text`].
    unsafe fn register(&mut self, reader: &OpensovdDataReader) -> OpensovdStatus {
        let Some(start) = reader.start else {
            return OPENSOVD_INVALID_ARGUMENT;
        };
        if reader.struct_size < size_of::<OpensovdDataReader>() || reader.max_pending == 0 {
            return OPENSOVD_INVALID_ARGUMENT;
        }
        let fields = [
            reader.entity,
            reader.id,
            reader.name,
            reader.category,
            reader.schema,
        ];
        // SAFETY: guaranteed by the caller.
        let [
            Some(entity),
            Some(id),
            Some(name),
            Some(category),
            Some(schema),
        ] = fields.map(|field| unsafe { text(field) })
        else {
            return OPENSOVD_INVALID_ARGUMENT;
        };
        if [&entity, &id, &name, &category]
            .iter()
            .any(|s| s.is_empty())
        {
            return OPENSOVD_INVALID_ARGUMENT;
        }
        let schema = match schema.as_str() {
            "" => None,
            json => match serde_json::from_str(json) {
                Ok(schema) => Some(schema),
                Err(_) => return OPENSOVD_INVALID_ARGUMENT,
            },
        };
        if self
            .entries
            .iter()
            .any(|e| e.entity == entity && e.id == id)
        {
            return OPENSOVD_ALREADY_REGISTERED;
        }
        self.entries.push(Entry {
            entity,
            id,
            name,
            category: DataCategory::from(category),
            schema,
            reader: Arc::new(Reader {
                context: reader.context,
                start,
                cancel: reader.cancel,
                release: reader.release,
                max_pending: reader.max_pending,
                timeout: (reader.timeout_ms > 0)
                    .then(|| Duration::from_millis(u64::from(reader.timeout_ms))),
                pending: AtomicU32::new(0),
            }),
        });
        OPENSOVD_OK
    }
}

/// Returns `OPENSOVD_ABI_VERSION` of the linked library.
#[unsafe(no_mangle)]
pub extern "C" fn opensovd_abi_version() -> u32 {
    OPENSOVD_ABI_VERSION
}

/// Registers a reader. On success the registry owns `reader->context` and
/// calls `release` once it is no longer needed; on failure the caller keeps it.
///
/// # Safety
/// `registry` must be a live registry lent by the host and not used concurrently.
/// `reader` must point to a valid struct whose strings meet `opensovd_str`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn opensovd_data_register(
    registry: *mut OpensovdRegistry,
    reader: *const OpensovdDataReader,
) -> OpensovdStatus {
    // SAFETY: guaranteed by the caller.
    match unsafe { (registry.cast::<Registry>().as_mut(), reader.as_ref()) } {
        (Some(registry), Some(reader)) => unsafe { registry.register(reader) },
        _ => OPENSOVD_INVALID_ARGUMENT,
    }
}

/// Completes a read and releases `request`. For `OPENSOVD_READ_OK`, `data` is
/// the JSON value, copied before this returns. `code` is only used with
/// `OPENSOVD_READ_ERROR`. An invalid status or payload fails the read.
///
/// # Safety
/// `request` must come from `start` and not have been completed before.
/// `data` must point to `len` readable bytes unless `len` is 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn opensovd_read_complete(
    request: *mut ReadRequest,
    status: OpensovdReadStatus,
    code: u32,
    data: *const u8,
    len: usize,
) -> OpensovdStatus {
    if request.is_null() {
        return OPENSOVD_INVALID_ARGUMENT;
    }
    // SAFETY: start handed out this reference with Arc::into_raw; it is taken back once.
    let request = unsafe { Arc::from_raw(request.cast_const()) };
    let (reply, result) = match status {
        OPENSOVD_READ_OK if len > 0 && data.is_null() => {
            (Err(internal("read failed")), OPENSOVD_INVALID_ARGUMENT)
        }
        OPENSOVD_READ_OK => {
            // SAFETY: guaranteed by the caller; an empty slice needs no valid pointer.
            let bytes = unsafe { (len > 0).then(|| std::slice::from_raw_parts(data, len)) };
            let value = serde_json::from_slice(bytes.unwrap_or_default())
                .map_err(|e| internal(format!("reader returned invalid JSON: {e}")));
            (value, OPENSOVD_OK)
        }
        OPENSOVD_READ_ERROR => (
            Err(internal(format!("reader error 0x{code:02X}"))),
            OPENSOVD_OK,
        ),
        OPENSOVD_READ_CANCELLED => (Err(internal("read cancelled")), OPENSOVD_OK),
        OPENSOVD_READ_FAILED => (Err(internal("read failed")), OPENSOVD_OK),
        OPENSOVD_READ_BUSY => (Err(internal("reader busy")), OPENSOVD_OK),
        OPENSOVD_READ_NOT_FOUND => (Err(DataError::NotFound("reader data".into())), OPENSOVD_OK),
        _ => (Err(internal("read failed")), OPENSOVD_INVALID_ARGUMENT),
    };
    if let Some(sender) = request.take_reply() {
        // The waiting read may be gone after a timeout; then nobody needs the reply.
        drop(sender.send(reply));
    }
    result
}
