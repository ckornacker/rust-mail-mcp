//! An abandoned request must not release capacity still used by a blocking job.
use crate::error::{Error, Result};
use std::sync::Arc;
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct Cpu(Arc<Semaphore>);
impl Cpu {
    pub fn new(parallelism: usize) -> Self {
        Self(Arc::new(Semaphore::new(parallelism)))
    }
    pub async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self
            .0
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Busy)?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await
        .map_err(|_| Error::Mime)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cancellation_keeps_slot_until_worker_finishes() {
        let cpu = Cpu::new(1);
        let (ready, started) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let worker = cpu.clone();
        let task = tokio::spawn(async move {
            worker
                .run(move || {
                    ready.send(()).unwrap();
                    wait.recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                    Ok(())
                })
                .await
        });
        started.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(cpu.0.available_permits(), 0);
        release.send(()).unwrap();
        assert_eq!(cpu.run(|| Ok(42)).await.unwrap(), 42);
    }
}
