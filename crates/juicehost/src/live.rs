use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use dashmap::DashMap;
use tokio::sync::Notify;

const STALE_AFTER: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Default)]
pub struct LiveUploads {
    uploads: Arc<DashMap<String, Arc<LiveUpload>>>,
    parts: Arc<DashMap<String, String>>,
}

/// Per-target (single) or per-part byte counters. The streaming hot path only
/// touches these atomics; the topology below is read when a snapshot is built.
#[derive(Default)]
struct Progress {
    written: AtomicU64,
    ready: AtomicBool,
}

impl Progress {
    fn add(&self, bytes: u64) {
        self.written.fetch_add(bytes, Ordering::Relaxed);
    }

    fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    fn ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }
}

struct LiveUpload {
    target_id: String,
    filename: String,
    mime: String,
    total_size: u64,
    state: Mutex<LiveState>,
    changed: Notify,
    /// `touched` is milliseconds since `start`; an atomic keeps the per-chunk
    /// progress path off the mutex.
    start: Instant,
    touched: AtomicU64,
    single: Progress,
    parts_progress: DashMap<String, Arc<Progress>>,
}

enum LiveState {
    Single,
    Parts(BTreeMap<u64, LivePart>),
}

struct LivePart {
    id: String,
    offset: u64,
    length: u64,
    progress: Arc<Progress>,
}

impl LivePart {
    fn written(&self) -> u64 {
        if self.progress.ready() {
            self.length
        } else {
            self.progress.written().min(self.length)
        }
    }

    fn ready(&self) -> bool {
        self.progress.ready()
    }
}

/// Progress for one target; `uploaded` counts written bytes, `available` is the
/// contiguous servable prefix.
#[derive(Debug, Clone)]
pub struct LiveSnapshot {
    pub target_id: String,
    pub filename: String,
    pub mime: String,
    pub total_size: u64,
    pub uploaded: u64,
    pub available: u64,
    pub complete: bool,
}

#[derive(Debug, Clone)]
pub struct LivePartSnapshot {
    pub target_id: String,
    pub part_id: String,
    pub offset: u64,
    pub length: u64,
    pub written: u64,
    pub ready: bool,
    pub total_size: u64,
    pub complete: bool,
}

/// Readable window at an absolute file offset. `end` is exclusive.
#[derive(Debug, Clone)]
pub struct LiveSource {
    pub upload_id: String,
    pub base_offset: u64,
    pub end: u64,
    pub ready: bool,
}

#[derive(Debug, Clone)]
pub struct LiveProgress {
    pub total_size: u64,
    pub uploaded: u64,
    pub available: u64,
    pub complete: bool,
    pub filename: String,
    pub mime: String,
}

#[derive(Clone)]
pub struct LiveWriter {
    live: LiveUploads,
    upload_id: String,
}

impl LiveWriter {
    /// Adds to the written count; the registry clamps it to the part length or
    /// total size.
    pub fn add(&self, bytes: usize) {
        if bytes > 0 {
            self.live.add_written(&self.upload_id, bytes as u64);
        }
    }
}

impl LiveUpload {
    fn new(
        target_id: String,
        filename: String,
        mime: String,
        total_size: u64,
        state: LiveState,
    ) -> Self {
        Self {
            target_id,
            filename,
            mime,
            total_size,
            state: Mutex::new(state),
            changed: Notify::new(),
            start: Instant::now(),
            touched: AtomicU64::new(0),
            single: Progress::default(),
            parts_progress: DashMap::new(),
        }
    }

