// ==============================================================================
// OWNERSHIP:
//   Tracks conversion job state, lifecycle transitions, progress updates, event broadcasting, and output path reservations.
//
// DO NOT ADD:
//   - Conversion format logic
//   - Direct disk/file output writes
//   - Frontend DTO mapping
//   - UI state concerns
//
// NOTES:
//   Reservation conflicts use typed OutputReservationAttempt results, not string matching.
// ==============================================================================
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::app_error::AppError;
use crate::conversion::pipeline::ConversionPipeline;
use crate::conversion::types::{ConversionRequest, ConversionResult};
use crate::jobs::admission;
use crate::jobs::events::{CoreJobEvent, JobBroadcaster};
use crate::jobs::types::{
    ConversionJob, JobFailure, JobFailureKind, JobProgress, JobStage, JobStatus,
    OutputReservationAttempt, QueueStatus, QueueSummary,
};

/// Keep no more than one active job per logical core (minimum two).
/// Codec implementations may themselves use threads; this is an outer bound,
/// not a guarantee against all internal codec oversubscription.
fn default_job_concurrency() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .max(2)
}

/// Disposes of a source file after its conversion succeeds and no other job
/// still needs it. Production wires the OS Recycle Bin; tests that recycle
/// pass their own. `JobManager::new` has none and keeps every original.
pub type Recycler = Arc<dyn Fn(&std::path::Path) -> Result<(), String> + Send + Sync>;

/// Size, last write and creation time: what tells a file that changed, or a
/// new save that took its name, from the one a job converted.
type FileStamp = (u64, Option<SystemTime>, Option<SystemTime>);

fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok(), meta.created().ok()))
}

pub struct JobManager {
    jobs: Mutex<HashMap<String, ConversionJob>>,
    cancellation_tokens: Mutex<HashMap<String, CancellationToken>>,
    /// Each active job's input, held so nothing can replace it meanwhile,
    /// with its size and times as they were when the guard was taken.
    input_guards: Mutex<HashMap<String, (zero_fs::InputGuard, FileStamp)>>,
    recycler: Recycler,
    concurrency_semaphore: Arc<Semaphore>,
    memory_semaphore: Arc<Semaphore>,
    memory_budget_mib: u32,
    broadcaster: Arc<JobBroadcaster>,
}

impl JobManager {
    /// A manager that never disposes of an original: a request to send it to
    /// the Recycle Bin keeps the file and says so in the result. Production
    /// passes the real Recycle Bin through `with_recycler`.
    pub fn new(broadcaster: Arc<JobBroadcaster>) -> Self {
        Self::with_recycler(
            broadcaster,
            Arc::new(|_| Err("no Recycle Bin is configured".to_string())),
        )
    }

    pub fn with_recycler(broadcaster: Arc<JobBroadcaster>, recycler: Recycler) -> Self {
        let memory_budget_mib = admission::configured_memory_mib();
        Self {
            jobs: Mutex::new(HashMap::new()),
            cancellation_tokens: Mutex::new(HashMap::new()),
            input_guards: Mutex::new(HashMap::new()),
            recycler,
            concurrency_semaphore: Arc::new(Semaphore::new(default_job_concurrency())),
            memory_semaphore: Arc::new(Semaphore::new(memory_budget_mib as usize)),
            memory_budget_mib,
            broadcaster,
        }
    }

    pub fn add_listener(&self, listener: crate::jobs::events::Listener) {
        self.broadcaster.add_listener(listener);
    }

