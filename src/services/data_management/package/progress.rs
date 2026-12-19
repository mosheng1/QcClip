use super::{Error, Result};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub(crate) struct PackageJob(Arc<Mutex<Progress>>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Progress {
    pub label: &'static str,
    pub done: u64,
    pub total: u64,
    pub cancelled: bool,
    pub committing: bool,
    pub added: u64,
    pub reused: u64,
    pub resources: u64,
}

impl PackageJob {
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub fn progress(&self) -> Progress {
        *self.0.lock().unwrap()
    }
    pub fn cancel(&self) {
        let mut state = self.0.lock().unwrap();
        if !state.committing {
            state.cancelled = true;
        }
    }
    pub(super) fn observe_sql(&self, db: &rusqlite::Connection) -> Result<()> {
        let job = self.clone();
        db.progress_handler(20000, Some(move || job.progress().cancelled))?;
        Ok(())
    }
    pub(super) fn advance(&self) {
        self.0.lock().unwrap().done += 1;
    }
    pub fn check(&self) -> Result<()> {
        if self.progress().cancelled {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
    pub fn report(&self, label: &'static str, done: u64, total: u64) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        if state.cancelled {
            return Err(Error::Cancelled);
        }
        state.label = label;
        state.done = done;
        state.total = total;
        Ok(())
    }
    // 和取消使用同一把锁，避免在最后一次检查后仍然接受取消请求。
    pub fn commit(&self) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        if state.cancelled {
            return Err(Error::Cancelled);
        }
        state.committing = true;
        state.label = "package.committing";
        state.total = 0;
        Ok(())
    }
    pub(super) fn counts(&self, added: u64, reused: u64, resources: u64) {
        let mut state = self.0.lock().unwrap();
        state.added = added;
        state.reused = reused;
        state.resources = resources;
    }
}