    fn touch(&self) {
        self.touched
            .store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn is_stale(&self) -> bool {
        let idle_ms = self
            .start
            .elapsed()
            .as_millis()
            .saturating_sub(u128::from(self.touched.load(Ordering::Relaxed)));
        idle_ms >= STALE_AFTER.as_millis()
    }

    fn notify(&self) {
        self.touch();
        self.changed.notify_waiters();
    }

    fn single_progress(&self) -> (u64, bool) {
        let written = self.single.written();
        let ready = self.single.ready();
        let uploaded = if ready {
            self.total_size.max(written)
        } else if self.total_size > 0 {
            written.min(self.total_size)
        } else {
            written
        };
        (uploaded, ready)
    }
}

impl LiveUploads {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a single-body upload, or upgrades a zero-size placeholder
    /// keeping bytes already counted.
    pub fn ensure_single(&self, id: &str, filename: &str, mime: &str, total_size: u64) {
        // a part id shares the target namespace, so it must not be registered as a
        // target
        if self.parts.contains_key(id) {
            return;
        }
        match self.uploads.get(id) {
            Some(entry) => {
                let upload = Arc::clone(entry.value());
                drop(entry);
                if upload.total_size == 0 && total_size > 0 {
                    let written = upload.single.written();
                    let new = LiveUpload::new(
                        id.to_string(),
                        filename.to_string(),
                        mime.to_string(),
                        total_size,
                        LiveState::Single,
                    );
                    new.single.written.store(written, Ordering::Relaxed);
                    self.uploads.insert(id.to_string(), Arc::new(new));
                } else {
                    upload.touch();
                }
            }
            None => {
                self.uploads.insert(
                    id.to_string(),
                    Arc::new(LiveUpload::new(
                        id.to_string(),
                        filename.to_string(),
                        mime.to_string(),
                        total_size,
                        LiveState::Single,
                    )),
                );
            }
        }
    }

    /// Registers or updates part offsets and lengths, preserving progress for
    /// parts at the same offset.
    pub fn register_parts(
        &self,
        target_id: &str,
        filename: &str,
        mime: &str,
        total_size: u64,
        parts: &[(String, u64, u64)],
    ) {
        if total_size == 0 || parts.is_empty() {
            return;
        }
        let entry = self
            .uploads
            .entry(target_id.to_string())
            .or_insert_with(|| {
                Arc::new(LiveUpload::new(
                    target_id.to_string(),
                    filename.to_string(),
                    mime.to_string(),
                    total_size,
                    LiveState::Parts(BTreeMap::new()),
                ))
            })
            .clone();
        {
            let mut state = entry
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !matches!(*state, LiveState::Parts(_)) {
                *state = LiveState::Parts(BTreeMap::new());
            }
            if let LiveState::Parts(ref mut map) = *state {
                for (id, offset, length) in parts {
                    let progress = entry.parts_progress.entry(id.clone()).or_default().clone();
                    let part = map.entry(*offset).or_insert_with(|| LivePart {
                        id: id.clone(),
                        offset: *offset,
                        length: *length,
                        progress: Arc::clone(&progress),
                    });
                    if part.id == *id {
                        part.length = part.length.max(*length);
                        part.progress = progress;
                    }
                }
            }
        }
        for (id, _, _) in parts {
            self.parts.insert(id.clone(), target_id.to_string());
        }
        entry.notify();
    }

    #[must_use]
    pub fn is_part(&self, id: &str) -> bool {
        self.parts.contains_key(id)
    }

    /// True while `id` belongs to a live upload that has not gone stale.
    /// A stale target is evicted here so cleanup never keeps a dead upload.
    #[must_use]
    pub fn is_active(&self, id: &str) -> bool {
        if let Some(target) = self.parts.get(id).map(|entry| entry.value().clone()) {
            return self.snapshot(&target).is_some();
        }
        self.snapshot(id).is_some()
    }

    #[must_use]
    pub fn track(&self, id: &str) -> Option<LiveWriter> {
        let known = self.parts.contains_key(id) || self.uploads.contains_key(id);
        known.then(|| LiveWriter {
            live: self.clone(),
            upload_id: id.to_string(),
        })
    }

    /// Adds written bytes for a target or part, saturating at the expected
    /// length when a snapshot is built.
    pub fn add_written(&self, id: &str, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if let Some(target) = self.parts.get(id).map(|v| v.value().clone()) {
            if let Some(upload) = self.uploads.get(&target) {
                let upload = upload.value();
                if let Some(progress) = upload.parts_progress.get(id) {
                    progress.add(bytes);
                }
                upload.notify();
            }
            return;
        }
        if let Some(entry) = self.uploads.get(id) {
            let upload = entry.value();
            upload.single.add(bytes);
            upload.notify();
        }
    }

    pub fn mark_ready(&self, id: &str) {
        if let Some(target) = self.parts.get(id).map(|v| v.value().clone()) {
            if let Some(upload) = self.uploads.get(&target) {
                let upload = upload.value();
                if let Some(progress) = upload.parts_progress.get(id) {
                    progress.ready.store(true, Ordering::Relaxed);
                }
                upload.notify();
            }
            return;
        }
        if let Some(entry) = self.uploads.get(id) {
            let upload = entry.value();
            upload.single.ready.store(true, Ordering::Relaxed);
            upload.notify();
        }
    }

