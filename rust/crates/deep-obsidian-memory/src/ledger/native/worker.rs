//! Opt-in scheduler. SQLite is the queue. Notifications only shorten the wait.
use super::{Error, NativeMemory, OpenAiExtractor, Outcome, Result, VaultId};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{task::JoinHandle, time::Instant};

const RESCAN: Duration = Duration::from_secs(5);

/// Keep this guard alive for the lifetime of the opted-in supervisor.
/// Dropping it cancels inference. An interrupted lease expires normally after
/// 180 seconds, just as on process loss. A new worker cannot steal a live lease.
#[must_use = "dropping the worker cancels its task"]
pub struct Worker {
    task: JoinHandle<()>,
    stopped: Arc<AtomicBool>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.task.abort();
    }
}

impl NativeMemory {
    /// Spawn one sequential worker on the current Tokio runtime. The callback
    /// must resolve the stored contributor's current authority, including opt-in
    /// and backend rights. The journal stores identity, never an access grant.
    /// Capture one policy revision per claim. A changed or unknown revision
    /// invalidates that attempt even if the same grants have been restored.
    ///
    /// Capture wakes the worker on this handle and its clones. Writes by other
    /// handles, expired leases and restored grants are rediscovered within five
    /// idle seconds. Failed model attempts wait 1, 2, 4 and 8 seconds here.
    /// The retry timer is local. Attempts and the five-claim cap survive restart.
    pub fn start_fenced_worker(
        &self,
        extractor: OpenAiExtractor,
        permit: impl Fn(&VaultId, &str) -> bool + Send + Sync + 'static,
        revision: impl Fn() -> Option<u64> + Send + Sync + 'static,
    ) -> Worker {
        let memory = self.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let cancelled = stopped.clone();
        let task = tokio::spawn(async move {
            memory
                .run_queue(extractor, permit, || {
                    let current = revision()?;
                    (!cancelled.load(Ordering::Acquire)).then_some(current)
                })
                .await;
        });
        Worker { task, stopped }
    }

