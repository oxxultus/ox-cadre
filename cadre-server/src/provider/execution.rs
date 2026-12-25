//! Own the worker, its concurrency permits, and its session through completion.
use super::*;
use tokio::sync::{OwnedRwLockReadGuard, OwnedSemaphorePermit};

impl Idle {
    fn matches(&self, job: &Job) -> bool {
        self.suggestions == job.suggestions
            && self.switches == job.switches
            && self.disabled_skills == job.disabled_skills
            && self.model == job.model
            && self.mode == job.mode
            && (!self.reasoning || job.reasoning.is_some())
    }
}

pub(super) struct Worker {
    job: Job,
    session: OwnedRwLockReadGuard<()>,
    slot: OwnedSemaphorePermit,
}

impl Worker {
    pub(super) fn prepare(
        app: &App,
        provider: &Provider,
        pool: &Pool,
        mut job: Job,
    ) -> Result<Self> {
        job.disabled_skills = app
            .settings
            .skills(&job.project, &job.switches["skills"])
            .1
            .into_values()
            .collect();
        ensure!(
            job.instance == provider.instance
                && provider.supports_mode(job.mode.id())
                && (!job.plan || provider.supports_interaction("plan"))
                && pool.setup.allows(&provider.models, &job.model),
            "Unavailable provider or model"
        );

        let session = provider.sessions.clone().try_read_owned()?;
        let slot = app.agent_slots.clone().try_acquire_owned()?;
        if let Some((old, _)) = &job.previous {
            ensure!(
                *old == provider.binding(&job, &pool.setup.epoch)?,
                "Provider binding changed"
            );
        }
        Ok(Self { job, session, slot })
    }

    pub(super) fn start(self, app: App, provider: &Provider, pool: &mut Pool, id: &str) {
        let Self {
            mut job,
            session,
            slot,
        } = self;
        job.suggestions &=
            app.settings.begin_prompt(&job.thread) && provider.driver != Driver::Codex;
        let (cancel, rx) = oneshot::channel();
        pool.running.insert(job.run.clone(), cancel);
        let cached = pool
            .idle
            .remove(id)
            .filter(|idle| idle.matches(&job))
            .map(|idle| idle.client);

        let run_id = job.run.clone();
        let job = Arc::new(job);
        let owner = app.clone();
        let work = job.clone();
        let (begin, started) = oneshot::channel();
        let worker = tokio::spawn(async move {
            let _lease = (session, slot);
            if started.await.is_ok() {
                run(owner, work, cached, rx).await
            }
        });
        pool.workers.retain(|_, worker| !worker.is_finished());
        pool.workers.insert(run_id, worker.abort_handle());
        // Finish the old session and its checkpoint before dispatching the next prompt.
        tokio::spawn(async move {
            let baseline = if app.git.as_ref().is_some_and(|git| git.checkpoints) {
                crate::git::checkpoint::before(&app, &job).await.ok()
            } else {
                None
            };
            let _ = begin.send(());
            let _ = worker.await;
            if let Some(base) = baseline {
                crate::git::checkpoint::after(app.clone(), job.clone(), base).await;
            }
            crate::requests::bridge::after(&app, &job).await;
            let _ = tokio::task::spawn_blocking(move || {
                let result = dispatch::resume_next(app.clone(), &job);
                let _ = turn::delegation::deliver_pending(&app);
                result
            })
            .await;
        });
    }
}

pub(super) async fn record(
    app: &App,
    job: &Arc<Job>,
    f: impl FnOnce(&rusqlite::Connection, &Job, &str) -> Result<Vec<crate::command::Event>>
    + Send
    + 'static,
) -> Result<()> {
    let app = app.clone();
    let job = job.clone();
    tokio::task::spawn_blocking(move || {
        app.store
            .commit_thread(&job.thread, None, |db, now| f(db, &job, now))
    })
    .await??;
    Ok(())
}

