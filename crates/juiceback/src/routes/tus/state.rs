use std::{
    future::{Future, poll_fn},
    pin::Pin,
    sync::Arc,
};

use bytes::Bytes;
use tokio::sync::mpsc;

use crate::{error::AppError, state::AppState};

type PushHandles = dashmap::DashMap<String, tokio::task::JoinHandle<Result<(), String>>>;

/// Keeps the push handle while it is awaited and puts it back if the wait is
/// cancelled.
///
/// Dropping a `JoinHandle` detaches its task, so without this a cancelled
/// completion wait would leave no handle behind and a retry would treat a
/// still-running push as done (the upload offset can already equal the declared
/// length). Restoring the handle makes the retry await the same task.
struct PushWait {
    handles: Arc<PushHandles>,
    upload_id: String,
    handle: Option<tokio::task::JoinHandle<Result<(), String>>>,
}

impl PushWait {
    fn new(
        handles: &Arc<PushHandles>,
        upload_id: &str,
        handle: tokio::task::JoinHandle<Result<(), String>>,
    ) -> Self {
        Self {
            handles: Arc::clone(handles),
            upload_id: upload_id.to_string(),
            handle: Some(handle),
        }
    }

    /// Polls the owned handle in place so cancellation can still restore it.
    async fn wait(&mut self) -> Result<Result<(), String>, tokio::task::JoinError> {
        let result = poll_fn(|cx| {
            let handle = self
                .handle
                .as_mut()
                .expect("push handle is present while waiting");
            Pin::new(handle).poll(cx)
        })
        .await;
        // The output was taken; a spent handle must not be restored.
        self.handle = None;
        result
    }
}

impl Drop for PushWait {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        match self.handles.entry(self.upload_id.clone()) {
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                entry.insert(handle);
            }
            dashmap::mapref::entry::Entry::Occupied(_) => {
                tracing::warn!(
                    upload_id = %self.upload_id,
                    "not restoring a cancelled storage push wait: a newer handle is registered"
                );
            }
        }
    }
}

/// Missing handles are not an error when the upload reached its declared
/// length, making completion retries idempotent.
pub(crate) async fn await_storage_push(
    state: &Arc<AppState>,
    upload_id: &str,
) -> Result<(), AppError> {
    let Some((_, handle)) = state.push_handles.remove(upload_id) else {
        let already_complete = state
            .tus
            .get(upload_id)
            .is_some_and(|upload| upload.offset >= upload.total_length);
        return if already_complete {
            Ok(())
        } else {
            Err(AppError::TusSessionNotFound)
        };
    };
    let mut wait = PushWait::new(&state.push_handles, upload_id, handle);
    wait.wait()
        .await
        .map_err(|e| AppError::TaskPanicked(format!("TUS storage task for {upload_id}: {e}")))?
        .map_err(AppError::from_juicehost_error)
}

pub(crate) fn spawn_push_task(
    state: &Arc<AppState>,
    id: &str,
    rx: mpsc::Receiver<Result<Bytes, String>>,
) {
    let Some(upload) = state.tus.get(id) else {
        return;
    };
    let push_filename = upload.filename.clone();
    let push_mime = upload.mime_type.clone();
    let push_host = upload.storage_host.clone();
    let push_capability = upload.capability.clone();
    let sid = upload.session_id.clone();
    let pi = upload.part_index;
    let total_len = upload.total_length;
    drop(upload);

    let push_state = Arc::clone(state);
    let push_id = id.to_string();
    let handle_id = id.to_string();
    let handle = tokio::spawn(async move {
        let result = crate::storage_client::push_file_streaming(
            &push_state,
            &push_id,
            &push_filename,
            &push_mime,
            rx,
            push_host,
            Some(&push_capability),
            Some(total_len),
        )
        .await;
        if let Err(ref e) = result {
            tracing::warn!("tus push failed for {push_id}: {e}");

            release_parallel_slot(&push_state, &push_id, sid.as_deref(), pi, total_len);
        }
        result
    });
    state.push_handles.insert(handle_id, handle);
}

/// The slot is only freed when it still points at this upload.
pub(crate) fn release_parallel_slot(
    state: &Arc<AppState>,
    id: &str,
    session_id: Option<&str>,
    part_index: Option<usize>,
    total_length: u64,
) {
    use std::sync::atomic::Ordering;

    state.tus.remove(id);
    state.tus_senders.remove(id);
    state.push_handles.remove(id);
    let (Some(sid), Some(pi)) = (session_id, part_index) else {
        return;
    };
    let Some(session) = state.part_sessions.get(sid) else {
        return;
    };
    let ours = session.part_ids.get(&pi).is_some_and(|v| v.value() == id);
    if ours && session.part_ids.remove(&pi).is_some() {
        #[expect(
            deprecated,
            reason = "AtomicU64::try_update needs Rust 1.95; workspace MSRV is 1.88"
        )]
        let _ = session
            .declared_size
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |size| {
                Some(size.saturating_sub(total_length))
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_wait_restores_handle_for_retry() {
        let handles: Arc<PushHandles> = Arc::new(dashmap::DashMap::new());
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = rx.await;
            Ok(())
        });
        handles.insert("upload".to_string(), handle);

        {
            let (_, handle) = handles.remove("upload").expect("handle registered");
            let mut wait = PushWait::new(&handles, "upload", handle);
            let wait_fut = wait.wait();
            tokio::pin!(wait_fut);
            // Poll once while the push is still blocked, then cancel the wait.
            tokio::select! {
                biased;
                result = &mut wait_fut => panic!("push finished early: {result:?}"),
                () = std::future::ready(()) => {}
            }
        }

        assert!(
            handles.contains_key("upload"),
            "a cancelled wait must restore the handle"
        );
        tx.send(()).expect("push task still waiting");
        let (_, handle) = handles.remove("upload").expect("restored handle");
        let mut retry = PushWait::new(&handles, "upload", handle);
        retry.wait().await.expect("join").expect("push result");
        assert!(
            !handles.contains_key("upload"),
            "a completed handle is not restored"
        );
    }
}