    // Discover identities only. work_one claims the current head and checks
    // rights again, so this snapshot can safely race another writer or worker.
    fn runnable(&self) -> Result<Vec<(VaultId, String, u32)>> {
        let store = self.store()?;
        let mut query = store.0.prepare_cached(
            "SELECT j.vault, m.actor, min(j.attempts)
             FROM jobs j JOIN messages m USING(vault,source)
             WHERE m.head=j.revision AND j.attempts<5 AND coalesce(j.deadline,0)<=unixepoch()
             GROUP BY j.vault,m.actor ORDER BY j.vault,m.actor",
        )?;
        let rows = query.query_map([], |r| Ok((VaultId(r.get(0)?), r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    async fn run_queue(
        self,
        extractor: OpenAiExtractor,
        permit: impl Fn(&VaultId, &str) -> bool + Sync,
        revision: impl Fn() -> Option<u64> + Sync,
    ) {
        let mut cooldowns = HashMap::new();
        loop {
            let now = Instant::now();
            cooldowns.retain(|_, (until, _)| *until > now);
            let mut advanced = false;
            // One claim per contributor and vault per pass. A busy contributor
            // cannot drain its entire backlog ahead of another.
            for (vault, actor, attempts) in self.runnable().unwrap_or_default() {
                let pair = (vault, actor);
                if cooldowns
                    .get(&pair)
                    .is_some_and(|&(_, floor)| attempts >= floor)
                {
                    continue;
                }
                let outcome = match revision() {
                    Some(epoch) => {
                        self.work_one(&pair.0, &pair.1, &extractor, |v, actor| {
                            permit(v, actor) && revision() == Some(epoch)
                        })
                        .await
                    }
                    None => Err(Error::Unavailable),
                };
                match outcome {
                    Ok(Outcome::Indexed(_)) => advanced = true,
                    Ok(Outcome::Idle) | Err(Error::Stale) => (),
                    Err(Error::UnavailableModel) => {
                        // claim orders fresh work before retries within a pair.
                        // Do not block a new delta behind a failed projection.
                        let wait = Duration::from_secs(1 << attempts);
                        cooldowns.insert(pair, (Instant::now() + wait, attempts + 1));
                    }
                    Err(_) => {
                        // Denied or busy: leave the durable job for a later pass.
                        cooldowns.insert(pair, (Instant::now() + RESCAN, 0));
                    }
                }
            }
            if advanced {
                tokio::task::yield_now().await;
                continue;
            }
            let deadline = cooldowns
                .values()
                .fold(Instant::now() + RESCAN, |next, (until, _)| next.min(*until));
            let _ = tokio::time::timeout_at(deadline, self.wake.notified()).await;
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/support/trial_model.rs"]
mod trial_model;

#[cfg(test)]
mod tests {
    use super::{trial_model::Model, *};
    use crate::ledger::{Approved, Segment, Speaker};
    use tokio::time::{sleep, timeout};

    fn allow(_: &VaultId, _: &str) -> bool {
        true
    }

    fn capture(memory: &NativeMemory, vault: &VaultId, actor: &str, text: &str, key: u8) {
        let segment = Segment {
            destination: vault,
            message_key: [key; 16],
            revision_key: [key; 16],
            parent: None,
            speaker: Speaker::User,
            observed_at: 20,
            excerpt: Approved::select(text, 0..text.len(), &[]).unwrap(),
        };
        memory.retain(actor, segment, None, allow).unwrap();
    }

    async fn until(mut done: impl FnMut() -> bool) {
        timeout(Duration::from_secs(3), async {
            while !done() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("worker did not advance");
    }

    #[tokio::test]
    async fn rediscover_heads_fairly_and_observe_new_commits_on_a_clone() {
        let dir = tempfile::tempdir().unwrap();
        let a = VaultId("alpha".into());
        let b = VaultId("beta".into());
        let memory = NativeMemory::open(dir.path()).unwrap();
        capture(&memory, &a, "alex", "First.", 1);
        capture(&memory, &a, "alex", "Second.", 2);
        capture(&memory, &a, "sam", "Shared.", 1);
        capture(&memory, &b, "alex", "Other.", 1);
        capture(&memory, &b, "sam", "Private.", 1);
        drop(memory);

        let memory = NativeMemory::open(dir.path()).unwrap();
        let service = Model::spawn(vec![r#"{"claims":[]}"#.into(); 5]);
        let extractor = OpenAiExtractor::new(&service.url, "fixture").unwrap();
        let worker = memory.start_worker(extractor, |vault, actor| {
            matches!(
                (vault.0.as_str(), actor),
                ("alpha", "alex" | "sam") | ("beta", "alex")
            )
        });
        until(|| memory.progress(&a, "alex", allow).unwrap().committed == 2).await;
        for expected in ["First.", "Shared.", "Other.", "Second."] {
            service.assert_delta("user", expected);
        }
        assert_eq!(memory.progress(&b, "sam", allow).unwrap().queued, 1);
        // The idle poll is five seconds. A new accepted delta must wake this task.
        capture(&memory.clone(), &b, "alex", "Fresh.", 2);
        until(|| memory.progress(&b, "alex", allow).unwrap().committed == 2).await;
        service.assert_delta("user", "Fresh.");
        drop(worker);
        service.assert_idle();
        service.close();
    }

    #[tokio::test]
    async fn retry_waits_and_does_not_block_an_independent_profile() {
        let dir = tempfile::tempdir().unwrap();
        let memory = NativeMemory::open(dir.path()).unwrap();
        let a = VaultId("alpha".into());
        let b = VaultId("beta".into());
        capture(&memory, &a, "lead", "Retry.", 1);
        capture(&memory, &b, "lead", "Healthy.", 2);
        let ok = r#"{"claims":[]}"#.to_owned();
        let service = Model::spawn(vec!["malformed".into(), ok.clone(), ok]);
        let extractor = OpenAiExtractor::new(&service.url, "fixture").unwrap();
        let worker = memory.start_worker(extractor, allow);
        until(|| memory.progress(&b, "lead", allow).unwrap().committed == 1).await;
        service.assert_delta("user", "Retry.");
        service.assert_delta("user", "Healthy.");
        assert_eq!(memory.progress(&a, "lead", allow).unwrap().queued, 1);
        service.assert_idle();
        until(|| memory.progress(&a, "lead", allow).unwrap().committed == 1).await;
        service.assert_delta("user", "Retry.");
        drop(worker);
        service.close();
    }

    #[tokio::test]
    async fn revoke_and_regrant_during_projection_fences_the_result() {
        use std::sync::atomic::AtomicU64;
        let dir = tempfile::tempdir().unwrap();
        let memory = NativeMemory::open(dir.path()).unwrap();
        let vault = VaultId("alpha".into());
        capture(&memory, &vault, "lead", "Fenced.", 1);
        let service = Model::spawn(vec![r#"{"claims":[]}"#.into()]);
        let epoch = Arc::new(AtomicU64::new(1));
        let policy = epoch.clone();
        let extractor = OpenAiExtractor::new(&service.url, "fixture").unwrap();
        let visits = AtomicU64::new(0);
        let worker = memory.start_fenced_worker(
            extractor,
            move |_, _| {
                // The fourth policy observation follows extraction. Current grants
                // look identical but two intervening membership edits occurred.
                if visits.fetch_add(1, Ordering::SeqCst) == 3 {
                    policy.store(3, Ordering::SeqCst);
                }
                true
            },
            {
                let epoch = epoch.clone();
                move || Some(epoch.load(Ordering::SeqCst))
            },
        );
        until(|| epoch.load(Ordering::SeqCst) == 3).await;
        let progress = memory.progress(&vault, "lead", allow).unwrap();
        assert_eq!((progress.committed, progress.queued), (0, 1));
        service.assert_delta("user", "Fenced.");
        drop(worker);
        service.close();
    }

    #[tokio::test]
    async fn drop_during_inference_cancels_the_task_and_only_expired_work_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let memory = NativeMemory::open(dir.path()).unwrap();
        let vault = VaultId("alpha".into());
        let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            stalled.local_addr().unwrap()
        );
        let extractor = OpenAiExtractor::new(&endpoint, "fixture").unwrap();
        capture(&memory, &vault, "lead", "Recover.", 1);
        let worker = memory.start_worker(extractor, allow);
        let _pending = timeout(Duration::from_secs(3), stalled.accept())
            .await
            .unwrap()
            .unwrap();
        // A foreground request still has the connection during stalled inference.
        assert_eq!(memory.progress(&vault, "lead", allow).unwrap().leased, 1);
        let cancellation = worker.task.abort_handle();
        drop(worker);
        until(|| cancellation.is_finished()).await;
        drop(memory);
        let memory = NativeMemory::open(dir.path()).unwrap();
        assert!(memory.runnable().unwrap().is_empty());
        memory
            .store()
            .unwrap()
            .0
            .execute("UPDATE jobs SET deadline=unixepoch()-1", [])
            .unwrap();
        let service = Model::spawn(vec![r#"{"claims":[]}"#.into()]);
        let worker = memory.start_worker(
            OpenAiExtractor::new(&service.url, "fixture").unwrap(),
            allow,
        );
        until(|| memory.progress(&vault, "lead", allow).unwrap().committed == 1).await;
        service.assert_delta("user", "Recover.");
        drop(worker);
        service.close();
    }
}