async fn open(app: &App, job: &Arc<Job>, cached: Option<CachedSession>) -> Result<LiveSession> {
    let cached = if let Some(client) = cached {
        client.lock().await.take()
    } else {
        None
    };
    let provider = find(app, &job.instance).context("Unknown ACP instance")?;
    let binding = provider.binding(job, &provider.lock()?.setup.epoch)?;
    let prior = job.previous.as_ref().map(|(_, id)| id.as_str());
    let plan = provider.mcp.plan(app, job)?;
    let server_revision = plan.revision;
    let mut session = if let Some(mut session) = cached
        && !matches!(&session.client, Session::Claude(c) if c.planning != job.plan)
        && session.server_revision == server_revision
        && (!job.structured || session.requests.is_some())
        && Some(session.client.id()) == prior
        && session.routes.current(&plan)
        && session.client.running()
        && provider.local_login_current().await?
        && !matches!(&session.client, Session::Codex(s) if !s.login_current().await)
    {
        session
    } else {
        let cwd = Path::new(&job.cwd);
        let mut session = provider
            .connect_for_prompt(cwd, false, job.suggestions)
            .await?;
        let (mut servers, routes) = plan.session().await?;
        let requests = if matches!(&session,Session::Acp(client) if !client.supports_http_mcp()) {
            ensure!(!job.structured, "Structured responses require HTTP MCP");
            None
        } else {
            crate::requests::Session::listen(app, &mut servers, job.structured).await?
        };
        if let Session::Claude(claude) = &mut session {
            claude.planning = job.plan;
            claude.disabled_skills = job.disabled_skills.clone();
        }
        let opened = session
            .open(
                cwd,
                &job.model,
                prior,
                &servers,
                &job.disabled_skills,
                job.mode,
            )
            .await;
        provider.observe(&session, &opened, false, &job.model)?;
        opened?;
        LiveSession {
            client: session,
            requests,
            routes,
            server_revision,
        }
    };
    if let Some((key, value)) = &job.reasoning {
        session.client.select_reasoning(key, value).await?;
    }
    let session_id = session.client.id().to_owned();
    let driver = provider.driver.name();
    let sign_ins = plan.pending();
    record(app, job, move |db, job, now| {
        turn::advance(
            db,
            &job.thread,
            &job.run,
            now,
            Progress::Started {
                binding: &binding,
                session: &session_id,
                driver,
                sign_ins: &sign_ins,
            },
        )
    })
    .await?;
    Ok(session)
}

fn request_input(
    app: App,
    job: Arc<Job>,
    request: PromptRequest,
    answer: oneshot::Sender<Decision>,
) -> Result<()> {
    let provider = find(&app, &job.instance).context("Missing ACP provider")?;
    let mut pool = provider.lock()?;
    ensure!(
        pool.running.contains_key(&job.run)
            && !pool.approvals.contains_key(&job.run)
            && !answer.is_closed(),
        "Inactive request"
    );
    let key = uuid::Uuid::new_v4().to_string();
    app.store.commit_thread(&job.thread, None, |db, now| {
        turn::approval::open(db, &job, now, &key, &request)
    })?;
    pool.approvals.insert(job.run.clone(), (key, answer));
    Ok(())
}

async fn stream(
    app: &App,
    job: &Arc<Job>,
    client: &mut Session,
    body: &mut String,
) -> Result<(End, bool)> {
    let mut commands = turn::output::Tracker::new(app, job);
    let result = drive(app, job, client, body, &mut commands).await?;
    if matches!(result, End::Complete | End::Planned)
        && let Session::Codex(codex) = client
    {
        for (id, info) in std::mem::take(&mut commands.apps) {
            // The prompt and app reads share one ordered Codex stdio channel.
            if timeout(
                Duration::from_secs(8),
                apps::capture(app, job, codex, id, info),
            )
            .await
            .is_err()
            {
                // A delayed reply cannot be mistaken for the next request on a resumed session.
                return Ok((result, false));
            }
        }
    }
    Ok((result, true))
}

