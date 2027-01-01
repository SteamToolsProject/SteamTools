//! 轮询文件变更并防抖.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
enum FileStamp {
    Missing,
    Present { len: usize, content_hash: u64 },
}

impl FileStamp {
    fn of(path: &Path) -> Self {
        // 写回原内容时修改时间也会变, 只比较实际读到的内容.
        match std::fs::read(path) {
            Ok(bytes) => Self::Present {
                len: bytes.len(),
                content_hash: fnv1a64(&bytes),
            },
            Err(_) => Self::Missing,
        }
    }
}

fn fnv1a64(data: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    let mut h = OFFSET;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(PRIME);
    }
    h
}

#[derive(Debug, Clone)]
struct Tracked {
    path: PathBuf,
    stamp: FileStamp,
    pending: Option<(FileStamp, Instant)>,
}

#[derive(Debug)]
pub struct DebouncedWatcher {
    debounce: Duration,
    tracked: Vec<Tracked>,
}

impl DebouncedWatcher {
    pub fn new(paths: impl IntoIterator<Item = PathBuf>, debounce: Duration) -> Self {
        let mut watcher = Self {
            debounce,
            tracked: Vec::new(),
        };
        watcher.set_paths(paths);
        watcher
    }

    pub fn watch_file(path: impl Into<PathBuf>, debounce: Duration) -> Self {
        Self::new([path.into()], debounce)
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.tracked.iter().map(|t| t.path.as_path())
    }

    pub fn path_list(&self) -> Vec<PathBuf> {
        self.tracked.iter().map(|t| t.path.clone()).collect()
    }

    /// 换掉监视集合, 并重读戳记.
    pub fn set_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.tracked = paths
            .into_iter()
            .map(|path| Tracked {
                stamp: FileStamp::of(&path),
                path,
                pending: None,
            })
            .collect();
    }

    /// 返回已稳定满 debounce 的变更路径.
    pub fn poll(&mut self) -> Vec<PathBuf> {
        self.poll_at(Instant::now())
    }

    fn poll_at(&mut self, now: Instant) -> Vec<PathBuf> {
        let mut fired = Vec::new();

        for t in &mut self.tracked {
            let current = FileStamp::of(&t.path);
            if current == t.stamp {
                t.pending = None;
                continue;
            }
            let since = match &t.pending {
                Some((candidate, since)) if *candidate == current => *since,
                _ => now,
            };
            if now.duration_since(since) >= self.debounce {
                t.stamp = current;
                t.pending = None;
                fired.push(t.path.clone());
            } else {
                t.pending = Some((current, since));
            }
        }

        fired
    }

    /// 重读戳记但不触发变更.
    pub fn resync(&mut self) {
        for t in &mut self.tracked {
            t.stamp = FileStamp::of(&t.path);
            t.pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn debounce_fires_after_quiet_period() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steamtools.toml");
        fs::write(&path, "a = 1\n").unwrap();

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut w = DebouncedWatcher::watch_file(&path, Duration::from_millis(500));
        fs::write(&path, "a = 2\n").unwrap();
        assert!(w.poll_at(at(0)).is_empty());
        fs::write(&path, "a = 3\n").unwrap();
        assert!(w.poll_at(at(250)).is_empty());
        fs::write(&path, "a = 4\n").unwrap();
        assert!(w.poll_at(at(500)).is_empty());
        assert!(w.poll_at(at(999)).is_empty());
        assert_eq!(w.poll_at(at(1000)), [path]);
        assert!(w.poll_at(at(1500)).is_empty());
    }

    #[test]
    fn returning_to_the_original_stamp_cancels_pending_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.toml");
        let mut w = DebouncedWatcher::watch_file(&path, Duration::from_secs(1));
        let start = Instant::now();
        fs::write(&path, "a=1").unwrap();
        assert!(w.poll_at(start).is_empty());
        fs::remove_file(&path).unwrap();
        assert!(w.poll_at(start + Duration::from_millis(500)).is_empty());
        fs::write(&path, "a=2").unwrap();
        assert!(w.poll_at(start + Duration::from_secs(1)).is_empty());
        assert_eq!(w.poll_at(start + Duration::from_secs(2)), [path]);
    }

    #[test]
    fn writing_back_the_original_contents_cancels_the_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.toml");
        fs::write(&path, "a=1").unwrap();
        let mut w = DebouncedWatcher::watch_file(&path, Duration::from_secs(1));
        let start = Instant::now();
        fs::write(&path, "a=2").unwrap();
        assert!(w.poll_at(start).is_empty());
        fs::write(&path, "a=1").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(2))
            .unwrap();
        assert!(w.poll_at(start + Duration::from_millis(500)).is_empty());
        assert!(w.poll_at(start + Duration::from_secs(2)).is_empty());
    }
}