    pub fn submit_batch(
        self: &Arc<Self>,
        requests: Vec<ConversionRequest>,
        pipeline: Arc<ConversionPipeline>,
    ) -> Vec<String> {
        let batch_id = Uuid::new_v4().to_string();
        // Every input of the batch is registered before any job starts, so no
        // early output can take the name of an input queued after it.
        let ids: Vec<String> = requests
            .into_iter()
            .map(|req| self.create_job_in_batch(req, Some(batch_id.clone())))
            .collect();
        for id in &ids {
            let manager = Arc::clone(self);
            let pipeline = Arc::clone(&pipeline);
            let semaphore = Arc::clone(&self.concurrency_semaphore);
            let job_id = id.clone();

            tokio::spawn(async move {
                // Tokens exist from creation, so a queued job can be cancelled
                // while waiting for either semaphore. No permit leaks on cancel.
                let token = manager.get_cancellation_token(&job_id);
                let _cpu_permit = tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        let _ = manager.update_status(&job_id, JobStatus::Cancelled);
                        return;
                    }
                    slot = semaphore.acquire() => match slot {
                        Ok(slot) => slot,
                        Err(_) => {
                            let _ = manager.fail_job(&job_id, JobFailure {
                                stage: JobStage::Validate,
                                kind: JobFailureKind::Internal,
                                message: "CPU admission semaphore closed".to_owned(),
                            });
                            return;
                        }
                    },
                };

                let req_data = {
                    let jobs = manager.jobs.lock().unwrap();
                    jobs.get(&job_id).map(|j| j.request.clone())
                };

                if let Some(request) = req_data {
                    // Header-only probing runs off the async runtime. An
                    // inaccessible or suspicious input consumes the whole
                    // budget until pipeline validation rejects it.
                    let budget = manager.memory_budget_mib;
                    let admission_request = request.clone();
                    let needs_ffmpeg = pipeline
                        .registry()
                        .needs_ffmpeg(&request.family, &request.output_format.0);
                    let cost = tokio::task::spawn_blocking(move || {
                        admission::estimate_permits(&admission_request, budget, needs_ffmpeg)
                    })
                    .await
                    .unwrap_or(budget);

                    let _memory_permit = tokio::select! {
                        biased;
                        _ = token.cancelled() => {
                            let _ = manager.update_status(&job_id, JobStatus::Cancelled);
                            return;
                        }
                        slot = Arc::clone(&manager.memory_semaphore)
                            .acquire_many_owned(cost) => match slot {
                            Ok(slot) => slot,
                            Err(_) => {
                                let _ = manager.fail_job(&job_id, JobFailure {
                                    stage: JobStage::Validate,
                                    kind: JobFailureKind::Internal,
                                    message: "Memory admission semaphore closed".to_owned(),
                                });
                                return;
                            }
                        },
                    };

                    if token.is_cancelled() {
                        let _ = manager.update_status(&job_id, JobStatus::Cancelled);
                        return;
                    }
                    if manager.update_status(&job_id, JobStatus::Pending).is_err() {
                        return;
                    }
                    // Both permits stay live through integrity / manifest work.
                    let _ = pipeline.run(request, job_id, manager, token).await;
                }
            });
        }

        self.broadcast_summary();
        ids
    }

    pub fn create_job(&self, request: ConversionRequest) -> String {
        self.create_job_in_batch(request, None)
    }

    pub(crate) fn create_job_in_batch(
        &self,
        request: ConversionRequest,
        batch_id: Option<String>,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let input = std::path::Path::new(&request.input_path);
        let guard = zero_fs::InputGuard::hold(input).zip(file_stamp(input));
        let mut job = ConversionJob::new(id.clone(), request);
        job.batch_id = batch_id;
        {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.insert(id.clone(), job);
            if let Some(guard) = guard {
                self.input_guards.lock().unwrap().insert(id.clone(), guard);
            }
        }
        // Create before submit_batch spawns: cancel_job must work in Queued.
        self.cancellation_tokens
            .lock()
            .unwrap()
            .insert(id.clone(), CancellationToken::new());
        id
    }

    /// Releases this job's input guard and, if no other queued or running job
    /// still reads the same input file, returns the path and recycler so the
    /// caller can send the source to the Recycle Bin. Inputs are compared by
    /// their resolved paths (`sub\..\a.wav` and `A.WAV` are one file), which
    /// reads the disk: call it off the async runtime.
    ///
    /// The returned recycler keeps the source, with the reason, when the job
    /// could not hold it, or when its size or times changed since: a newer
    /// save than the one converted stays where it is.
    pub fn take_recyclable_input(&self, id: &str) -> Option<(std::path::PathBuf, Recycler)> {
        let (input, others, stamp) = {
            let mut jobs = self.jobs.lock().unwrap();
            let input = {
                let job = jobs.get_mut(id)?;
                job.input_released = true;
                job.request.input_path.clone()
            };
            let stamp = self
                .input_guards
                .lock()
                .unwrap()
                .remove(id)
                .map(|(_, stamp)| stamp);
            let others: Vec<String> = jobs
                .values()
                .filter(|other| {
                    other.id != id && !other.status.is_terminal() && !other.input_released
                })
                .map(|other| other.request.input_path.clone())
                .collect();
            (std::path::PathBuf::from(input), others, stamp)
        };
        let still_needed = others.iter().any(|other| {
            crate::conversion::output_naming::is_same_file(&input, std::path::Path::new(other))
        });
        if still_needed {
            return None;
        }
        let recycler = Arc::clone(&self.recycler);
        let checked: Recycler = Arc::new(move |path| match stamp {
            None => Err("it was open in another program during conversion".to_string()),
            Some(stamp) if file_stamp(path) != Some(stamp) => {
                Err("it changed during conversion".to_string())
            }
            Some(_) => recycler(path),
        });
        Some((input, checked))
    }

    pub fn get_job(&self, id: &str) -> Option<ConversionJob> {
        let jobs = self.jobs.lock().unwrap();
        jobs.get(id).cloned()
    }

    pub fn list_all_jobs(&self) -> Vec<ConversionJob> {
        let jobs = self.jobs.lock().unwrap();
        let mut list: Vec<_> = jobs.values().cloned().collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    pub fn get_queue_summary(&self) -> QueueSummary {
        let jobs = self.jobs.lock().unwrap();
        let mut summary = QueueSummary {
            status: QueueStatus::Idle,
            total: jobs.len(),
            queued: 0,
            running: 0,
            completed: 0,
            failed: 0,
            cancelled: 0,
        };

        for job in jobs.values() {
            match job.status {
                JobStatus::Queued => summary.queued += 1,
                JobStatus::Pending | JobStatus::Running => summary.running += 1,
                JobStatus::Completed => summary.completed += 1,
                JobStatus::Failed => summary.failed += 1,
                JobStatus::Cancelled => summary.cancelled += 1,
            }
        }

        if summary.running > 0 {
            summary.status = QueueStatus::Active;
        } else if summary.total > 0
            && summary.total == (summary.completed + summary.failed + summary.cancelled)
        {
            summary.status = QueueStatus::Completed;
        }

        summary
    }

    pub fn broadcast_summary(&self) {
        let summary = self.get_queue_summary();
        self.broadcaster
            .broadcast(CoreJobEvent::QueueSummaryChanged { summary });
    }

    pub fn try_reserve_output_path(
        &self,
        id: &str,
        path: &str,
    ) -> Result<OutputReservationAttempt, AppError> {
        let key = std::path::Path::new(path)
            .to_string_lossy()
            .to_lowercase()
            .replace("\\", "/");

        let mut jobs = self.jobs.lock().unwrap();
        let batch_id = jobs.get(id).and_then(|j| j.batch_id.clone());

        for job in jobs.values() {
            // A finished job of this batch wrote its output: a later job of the
            // batch must not replace it, even when the user chose Overwrite.
            // Files that existed before the batch are not covered here.
            if job.id != id
                && batch_id.is_some()
                && job.batch_id == batch_id
                && job.status == JobStatus::Completed
            {
                let written = job
                    .result
                    .as_ref()
                    .and_then(|r| r.output_path.as_deref())
                    .unwrap_or(&job.request.output_path);
                if written.to_lowercase().replace('\\', "/") == key {
                    return Ok(OutputReservationAttempt::Protected);
                }
            }
            let same_batch = batch_id.is_some() && job.batch_id == batch_id;
            // Inputs of this batch stay protected until the whole batch ends,
            // not just while their own job runs.
            if job.id != id && (same_batch || !job.status.is_terminal()) {
                let input = std::path::Path::new(&job.request.input_path);
                // Same file under another spelling (`sub\..\a.png`): the
                // resolved paths are compared only when the names match.
                let alias = || {
                    let name = |p: &std::path::Path| p.file_name().map(|n| n.to_ascii_lowercase());
                    name(input) == name(std::path::Path::new(path))
                        && crate::conversion::output_naming::is_same_file(
                            input,
                            std::path::Path::new(path),
                        )
                };
                if job.request.input_path.to_lowercase().replace('\\', "/") == key || alias() {
                    return Ok(OutputReservationAttempt::Protected);
                }
            }
            if job.id != id && !job.status.is_terminal() {
                if let Some(ref res) = job.reserved_output_path {
                    if res == &key {
                        // An earlier item of this batch, still running: the
                        // later one takes the next free name, as it does once
                        // that item is done. Another batch's is a conflict.
                        if same_batch {
                            return Ok(OutputReservationAttempt::Protected);
                        }
                        return Ok(OutputReservationAttempt::AlreadyReserved);
                    }
                }
            }
        }

        if let Some(job) = jobs.get_mut(id) {
            job.reserved_output_path = Some(key);
            Ok(OutputReservationAttempt::Reserved)
        } else {
            Err(AppError::Execute(format!("Job {} not found", id)))
        }
    }

    pub fn reserve_output_path(&self, id: &str, path: &str) -> Result<(), AppError> {
        match self.try_reserve_output_path(id, path)? {
            OutputReservationAttempt::Reserved => Ok(()),
            OutputReservationAttempt::AlreadyReserved => Err(AppError::Validate(format!(
                "Output path is already reserved by another active conversion job: {}",
                path
            ))),
            OutputReservationAttempt::Protected => Err(AppError::Validate(format!(
                "Output path is the input of another conversion job: {}",
                path
            ))),
        }
    }

    pub fn update_planned_request(
        &self,
        id: &str,
        request: &ConversionRequest,
    ) -> Result<(), AppError> {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(job) = jobs.get_mut(id) {
            job.request = request.clone();
            Ok(())
        } else {
            Err(AppError::Execute(format!("Job {} not found", id)))
        }
    }

    pub fn update_status(&self, id: &str, status: JobStatus) -> Result<(), AppError> {
        {
            let mut jobs = self.jobs.lock().unwrap();
            if let Some(job) = jobs.get_mut(id) {
                if job.status.can_transition_to(status) {
                    job.status = status;
                    job.updated_at = self.now();

                    if status.is_terminal() {
                        job.reserved_output_path = None;
                        let mut tokens = self.cancellation_tokens.lock().unwrap();
                        tokens.remove(id);
                        self.input_guards.lock().unwrap().remove(id);
                    }
                } else {
                    return Err(AppError::Execute(format!(
                        "Invalid state transition from {:?} to {:?}",
                        job.status, status
                    )));
                }
            } else {
                return Err(AppError::Execute(format!("Job {} not found", id)));
            }
        }

        // Broadcast status change
        self.broadcaster.broadcast(CoreJobEvent::StatusChanged {
            id: id.to_string(),
            status: format!("{:?}", status),
        });

        if status == JobStatus::Running {
            self.broadcaster
                .broadcast(CoreJobEvent::JobStarted { id: id.to_string() });
        }

        self.broadcast_summary();
        Ok(())
    }

    pub fn update_progress(&self, id: &str, progress: JobProgress) -> Result<(), AppError> {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(job) = jobs.get_mut(id) {
            if !job.status.is_terminal() {
                job.progress = progress.clone();
                job.updated_at = self.now();

                self.broadcaster.broadcast(CoreJobEvent::ProgressUpdated {
                    id: id.to_string(),
                    progress,
                });

                Ok(())
            } else {
                Err(AppError::Execute(format!(
                    "Cannot update progress of terminal job {}",
                    id
                )))
            }
        } else {
            Err(AppError::Execute(format!("Job {} not found", id)))
        }
    }

    pub fn finalize_job(&self, id: &str, result: ConversionResult) -> Result<(), AppError> {
        let status = if result.success {
            JobStatus::Completed
        } else {
            JobStatus::Failed
        };
        {
            let mut jobs = self.jobs.lock().unwrap();
            if let Some(job) = jobs.get_mut(id) {
                job.status = status;
                job.result = Some(result.clone());
                job.failure = None; // Reset failure state on success or finalization
                job.reserved_output_path = None;
                job.updated_at = self.now();

                let mut tokens = self.cancellation_tokens.lock().unwrap();
                tokens.remove(id);
                self.input_guards.lock().unwrap().remove(id);
            } else {
                return Err(AppError::Execute(format!("Job {} not found", id)));
            }
        }

        // Broadcast completion
        self.broadcaster.broadcast(CoreJobEvent::Completed {
            id: id.to_string(),
            result,
        });

        self.broadcast_summary();
        Ok(())
    }

    pub fn fail_job(&self, id: &str, failure: JobFailure) -> Result<(), AppError> {
        {
            let mut jobs = self.jobs.lock().unwrap();
            if let Some(job) = jobs.get_mut(id) {
                job.status = JobStatus::Failed;
                job.failure = Some(failure.clone());
                job.result = Some(ConversionResult {
                    success: false,
                    output_path: None,
                    message: failure.message.clone(),
                    input_integrity: None,
                    output_integrity: None,
                });
                job.reserved_output_path = None;
                job.updated_at = self.now();

                let mut tokens = self.cancellation_tokens.lock().unwrap();
                tokens.remove(id);
                self.input_guards.lock().unwrap().remove(id);
            } else {
                return Err(AppError::Execute(format!("Job {} not found", id)));
            }
        }

        // Broadcast failure
        self.broadcaster.broadcast(CoreJobEvent::Failed {
            id: id.to_string(),
            failure,
        });

        self.broadcast_summary();
        Ok(())
    }

    pub fn get_cancellation_token(&self, id: &str) -> CancellationToken {
        let mut tokens = self.cancellation_tokens.lock().unwrap();
        tokens.entry(id.to_string()).or_default().clone()
    }

    pub fn cancel_job(&self, id: &str) -> Result<(), AppError> {
        let tokens = self.cancellation_tokens.lock().unwrap();
        if let Some(token) = tokens.get(id) {
            token.cancel();
            Ok(())
        } else {
            Ok(())
        }
    }

    pub fn purge_terminal_jobs(&self) -> Result<(), AppError> {
        let mut jobs = self.jobs.lock().unwrap();
        let mut tokens = self.cancellation_tokens.lock().unwrap();

        let terminal_ids: Vec<String> = jobs
            .values()
            .filter(|j| j.status.is_terminal())
            .map(|j| j.id.clone())
            .collect();

        for id in terminal_ids {
            jobs.remove(&id);
            tokens.remove(&id);
            self.input_guards.lock().unwrap().remove(&id);
        }

        drop(jobs);
        drop(tokens);

        self.broadcast_summary();
        Ok(())
    }

    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
