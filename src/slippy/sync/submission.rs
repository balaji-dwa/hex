//! One bounded FIFO per account. The reader owns polling and cache cleanup,
//! and joins this worker before deleting account data.
use super::*;
use std::sync::mpsc::SyncSender;

#[derive(Clone)]
pub(crate) enum SubmitDestination {
    Primary,
    NewDraft(String),
    Explicit(String),
    Recent(Option<ThreadContextKey>),
}

#[derive(Clone)]
pub(crate) struct SubmitPayload {
    pub origin: Origin,
    pub text: String,
    pub files: Vec<Attachment>,
    pub destination: SubmitDestination,
    pub idempotency_key: Option<String>,
    pub encode_ms: Option<f64>,
}

impl SubmitPayload {
    fn plain(origin: Origin, text: String, files: Vec<Attachment>, encode_ms: Option<f64>) -> Self {
        Self {
            origin,
            text,
            files,
            destination: SubmitDestination::Primary,
            idempotency_key: None,
            encode_ms,
        }
    }
}

type Payload = Box<dyn FnOnce() -> Result<SubmitPayload, Error> + Send>;
#[derive(Default, Clone)]
pub(crate) struct Receipt {
    pub seq: Option<u64>,
    pub ts: Option<String>,
}
type Answer = Sender<Result<Task, Error>>;

fn last_reply_ts(state: &State, ts: &str) -> Option<String> {
    state.replies.get(ts).cloned().or_else(|| {
        state
            .details
            .get(ts)
            .and_then(|d| last_assistant_ts(&d.messages))
    })
}

