//! Background work that has to go on for as long as Celeste runs.
//!
//! A task that panics ends without anybody noticing: the window stays open,
//! and the audit log, the player table or the saving behind it has stopped.

use std::future::Future;
use std::time::Duration;

/// How long before a job that crashed is started again. Doubled each time it
/// crashes within the hour, so one that can't work doesn't fill the log.
const FIRST_WAIT: Duration = Duration::from_secs(10);
const LONGEST_WAIT: Duration = Duration::from_secs(10 * 60);

/// Runs what `job` makes, and makes another if it crashes. One that returns
/// is finished.
pub fn keep_running<J, F>(runtime: &tokio::runtime::Handle, name: &'static str, job: J)
where
    J: Fn() -> F + Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let handle = runtime.clone();
    runtime.spawn(async move {
        let mut wait = FIRST_WAIT;
        loop {
            let started = tokio::time::Instant::now();
            // In a task of its own, which is what catches the panic. The
            // panic itself is logged by the hook.
            match handle.spawn(job()).await {
                Err(error) if error.is_panic() => {}
                _ => return,
            }
            if started.elapsed() > Duration::from_secs(60 * 60) {
                wait = FIRST_WAIT;
            }
            tracing::error!("The background job \"{name}\" crashed. It is started again in {} seconds", wait.as_secs());
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(LONGEST_WAIT);
        }
    });
}

/// Waits for `work`, or `None` if it crashes, so that one odd event doesn't
/// end what handles all of them.
pub async fn survive<F: Future>(work: F) -> Option<F::Output> {
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(|context| {
        let step = std::panic::AssertUnwindSafe(|| work.as_mut().poll(context));
        match std::panic::catch_unwind(step) {
            Ok(poll) => poll.map(Some),
            Err(_) => std::task::Poll::Ready(None),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[tokio::test(start_paused = true)]
    async fn a_job_that_crashes_is_started_again_and_one_that_ends_is_not() {
        let runs = Arc::new(AtomicU32::new(0));
        let (done, finished) = tokio::sync::oneshot::channel::<()>();
        let done = Arc::new(std::sync::Mutex::new(Some(done)));
        keep_running(&tokio::runtime::Handle::current(), "test", {
            let runs = runs.clone();
            move || {
                let (run, done) = (runs.fetch_add(1, Ordering::SeqCst), done.clone());
                async move {
                    assert!(run >= 2, "crashes twice");
                    done.lock().unwrap().take();
                }
            }
        });
        let _ = finished.await;
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn work_that_crashes_is_only_that_work() {
        assert_eq!(survive(async { 5 }).await, Some(5));
        let crash = survive(async {
            tokio::task::yield_now().await;
            assert_eq!(1, 2, "on purpose");
        });
        assert_eq!(crash.await, None);
    }
}
