//! Request-owned generation. PostgreSQL fences all emitted text; no detached LLM task.
use crate::{ApiError, authenticated_account_id};
use axum::{
    extract::{Extension, Path, State},
    http::header,
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
};
use blinko_core::{
    AppError, AppResult, RequestContext,
    application::{ai::AiService, conversations::build_conversation_request_with_budget},
    domain::{
        ai::{AiError, AiFinishReason, AiProviderEvent},
        conversations::*,
    },
    ports::{ai::AiProviderStream, conversations::ConversationRepository},
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::VecDeque, convert::Infallible, future::Future, pin::Pin, sync::Arc, time::Duration,
};
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;
// Bound waits even when an established database connection stops responding.
async fn history_wait<T>(
    deadline: Instant,
    operation: impl Future<Output = AppResult<T>>,
) -> AppResult<T> {
    tokio::time::timeout_at(
        deadline.min(Instant::now() + Duration::from_millis(500)),
        operation,
    )
    .await
    .map_err(|_| AppError::unavailable("AI history", "AI history timed out"))?
}
enum SetupError {
    ConfigurationChanged,
    App(AppError),
    Provider(AiError),
}
impl From<AppError> for SetupError {
    fn from(e: AppError) -> Self {
        Self::App(e)
    }
}
impl From<AiError> for SetupError {
    fn from(e: AiError) -> Self {
        Self::Provider(e)
    }
}
type Setup = Pin<Box<dyn Future<Output = Result<Prepared, SetupError>> + Send>>;
struct Prepared {
    source: Option<AiProviderStream>,
    events: VecDeque<(&'static str, Value)>,
    empty: bool,
}
struct Guard {
    repo: Arc<dyn ConversationRepository>,
    lease: RunLease,
    armed: bool,
}
impl Drop for Guard {
    fn drop(&mut self) {
        if self.armed {
            let repo = self.repo.clone();
            let lease = self.lease.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(2),
                        repo.finish(
                            &lease,
                            RunOutcome {
                                status: RunStatus::Cancelled,
                                error: None,
                                usage: None,
                                finish_reason: None,
                            },
                        ),
                    )
                    .await;
                });
            }
        }
    }
}
struct RunStream {
    guard: Guard,
    owner: i64,
    setup: Option<Setup>,
    source: Option<AiProviderStream>,
    events: VecDeque<(&'static str, Value)>,
    pending: VecDeque<(&'static str, String)>,
    usage: Option<Value>,
    terminal: bool,
    empty: bool,
    deadline: Instant,
    check: Instant,
}
fn event(name: &str, v: Value) -> Result<Event, Infallible> {
    Ok(Event::default().event(name).data(v.to_string()))
}
pub(super) async fn stream_run(
    State(state): State<super::ConversationState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let super::ConversationState {
        repository: repo,
        database,
    } = state;
    let owner = authenticated_account_id(&ctx)?;
    let run = repo.get_run(owner, id).await?;
    let lease = repo.claim(owner, id).await?;
    let setup = Box::pin(prepare(
        repo.clone(),
        database.clone(),
        owner,
        run.clone(),
        lease.clone(),
        ctx.request_id,
    ));
    let state = RunStream {
        guard: Guard {
            repo,
            lease,
            armed: true,
        },
        owner,
        setup: Some(setup),
        source: None,
        events: VecDeque::from([(
            "start",
            json!({"request_id":ctx.request_id,"run_id":id,"conversation_id":run.conversation_id,"message_id":run.assistant_message_id,"selection":run.selection}),
        )]),
        pending: VecDeque::new(),
        usage: None,
        terminal: false,
        empty: false,
        deadline: Instant::now() + Duration::from_secs(300),
        check: Instant::now(),
    };
    let output = stream::unfold(state, |mut state| async move {
        state.next().await.map(|e| (e, state))
    });
    Ok((
        [
            (header::CACHE_CONTROL, "no-store, no-transform"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Sse::new(output).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))),
    )
        .into_response())
}
async fn prepare(
    repo: Arc<dyn ConversationRepository>,
    database: crate::database_handle::DatabaseHandle,
    owner: i64,
    run: StoredRun,
    lease: RunLease,
    request_id: Uuid,
) -> Result<Prepared, SetupError> {
    let input = repo.input(owner, run.id).await?;
    let conversation = repo.get(owner, run.conversation_id).await?;
    let saved = database.load_catalog().await?;
    let expected = run
        .selection
        .as_ref()
        .ok_or(SetupError::ConfigurationChanged)?;
    if expected.configuration_revision != Some(saved.definition.revision) {
        return Err(SetupError::ConfigurationChanged);
    }
    let feature = match conversation.mode {
        ConversationMode::Chat => blinko_core::domain::ai_catalog::AiFeature::Chat,
        ConversationMode::Notes => blinko_core::domain::ai_catalog::AiFeature::Notes,
        ConversationMode::Agent => {
            return Err(blinko_core::AppError::NotFound("AI conversation not found".into()).into());
        }
    };
    let resolved = blinko_infra::ai::catalog::resolve(&saved, feature, expected.model_id)?;
    if &resolved.selection != expected {
        return Err(SetupError::ConfigurationChanged);
    }
    let model_budget = resolved.selection.budget;
    let config = resolved.provider;
    let mut messages = Vec::new();
    let mut cursor = None;
    loop {
        let page = repo.messages(owner, conversation.id, cursor, 100).await?;
        messages.extend(page.items);
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let mut history = Vec::new();
    for pair in messages.as_chunks::<2>().0 {
        if pair[0].run_id == run.id {
            continue;
        }
        if pair[0].role == "user" && pair[1].role == "assistant" {
            history.push(HistoryTurn {
                question: pair[0].content.clone(),
                answer: pair[1].content.clone(),
                complete: pair[1].status == RunStatus::Completed,
            });
        }
    }
    let sources = if conversation.mode == ConversationMode::Notes {
        crate::rag::retrieve_owned(
            &database,
            owner,
            &input.text,
            input.parameters.top_k.unwrap_or(6),
        )
        .await
        .map_err(|_| {
            AppError::unavailable(
                "AI retrieval",
                "Unable to retrieve your notes; check the index settings.",
            )
        })?
        .1
    } else {
        vec![]
    };
    let sources: Vec<ConversationSource> = sources
        .iter()
        .map(|s| ConversationSource {
            note_id: s.note_id,
            chunk_index: s.chunk_index,
            citation: s.citation(),
            content: s.content.clone(),
            distance: s.distance,
        })
        .collect();
    repo.set_sources(&lease, sources.clone()).await?;
    let mut events = VecDeque::new();
    if conversation.mode == ConversationMode::Notes {
        events.push_back(("sources", json!({"sources":sources})));
    }
    if conversation.mode == ConversationMode::Notes && sources.is_empty() {
        return Ok(Prepared {
            source: None,
            events,
            empty: true,
        });
    }
    let core_sources = sources
        .into_iter()
        .map(|s| blinko_core::domain::rag::RagSource {
            note_id: s.note_id,
            chunk_index: s.chunk_index,
            content: s.content,
            distance: s.distance,
        })
        .collect::<Vec<_>>();
    let mut prepared = build_conversation_request_with_budget(
        config.model.clone(),
        conversation.mode,
        &history,
        &input.text,
        &core_sources,
        input.parameters,
        model_budget,
    )?;
    prepared.request.request_id = Some(request_id);
    events.push_back(("context", json!({"trimmed":prepared.context_trimmed})));
    let source = AiService::new(Arc::new(config.provider()?))
        .stream(prepared.request)
        .await?;
    Ok(Prepared {
        source: Some(source),
        events,
        empty: false,
    })
}
impl RunStream {
    async fn end(
        &mut self,
        status: RunStatus,
        reason: Option<String>,
        error: Option<String>,
    ) -> (&'static str, Value) {
        self.source = None;
        self.setup = None;
        self.pending.clear();
        self.terminal = true;
        let result = history_wait(
            Instant::now() + Duration::from_millis(500),
            self.guard.repo.finish(
                &self.guard.lease,
                RunOutcome {
                    status,
                    error: error.clone(),
                    usage: self.usage.clone(),
                    finish_reason: reason.clone(),
                },
            ),
        )
        .await;
        if result.is_ok() {
            self.guard.armed = false;
            return if status == RunStatus::Failed {
                (
                    "error",
                    json!({"code":"generation_failed","message":error.unwrap_or_else(||"AI generation failed".into()),"retry_after_ms":null}),
                )
            } else {
                ("done", json!({"status":status,"finish_reason":reason}))
            };
        }
        if let Ok(run) = history_wait(
            Instant::now() + Duration::from_millis(500),
            self.guard.repo.get_run(self.owner, self.guard.lease.run_id),
        )
        .await
            && !run.status.is_running()
        {
            self.guard.armed = false;
            return ("done", json!({"status":run.status,"finish_reason":null}));
        }
        (
            "error",
            json!({"code":"history_unavailable","message":"AI history could not be saved; generation stopped.","retry_after_ms":null}),
        )
    }
    async fn fail_provider(&mut self, e: AiError) -> Result<Event, Infallible> {
        let wire = crate::ai::error_event(e.clone());
        let (n, v) = self.end(RunStatus::Failed, None, Some(e.to_string())).await;
        if n == "error" && v["code"] == "generation_failed" {
            Ok(wire)
        } else {
            event(n, v)
        }
    }
    async fn next(&mut self) -> Option<Result<Event, Infallible>> {
        loop {
            if let Some((name, value)) = self.events.pop_front() {
                return Some(event(name, value));
            }
            if self.terminal {
                return None;
            }
            if Instant::now() >= self.deadline {
                let (n, v) = self
                    .end(
                        RunStatus::Failed,
                        None,
                        Some("AI generation timed out".into()),
                    )
                    .await;
                return Some(event(n, v));
            }
            if Instant::now() >= self.check {
                self.check = Instant::now() + Duration::from_millis(900);
                match history_wait(self.deadline, self.guard.repo.heartbeat(&self.guard.lease))
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        let (n, v) = self.end(RunStatus::Cancelled, None, None).await;
                        return Some(event(n, v));
                    }
                    Err(_) => {
                        let (n, v) = self
                            .end(
                                RunStatus::Failed,
                                None,
                                Some("AI history unavailable".into()),
                            )
                            .await;
                        return Some(event(n, v));
                    }
                }
            }
            if let Some((name, text)) = self.pending.pop_front() {
                let (t, r) = if name == "delta" {
                    (text.as_str(), "")
                } else {
                    ("", text.as_str())
                };
                if history_wait(
                    self.deadline,
                    self.guard.repo.checkpoint(&self.guard.lease, t, r),
                )
                .await
                .is_err()
                {
                    let (n, v) = self
                        .end(
                            RunStatus::Failed,
                            None,
                            Some("AI output could not be saved or exceeded its limit".into()),
                        )
                        .await;
                    return Some(event(n, v));
                }
                return Some(event(name, json!({"text":text})));
            }
            if self.empty {
                self.empty = false;
                self.pending.push_back((
                    "delta",
                    "No matching notes are available in your current index.".into(),
                ));
                continue;
            }
            if self.setup.is_some() {
                let ready = tokio::select! {r=self.setup.as_mut().expect("setup")=>Some(r),_=sleep_until(self.check)=>None};
                if let Some(result) = ready {
                    self.setup = None;
                    match result {
                        Ok(p) => {
                            self.source = p.source;
                            self.events.extend(p.events);
                            self.empty = p.empty;
                            if self.empty {
                                self.events
                                    .push_front(("stage", json!({"stage":"retrieved"})));
                            }
                        }
                        Err(SetupError::ConfigurationChanged) => {
                            let (name, mut value) = self
                                .end(
                                    RunStatus::Failed,
                                    None,
                                    Some("configuration_changed".into()),
                                )
                                .await;
                            if name == "error" && value["code"] == "generation_failed" {
                                value = json!({"code":"configuration_changed","message":"AI configuration changed; send a new request.","retry_after_ms":null});
                            }
                            return Some(event(name, value));
                        }
                        Err(SetupError::Provider(e)) => return Some(self.fail_provider(e).await),
                        Err(SetupError::App(e)) => {
                            let (n, v) =
                                self.end(RunStatus::Failed, None, Some(e.to_string())).await;
                            return Some(event(n, v));
                        }
                    }
                }
                continue;
            }
            if self.source.is_none() {
                let (n, v) = self
                    .end(RunStatus::Completed, Some("stop".into()), None)
                    .await;
                return Some(event(n, v));
            }
            let item = tokio::select! {r=self.source.as_mut().expect("source").next()=>Some(r),_=sleep_until(self.check)=>None};
            match item {
                None => continue,
                Some(Some(Ok(AiProviderEvent::TextDelta { text }))) => self.split("delta", text),
                Some(Some(Ok(AiProviderEvent::ReasoningDelta { text }))) => {
                    self.split("reasoning", text)
                }
                Some(Some(Ok(AiProviderEvent::Usage(u)))) => {
                    let v = json!({"input_tokens":u.input_tokens,"output_tokens":u.output_tokens,"total_tokens":u.total_tokens});
                    self.usage = Some(v.clone());
                    return Some(event("usage", v));
                }
                Some(Some(Ok(AiProviderEvent::Done { finish_reason }))) => {
                    let r = match finish_reason {
                        AiFinishReason::Stop => "stop",
                        AiFinishReason::Length => "length",
                        AiFinishReason::ContentFiltered => "content_filter",
                        _ => "other",
                    };
                    let (n, v) = self.end(RunStatus::Completed, Some(r.into()), None).await;
                    return Some(event(n, v));
                }
                Some(Some(Err(e))) => return Some(self.fail_provider(e).await),
                Some(None) | Some(Some(Ok(_))) => {
                    let (n, v) = self
                        .end(
                            RunStatus::Failed,
                            None,
                            Some("AI provider returned an incomplete stream".into()),
                        )
                        .await;
                    return Some(event(n, v));
                }
            }
        }
    }
    fn split(&mut self, name: &'static str, text: String) {
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let mut n = rest.len().min(4096);
            while !rest.is_char_boundary(n) {
                n -= 1;
            }
            self.pending.push_back((name, rest[..n].to_owned()));
            rest = &rest[n..];
        }
    }
}
