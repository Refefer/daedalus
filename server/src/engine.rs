//! Runs speech engines on dedicated worker threads.
//!
//! Engines are built inside their worker thread, so they need not be `Send` (Python objects,
//! native handles). The pool size bounds CPU use, and the async side never blocks.

use std::panic::AssertUnwindSafe;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, anyhow};
use tokio::sync::oneshot;

type Job<E> = Box<dyn FnOnce(&mut E) + Send>;

pub struct EngineHost<E> {
    tx: Sender<Job<E>>,
}

impl<E> Clone for EngineHost<E> {
    fn clone(&self) -> Self {
        Self { tx: self.tx.clone() }
    }
}

impl<E: 'static> EngineHost<E> {
    /// Start `workers` threads, each owning an engine built by `factory`. Returns once every
    /// engine is ready, or with the first construction error.
    pub fn spawn<F>(name: &str, workers: usize, factory: F) -> anyhow::Result<Self>
    where
        F: Fn() -> anyhow::Result<E> + Send + Sync + 'static,
    {
        let (tx, rx) = channel::<Job<E>>();
        let rx = Arc::new(Mutex::new(rx));
        let factory = Arc::new(factory);
        let (ready_tx, ready_rx) = channel::<anyhow::Result<()>>();

        for i in 0..workers.max(1) {
            let (rx, factory, ready_tx) = (rx.clone(), factory.clone(), ready_tx.clone());
            thread::Builder::new()
                .name(format!("{name}-{i}"))
                .spawn(move || {
                    let mut engine = match factory() {
                        Ok(engine) => {
                            let _ = ready_tx.send(Ok(()));
                            engine
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    drop(ready_tx);
                    loop {
                        let job = rx.lock().unwrap().recv();
                        let Ok(job) = job else { break };
                        // A panicking job drops its reply; the engine keeps serving.
                        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| job(&mut engine)));
                    }
                })
                .context("spawning engine thread")?;
        }
        drop(ready_tx);
        for _ in 0..workers.max(1) {
            ready_rx
                .recv()
                .map_err(|_| anyhow!("{name} worker exited during startup"))?
                .with_context(|| format!("starting {name}"))?;
        }
        Ok(Self { tx })
    }

    /// Run `f` on a free worker's engine.
    pub async fn run<R, F>(&self, f: F) -> anyhow::Result<R>
    where
        F: FnOnce(&mut E) -> R + Send + 'static,
        R: Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Box::new(move |engine| {
                let _ = reply_tx.send(f(engine));
            }))
            .map_err(|_| anyhow!("engine workers have stopped"))?;
        reply_rx.await.map_err(|_| anyhow!("engine job panicked"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[tokio::test]
    async fn runs_jobs_on_non_send_engines() {
        // Rc is !Send: the engine must stay on its worker thread.
        let host = EngineHost::spawn("t", 2, || Ok(Rc::new(5))).unwrap();
        let v = host.run(|e| **e * 2).await.unwrap();
        assert_eq!(v, 10);
    }

    #[tokio::test]
    async fn surfaces_construction_errors() {
        let err = EngineHost::<u8>::spawn("broken", 1, || Err(anyhow!("missing model"))).err().unwrap();
        assert!(format!("{err:#}").contains("missing model"));
    }

    #[tokio::test]
    async fn survives_a_panicking_job() {
        let host = EngineHost::spawn("t", 1, || Ok(0u8)).unwrap();
        assert!(host.run(|_| -> u8 { panic!("boom") }).await.is_err());
        assert_eq!(host.run(|e| *e + 1).await.unwrap(), 1);
    }
}