async fn drive(
    app: &App,
    job: &Arc<Job>,
    client: &mut Session,
    body: &mut String,
    commands: &mut turn::output::Tracker<'_>,
) -> Result<End> {
    let (tx, mut rx) = mpsc::channel(8);
    let mut blocks = crate::assets::prompt(app, job, client.supports_images()).await?;
    if !matches!(client, Session::Codex(_)) {
        let cwd = std::path::PathBuf::from(&job.cwd);
        let claude = matches!(client, Session::Claude(_));
        let turn = job.clone();
        let extra = tokio::task::spawn_blocking(move || -> Result<String> {
            let mut extra = String::new();
            let name = turn
                .prompt
                .split_ascii_whitespace()
                .next()
                .and_then(|s| s.strip_prefix(['$', '/']));
            for skill in skills::discover(&cwd, claude)? {
                let key = required(&skill, "name")?;
                if turn
                    .disabled_skills
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(key))
                {
                    continue;
                }
                if skill["userInvocable"] != false
                    && (name == Some(key) || turn.requested_skills.iter().any(|s| s == key))
                {
                    let body = skills::load(&cwd, &skill)?;
                    ensure!(
                        extra.len() + body.len() <= 262144,
                        "Requested skills too large"
                    );
                    extra.push_str(&format!(
                        "Project skill {key} ({}):\n{body}\n",
                        required(&skill, "path")?
                    ));
                } else if skill["userInvocationOnly"] != true && extra.len() < 16384 {
                    extra.push_str(&format!(
                        "Available project skill {key} ({}): {}\n",
                        required(&skill, "path")?,
                        skill["description"].as_str().unwrap_or_default()
                    ));
                }
            }
            Ok(extra)
        })
        .await??;
        if !extra.is_empty() {
            blocks.insert(0, json!({"type":"text","text":extra}));
        }
    }
    let _control = if let Session::Claude(c) = client {
        Some(c.register(app, job)?)
    } else {
        None
    };
    if let Session::Codex(c) = client {
        let (tx, rx) = mpsc::channel(1);
        let provider = find(app, &job.instance).context("Missing provider")?;
        let mut pool = provider.lock()?;
        ensure!(pool.running.contains_key(&job.run), "Inactive run");
        pool.steering.insert(job.run.clone(), tx);
        c.set_steering(rx);
    }
    let claude = _control.is_some();
    let prompt = client.prompt(blocks, tx, job.plan, &job.app_context);
    tokio::pin!(prompt);
    let mut last = Instant::now();
    let mut committed = 0;
    let mut done = None;
    loop {
        // A prompt may send its final events and finish on the same poll.
        let event = if let Some(result) = done.take() {
            match rx.try_recv() {
                Ok(event) => {
                    done = Some(result);
                    event
                }
                Err(_) => return result,
            }
        } else {
            tokio::select! {
                result=&mut prompt=>{done=Some(result);continue}
                Some(event)=rx.recv()=>event,
            }
        };
        match event {
            PromptEvent::Steered { queued, accepted } => {
                record(app, job, move |db, job, now| {
                    turn::queue::steered(db, &job.thread, &job.run, &queued, now, accepted)
                })
                .await?;
            }
            PromptEvent::Subagent(child) => {
                record(app, job, move |db, job, now| {
                    turn::subagent::save(db, job, now, child, claude)
                })
                .await?
            }
            PromptEvent::Plan(plan) => {
                record(app, job, move |db, job, now| {
                    turn::plan::save(db, job, now, plan)
                })
                .await?
            }
            PromptEvent::Activity(event) => commands.activity(event).await?,
            PromptEvent::Command(event) => commands.update(event).await?,
            PromptEvent::Usage(usage) => crate::diagnostics::usage::record(app, job, usage).await,
            PromptEvent::Request(request, answer) => {
                ensure!(done.is_none(), "Unanswered request");
                let owner = app.clone();
                let current = job.clone();
                tokio::task::spawn_blocking(move || request_input(owner, current, request, answer))
                    .await??;
            }
            PromptEvent::Text(chunk) => {
                ensure!(body.len() + chunk.len() <= 256 * 1024, "Reply too large");
                body.push_str(&chunk);
                // T3 v2 clients can consume full item updates. Coalesce short token bursts.
                if committed == 0
                    || last.elapsed() >= Duration::from_millis(100)
                        && (body.len() - committed >= committed / 32
                            || last.elapsed() >= Duration::from_secs(1))
                {
                    let text = body.clone();
                    record(app, job, move |db, job, now| {
                        turn::advance(db, &job.thread, &job.run, now, Progress::Text(&text))
                    })
                    .await?;
                    committed = body.len();
                    last = Instant::now();
                }
            }
        }
    }
}

