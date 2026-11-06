use rpv_core::{Error, Result};
use std::{collections::BTreeMap, io::Write, sync::mpsc::Receiver};
pub struct Checksum {
    pub index: usize,
    pub pts: i64,
    pub size: usize,
    pub hash: String,
}
pub fn write_ordered(out: &mut impl Write, receiver: Receiver<Checksum>) -> Result<usize> {
    let mut pending = BTreeMap::new();
    let mut next = 0;
    for item in receiver {
        if item.index < next || pending.insert(item.index, item).is_some() {
            return Err(Error::Invalid("duplicate checksum result".into()));
        }
        while let Some(item) = pending.remove(&next) {
            writeln!(
                out,
                "0, {}, {}, 0, {}, {}",
                item.pts, item.pts, item.size, item.hash
            )
            .map_err(Error::Io)?;
            next += 1;
        }
    }
    if !pending.is_empty() {
        return Err(Error::Invalid("missing checksum result".into()));
    }
    out.flush().map_err(Error::Io)?;
    Ok(next)
}

pub struct Readback {
    sender: std::sync::mpsc::SyncSender<(usize, rpv_vkvideo::GpuFrame)>,
    workers: Vec<std::thread::JoinHandle<Result<()>>>,
    writer: std::thread::JoinHandle<Result<usize>>,
    sent: usize,
}
impl Readback {
    pub fn new(threads: usize) -> Self {
        let (sender, receiver) =
            std::sync::mpsc::sync_channel::<(usize, rpv_vkvideo::GpuFrame)>(threads);
        let receiver = std::sync::Arc::new(std::sync::Mutex::new(receiver));
        let (results, completed) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            write_ordered(
                &mut std::io::BufWriter::new(std::io::stdout().lock()),
                completed,
            )
        });
        let workers = (0..threads)
            .map(|_| {
                let receiver = receiver.clone();
                let results = results.clone();
                std::thread::spawn(move || {
                    loop {
                        let job = receiver
                            .lock()
                            .map_err(|_| Error::Invalid("readback lock poisoned".into()))?
                            .recv();
                        let Ok((index, frame)) = job else {
                            break;
                        };
                        let pts = frame.pts;
                        let cpu = frame.download();
                        let bytes: Vec<_> = cpu.planes.into_iter().flat_map(|p| p.data).collect();
                        results
                            .send(Checksum {
                                index,
                                pts,
                                size: bytes.len(),
                                hash: rpv_bridge::md5(&bytes),
                            })
                            .map_err(|_| Error::Invalid("checksum writer stopped".into()))?;
                    }
                    Ok(())
                })
            })
            .collect();
        Self {
            sender,
            workers,
            writer,
            sent: 0,
        }
    }
    pub fn send(&mut self, frame: rpv_vkvideo::GpuFrame) -> Result<()> {
        self.sender
            .send((self.sent, frame))
            .map_err(|_| Error::Invalid("readback workers stopped".into()))?;
        self.sent += 1;
        Ok(())
    }
    pub fn finish(self) -> Result<()> {
        drop(self.sender);
        let mut failure = None;
        for worker in self.workers {
            match worker.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => failure = Some(e),
                Err(_) => failure = Some(Error::Invalid("readback worker panicked".into())),
            }
        }
        let count = self
            .writer
            .join()
            .map_err(|_| Error::Invalid("checksum writer panicked".into()))??;
        if let Some(e) = failure {
            return Err(e);
        }
        if count != self.sent {
            return Err(Error::Invalid("missing checksum results".into()));
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reordered_completions_keep_decode_output_order_and_missing_results_fail() {
        let (tx, rx) = std::sync::mpsc::channel();
        for index in [2, 0, 1] {
            tx.send(Checksum {
                index,
                pts: index as i64 * 100,
                size: 6,
                hash: format!("hash{index}"),
            })
            .unwrap();
        }
        drop(tx);
        let mut out = Vec::new();
        assert_eq!(write_ordered(&mut out, rx).unwrap(), 3);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "0, 0, 0, 0, 6, hash0\n0, 100, 100, 0, 6, hash1\n0, 200, 200, 0, 6, hash2\n"
        );
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Checksum {
            index: 1,
            pts: 1,
            size: 6,
            hash: "missing-zero".into(),
        })
        .unwrap();
        drop(tx);
        assert!(write_ordered(&mut Vec::new(), rx).is_err());
    }
}