    pub fn snapshot(&self, id: &str) -> Option<LiveSnapshot> {
        let entry = self.uploads.get(id)?;
        let upload = entry.value();
        if upload.is_stale() {
            drop(entry);
            self.remove_target(id);
            return None;
        }
        let state = upload
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (uploaded, available, complete) = match &*state {
            LiveState::Single => {
                let (uploaded, ready) = upload.single_progress();
                (uploaded, uploaded, ready)
            }
            LiveState::Parts(map) => {
                let uploaded = map
                    .values()
                    .map(LivePart::written)
                    .sum::<u64>()
                    .min(upload.total_size);
                let mut cursor = 0u64;
                for part in map.values() {
                    let written = part.written();
                    if part.offset > cursor || written == 0 {
                        break;
                    }
                    let end = part.offset.saturating_add(written).min(upload.total_size);
                    if end > cursor {
                        cursor = end;
                    }
                    if part.offset.saturating_add(part.length) > cursor {
                        break;
                    }
                }
                let complete = !map.is_empty()
                    && map.values().all(LivePart::ready)
                    && map.values().map(|p| p.length).sum::<u64>() >= upload.total_size;
                (uploaded, cursor, complete)
            }
        };
        Some(LiveSnapshot {
            target_id: upload.target_id.clone(),
            filename: upload.filename.clone(),
            mime: upload.mime.clone(),
            total_size: upload.total_size,
            uploaded,
            available,
            complete,
        })
    }

    #[must_use]
    pub fn progress(&self, id: &str) -> Option<LiveProgress> {
        self.snapshot(id).map(|snapshot| LiveProgress {
            total_size: snapshot.total_size,
            uploaded: snapshot.uploaded,
            available: snapshot.available,
            complete: snapshot.complete,
            filename: snapshot.filename,
            mime: snapshot.mime,
        })
    }

    #[must_use]
    pub fn part_snapshot(&self, id: &str) -> Option<LivePartSnapshot> {
        let target_id = self.parts.get(id)?.value().clone();
        let upload = self.uploads.get(&target_id)?.value().clone();
        if upload.is_stale() {
            self.remove_target(&target_id);
            return None;
        }
        let state = upload
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let LiveState::Parts(ref map) = *state else {
            return None;
        };
        let part = map.values().find(|part| part.id == id)?;
        let complete = !map.is_empty()
            && map.values().all(LivePart::ready)
            && map.values().map(|part| part.length).sum::<u64>() >= upload.total_size;
        Some(LivePartSnapshot {
            target_id: upload.target_id.clone(),
            part_id: part.id.clone(),
            offset: part.offset,
            length: part.length,
            written: part.written(),
            ready: part.ready(),
            total_size: upload.total_size,
            complete,
        })
    }

    pub fn source_at(&self, id: &str, offset: u64) -> Option<LiveSource> {
        let entry = self.uploads.get(id)?;
        let upload = entry.value();
        let state = upload
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*state {
            LiveState::Single => {
                let (end, ready) = upload.single_progress();
                (offset < end).then(|| LiveSource {
                    upload_id: upload.target_id.clone(),
                    base_offset: 0,
                    end,
                    ready,
                })
            }
            LiveState::Parts(map) => {
                for part in map.values() {
                    let end = part.offset.saturating_add(part.written());
                    if offset >= part.offset && offset < end {
                        return Some(LiveSource {
                            upload_id: part.id.clone(),
                            base_offset: part.offset,
                            end: end.min(part.offset.saturating_add(part.length)),
                            ready: part.ready(),
                        });
                    }
                }
                None
            }
        }
    }

    pub async fn wait_for_change(&self, id: &str, timeout: Duration) {
        let Some(entry) = self.uploads.get(id) else {
            tokio::time::sleep(timeout).await;
            return;
        };
        let upload = entry.value().clone();
        drop(entry);
        let notified = upload.changed.notified();
        tokio::pin!(notified);
        let _ = tokio::time::timeout(timeout, notified).await;
    }

    pub fn remove_target(&self, id: &str) {
        if let Some((_, upload)) = self.uploads.remove(id)
            && let Ok(state) = upload.state.lock()
            && let LiveState::Parts(ref map) = *state
        {
            for part in map.values() {
                self.parts.remove(&part.id);
            }
        }
    }
}

impl std::fmt::Debug for LiveUploads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveUploads")
            .field("uploads", &self.uploads.len())
            .field("parts", &self.parts.len())
            .finish()
    }
}