async fn run(
    app: App,
    job: Arc<Job>,
    cached: Option<CachedSession>,
    mut stop: oneshot::Receiver<()>,
) {
    let startup = tokio::select! {
        _=&mut stop=>return,
        result=timeout(Duration::from_secs(45),open(&app,&job,cached))=>result,
    };
    let mut text = String::new();
    let mut idle = None;
    let outcome = if let Ok(Ok(mut session)) = startup {
        if let Some(asks) = &session.requests {
            asks.begin(&job)
        }
        let result = tokio::select! {
            _=&mut stop=>{session.client.cancel().await;return;},
            result=timeout(Duration::from_secs(600),stream(&app,&job,&mut session.client,&mut text))=>result,
        };
        if let Some(asks) = &session.requests {
            asks.end()
        }
        match result {
            Ok(Ok((End::Planned, reuse))) => {
                idle = reuse.then_some(session);
                Ok(End::Planned)
            }
            Ok(Ok((End::Complete, reuse))) if !text.is_empty() => {
                idle = reuse.then_some(session);
                Ok(End::Complete)
            }
            Ok(Ok((End::Cancelled, _))) => Ok(End::Cancelled),
            Ok(Ok((End::Complete, _))) => Err("The agent returned no text."),
            Ok(Err(_)) => Err("The agent stopped before completing the response."),
            Err(_) => {
                session.client.cancel().await;
                Err("The agent response timed out.")
            }
        }
    } else {
        Err("Could not start the configured provider session or select its model.")
    };
    let saved = tokio::task::spawn_blocking(move || finish(app, job, outcome, text, idle)).await;
    if !matches!(saved, Ok(Ok(()))) {
        eprintln!(
            "Could not persist ACP completion. The unfinished run will be interrupted on restart."
        );
    }
}

fn finish(
    app: App,
    job: Arc<Job>,
    outcome: Result<End, &'static str>,
    text: String,
    idle: Option<LiveSession>,
) -> Result<()> {
    let provider = find(&app, &job.instance).context("Missing ACP provider")?;
    let mut pool = provider.lock()?;
    pool.steering.remove(&job.run);
    pool.approvals.remove(&job.run);
    if pool.running.remove(&job.run).is_none() {
        return Ok(());
    }
    app.store.commit_thread(&job.thread, None, |db, now| {
        let progress = match outcome {
            Ok(End::Complete | End::Planned) => Progress::Completed(&text),
            Ok(End::Cancelled) => Progress::Interrupted,
            Err(message) => Progress::Failed(message),
        };
        turn::advance(db, &job.thread, &job.run, now, progress)
    })?;
    if let Some(mut client) = idle {
        if let Session::Acp(acp) = &mut client.client
            && let Some(text) = acp.take_suggestion()
        {
            app.settings.suggest(&job, &text);
        }
        if pool.idle.len() >= 4
            && let Some(oldest) = pool
                .idle
                .iter()
                .min_by_key(|(_, idle)| idle.since)
                .map(|(key, _)| key.clone())
        {
            pool.idle.remove(&oldest);
        }
        let since = Instant::now();
        let thread = job.thread.clone();
        pool.idle.insert(
            thread.clone(),
            Idle {
                supports_load: client.client.supports_load(),
                client: Arc::new(tokio::sync::Mutex::new(Some(client))),
                since,
                switches: job.switches.clone(),
                disabled_skills: job.disabled_skills.clone(),
                model: job.model.clone(),
                mode: job.mode,
                reasoning: job.reasoning.is_some(),
                suggestions: job.suggestions,
            },
        );
        let weak = Arc::downgrade(&app);
        let instance = job.instance.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(300)).await;
            if let Some(app) = weak.upgrade()
                && let Some(provider) = find(&app, &instance)
                && let Ok(mut pool) = provider.pool.lock()
                && pool
                    .idle
                    .get(&thread)
                    .is_some_and(|idle| idle.since == since)
            {
                pool.idle.remove(&thread);
            }
        });
    }
    Ok(())
}