impl Handle {
    pub(crate) fn dictation(&self, text: String) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.submit(move || Ok((Origin::Dictation, text, Vec::new())))
    }

    pub(crate) fn image(
        &self,
        origin: Origin,
        bytes: Vec<u8>,
        words: String,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.submit_payload(move || {
            let (kind, fallback) = if origin == Origin::Screenshot {
                (crate::slippy::image::Kind::Screenshot, "Screenshot")
            } else {
                (crate::slippy::image::Kind::Annotation, "Annotation")
            };
            let text = if words.trim().is_empty() {
                fallback.into()
            } else {
                words
            };
            let (file, ms) = crate::slippy::image::attachment_timed(kind, &bytes)?;
            Ok(SubmitPayload::plain(origin, text, vec![file], Some(ms)))
        })
    }

    pub(in crate::slippy) fn submit(
        &self,
        prepare: impl FnOnce() -> Result<(Origin, String, Vec<Attachment>), Error> + Send + 'static,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.submit_payload(move || {
            let (origin, text, files) = prepare()?;
            Ok(SubmitPayload::plain(origin, text, files, None))
        })
    }

    pub(in crate::slippy) fn submit_payload(
        &self,
        prepare: impl FnOnce() -> Result<SubmitPayload, Error> + Send + 'static,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.enqueue_write(Box::new(prepare), None, false, None, None)
    }

    pub(crate) fn submit_prepared(
        &self,
        payload: SubmitPayload,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.submit_prepared_timed(payload, cancelled, None)
    }

    pub(crate) fn submit_prepared_timed(
        &self,
        payload: SubmitPayload,
        cancelled: Arc<AtomicBool>,
        http: Option<Arc<OnceLock<Duration>>>,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        if payload.files.len() > 4
            || payload.files.iter().map(|f| f.raw.len()).sum::<usize>() > 8 * 1024 * 1024
        {
            return Err(Error::Image);
        }
        self.enqueue_write(
            Box::new(move || Ok(payload)),
            Some(cancelled),
            false,
            http,
            None,
        )
    }

    pub(crate) fn reply(
        &self,
        ts: String,
        text: String,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.enqueue_write(
            Box::new(move || {
                let mut payload = SubmitPayload::plain(Origin::Dictation, text, Vec::new(), None);
                payload.destination = SubmitDestination::Explicit(ts);
                Ok(payload)
            }),
            None,
            true,
            None,
            None,
        )
    }

    pub(crate) fn send_to(
        &self,
        target: Target,
        text: String,
        receipt: Option<Arc<OnceLock<Receipt>>>,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        let followup = matches!(target, Target::Existing(_));
        self.enqueue_write(
            Box::new(move || {
                let mut payload = SubmitPayload::plain(Origin::Dictation, text, Vec::new(), None);
                payload.destination = target.destination();
                Ok(payload)
            }),
            None,
            followup,
            None,
            receipt,
        )
    }

    fn enqueue_write(
        &self,
        prepare: Payload,
        cancelled: Option<Arc<AtomicBool>>,
        followup: bool,
        http: Option<Arc<OnceLock<Duration>>>,
        receipt: Option<Arc<OnceLock<Receipt>>>,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        check_account(&self.shared)?;
        let (answer, wait) = mpsc::channel();
        let queue = self.writes.0.lock().unwrap();
        queue
            .as_ref()
            .ok_or(Error::Unavailable)?
            .try_send(Write {
                prepare,
                cancelled,
                followup,
                answer,
                receipt,
                http,
                enqueued_at: Instant::now(),
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(wait)
    }
}

struct Write {
    prepare: Payload,
    cancelled: Option<Arc<AtomicBool>>,
    followup: bool,
    answer: Answer,
    receipt: Option<Arc<OnceLock<Receipt>>>,
    http: Option<Arc<OnceLock<Duration>>>,
    enqueued_at: Instant,
}

#[derive(Clone)]
pub(super) struct Queue(Arc<Mutex<Option<SyncSender<Write>>>>);

impl Queue {
    /// Revoke every cloned handle before joining, including handles held by views.
    pub(super) fn close(&self) {
        self.0.lock().unwrap().take();
    }
}

fn check_account(shared: &Shared) -> Result<(), Error> {
    if shared.reauth.load(Ordering::Acquire) {
        Err(Error::Auth(AuthError::Refresh))
    } else if shared.cancelled.load(Ordering::Acquire) {
        Err(Error::Unavailable)
    } else {
        Ok(())
    }
}

pub(super) fn start(
    shared: Arc<Shared>,
    reads: Sender<Command>,
) -> std::io::Result<(Queue, JoinHandle<()>)> {
    let (send, receive) = mpsc::sync_channel::<Write>(16);
    let worker = thread::Builder::new()
        .name("hex-slippy-write".into())
        .spawn(move || {
            for write in receive {
                let Write {
                    prepare,
                    cancelled,
                    followup,
                    answer,
                    receipt,
                    http,
                    enqueued_at,
                } = write;
                let started = Instant::now();
                let client = Client {
                    auth: &shared.auth,
                    member: &shared.member,
                    cancel: &shared.cancelled,
                    dispatch_cancel: cancelled.as_deref(),
                    tasks_mode: shared.tasks_mode,
                };
                let result = check_account(&shared)
                    .and_then(|()| prepare())
                    .and_then(|payload| {
                        dispatch(
                            &shared,
                            &client,
                            payload,
                            followup,
                            enqueued_at,
                            started,
                            http.as_deref(),
                        )
                    });
                let refresh_detail =
                    result.as_ref().is_ok_and(|sent| sent.reply) || followup || shared.tasks_mode;
                let result = result.map(|sent| {
                    if let Some(receipt) = receipt {
                        let _ = receipt.set(Receipt {
                            seq: sent.message_seq,
                            ts: sent.message_ts,
                        });
                    }
                    sent.task
                });
                if let Err(error) = result
                    && !should_stop(&shared)
                    && error != Error::Auth(AuthError::Cancelled)
                {
                    report(&shared, error);
                }
                if result != Err(Error::Auth(AuthError::Cancelled)) {
                    let _ = reads.send(Command::AfterWrite { refresh_detail });
                }
                let _ = answer.send(result);
                shared.wake_views();
            }
        })?;
    Ok((Queue(Arc::new(Mutex::new(Some(send)))), worker))
}

struct Sent {
    task: Task,
    message_ts: Option<String>,
    message_seq: Option<u64>,
    payload_bytes: u64,
    reply: bool,
}

fn dispatch(
    shared: &Shared,
    client: &Client,
    payload: SubmitPayload,
    followup: bool,
    enqueued_at: Instant,
    started: Instant,
    http: Option<&OnceLock<Duration>>,
) -> Result<Sent, Error> {
    let SubmitPayload {
        origin,
        text,
        files,
        destination,
        idempotency_key,
        encode_ms,
    } = payload;
    let target = match &destination {
        SubmitDestination::Explicit(ts) => Some(ts.clone()),
        SubmitDestination::Recent(Some(key)) => {
            let mut state = shared.state.lock().unwrap();
            let State {
                recent_threads,
                tasks,
                ..
            } = &mut *state;
            recent_threads.match_thread(key, tasks, Instant::now())
        }
        SubmitDestination::NewDraft(_)
        | SubmitDestination::Primary
        | SubmitDestination::Recent(None) => None,
    };
    let mut prev_reply_ts = target.as_ref().and_then(|ts| {
        let previous = last_reply_ts(&shared.state.lock().unwrap(), ts);
        previous.or_else(|| {
            shared
                .cache
                .detail(ts)
                .and_then(|d| last_assistant_ts(&d.messages))
        })
    });
    // Measure the client round trip separately from queue wait, attachment
    // staging and the UI update. Include failed submissions as well.
    let request = Instant::now();
    let record_http = || {
        if let Some(http) = http {
            let _ = http.set(request.elapsed());
        }
    };
    let create = || {
        check_account(shared)?;
        let created = if let SubmitDestination::NewDraft(id) = &destination {
            if !shared.state.lock().unwrap().threads_capable {
                return Err(Error::Unavailable);
            }
            client.create_thread(
                origin,
                &text,
                &files,
                idempotency_key.as_deref().unwrap_or(id),
            )
        } else {
            match idempotency_key.as_deref() {
                Some(key) => client.create_keyed(origin, &text, &files, key),
                None => client.create(origin, &text, &files),
            }
        };
        record_http();
        let created = created?;
        // A tasks-mode create may append to a long conversation. Its task
        // timestamp alone cannot identify which message owns these files.
        let message_ts = created
            .message_ts
            .or_else(|| (!client.tasks_mode).then(|| created.task.ts.clone()));
        Ok::<_, Error>(Sent {
            task: created.task,
            message_seq: created.message_seq,
            message_ts,
            payload_bytes: created.payload_bytes,
            reply: false,
        })
    };
    let sent = if let Some(ts) = target {
        check_account(shared)?;
        let include_origin = shared
            .state
            .lock()
            .unwrap()
            .threads_capable
            .then_some(origin);
        let response = match idempotency_key.as_deref() {
            Some(key) => client.reply_keyed(&ts, &text, &files, key, include_origin),
            None => client.reply(&ts, &text, &files),
        };
        record_http();
        match response {
            Ok(reply) => Sent {
                task: reply.task,
                message_seq: reply.message_seq,
                message_ts: Some(reply.message_ts),
                payload_bytes: reply.payload_bytes,
                reply: true,
            },
            Err(Error::Rejected(404 | 409))
                if matches!(destination, SubmitDestination::Recent(_)) =>
            {
                shared.state.lock().unwrap().recent_threads.remove(&ts);
                prev_reply_ts = None;
                create()?
            }
            Err(error) => return Err(error),
        }
    } else {
        create()?
    };
    check_account(shared)?;
    let task = &sent.task;
    shared
        .state
        .lock()
        .unwrap()
        .first_write_seq
        .get_or_insert(task.seq);
    shared.telemetry.lock().unwrap().record_ack(
        client.member,
        SubmissionAck {
            flow: if followup {
                Flow::Followup
            } else {
                submit_flow(origin)
            },
            origin: Some(TelemetryOrigin::from(if followup {
                task.origin
            } else {
                origin
            })),
            ts: task.ts.clone(),
            encode_ms,
            enqueued_at,
            started,
            payload_bytes: sent.payload_bytes,
            prev_reply_ts,
        },
    );
    if client.dispatch_cancel.is_some() || crate::slippy::visual_pack::is_context(&text) {
        shared
            .cache
            .stage_visual(task, sent.message_ts.as_deref(), &text, &files);
    } else if let Some(message_ts) = &sent.message_ts {
        for (index, file) in files
            .iter()
            .filter(|f| f.mime_type.starts_with("image/"))
            .enumerate()
        {
            shared.cache.stage(&task.ts, message_ts, index, &file.raw);
        }
    }
    shared.update(|state| {
        if let SubmitDestination::NewDraft(id) = &destination {
            state.promote(id, &task.ts);
        }
        if let SubmitDestination::Recent(Some(key)) = destination {
            state
                .recent_threads
                .record(&key, task.ts.clone(), Instant::now());
        }
        upsert(state, task.clone());
        let latest = &state.tasks[&task.ts];
        if client.dispatch_cancel.is_some() {
            // The list can advance before a visual POST returns. Keep its
            // newer status, but seed the message until detail catches up.
            state.visual_writes = state.visual_writes.wrapping_add(1);
        } else if latest.seq > task.seq {
            return;
        }
        if state
            .details
            .get(&task.ts)
            .is_some_and(|current| current.task.seq >= task.seq)
        {
            return;
        }
        let message_ts = sent.message_ts.clone().unwrap_or_else(|| {
            let micros = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros();
            format!("{}.{:06}", micros / 1_000_000, micros % 1_000_000)
        });
        seed_sent_message(
            &mut state.details,
            &mut state.detail,
            state.selection.as_deref(),
            latest,
            message_ts,
            text,
            !files.is_empty(),
        );
    });
    tracing::info!(target: "hex::slippy", ts = %task.ts, continued = sent.reply, files = files.len(), ms = started.elapsed().as_millis() as u64, "Slippy task submitted");
    Ok(sent)
}
