use super::*;
use tokio::{io::AsyncReadExt, sync::OwnedMutexGuard};

#[derive(Default)]
pub(super) struct Pool(Arc<Mutex<Option<Worker>>>);
struct Worker {
    child: Child,
    _directory: tempfile::TempDir,
    paths: Value,
    used: Instant,
}

pub(super) struct Reader {
    slot: OwnedMutexGuard<Option<Worker>>,
    pool: Arc<Mutex<Option<Worker>>>,
    worker: Worker,
}

impl Pool {
    pub async fn open(&self, job: Value) -> AnyResult<Reader> {
        let mut slot = self.0.clone().lock_owned().await;
        let worker = match slot.take() {
            Some(w) if w.paths == job["paths"] && w.child.id().is_some() => w,
            _ => {
                let directory = tempfile::tempdir()?;
                let mut child = spawn_in(&job, Some(directory.path())).await?;
                let out = child.stdout.as_mut().context("No local speech output")?;
                ensure!(
                    tokio::time::timeout(Duration::from_secs(90), out.read_u8()).await?? == 1,
                    "Model not ready"
                );
                Worker {
                    child,
                    _directory: directory,
                    paths: job["paths"].clone(),
                    used: Instant::now(),
                }
            }
        };
        Ok(Reader {
            slot,
            pool: self.0.clone(),
            worker,
        })
    }
    pub async fn reset(&self) {
        self.0.lock().await.take();
    }
}
impl Reader {
    pub async fn request(
        &mut self,
        input: &Input,
    ) -> AnyResult<BufReader<&mut tokio::process::ChildStdout>> {
        let pipe = self.worker.child.stdin.as_mut().context("No input")?;
        pipe.write_all(&serde_json::to_vec(input)?).await?;
        pipe.write_all(b"\n").await?;
        Ok(BufReader::new(
            self.worker.child.stdout.as_mut().context("No output")?,
        ))
    }
    // An interrupted request drops the child. Its unread response must never reach the next reader.
    pub fn release(mut self) {
        let used = Instant::now();
        self.worker.used = used;
        *self.slot = Some(self.worker);
        let pool = Arc::downgrade(&self.pool);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(600)).await;
            if let Some(pool) = pool.upgrade() {
                let mut slot = pool.lock().await;
                if slot.as_ref().is_some_and(|w| w.used == used) {
                    slot.take();
                }
            }
        });
    }
}
