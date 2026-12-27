//! Shared retry, recovery and WebSocket-to-HTTP fallback for Responses requests.

use std::time::Duration;

use crate::client::ModelClientSession;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use crate::util::fixed_retry_delay;
use chrono::DurationRound;
use chrono::TimeDelta;
use chrono::Utc;
use codex_analytics::CompactionPhase;
use crate::session::step_context::StepContext;
use codex_client::RetryOperation;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrKind;
use codex_protocol::error::CodexErrorDetails;
use tracing::debug;

const ROUTE_RECOVERY_RETRY_THRESHOLD: u64 = 3;
/// Consecutive failed WebSocket attempts of one request before the session locks onto HTTP.
const WEBSOCKET_HTTP_FALLBACK_THRESHOLD: u64 = 3;
use codex_protocol::protocol::ErrorEvent;
use http::StatusCode;

#[derive(Debug, Clone, Copy)]
pub(crate) enum ResponsesStreamRequest {
    Sampling,
LocalCompaction(CompactionPhase),
RemoteCompactionV2(CompactionPhase),
}

pub(crate) fn terminal_error_event(err: &CodexErr, message_prefix: Option<String>) -> ErrorEvent {
    let mut error_event = err.to_error_event(message_prefix);
    if let CodexErrorDetails::RetryLimit(limit) = err.details()
        && limit.status == StatusCode::TOO_MANY_REQUESTS
    {
        // This message is replayed on resume, so keep the deadline independent of display time.
        if let Some(delay) = err.server_retry_delay().filter(|delay| !delay.is_zero())
            && let Ok(delay) = TimeDelta::from_std(delay)
            && let Some(deadline) = Utc::now().checked_add_signed(delay)
            && let Ok(deadline) = deadline.duration_round_up(TimeDelta::seconds(1))
        {
            let retry_at = deadline.format("%Y-%m-%d %H:%M:%S UTC");
            error_event
                .message
                .push_str(&format!(". Try again at {retry_at}."));
        } else {
            error_event.message.push_str(
                ". Try again later. If this keeps happening, check your provider's rate limits.",
            );
        }
    }
    error_event
}

/// 本地结算或预算失败不能靠重发修复；远端请求错误仍按 local3 重试规则处理。
pub(crate) fn is_terminal_sampling_outcome(error: &CodexErr) -> bool {
    !error.is_response_failed() && matches!(
        error.details(),
        CodexErrorDetails::UsageAccountingFailed(_)
            | CodexErrorDetails::SessionBudgetExceeded
    )
}

pub(crate) struct ResponsesStreamRetryState {
    pub(crate) retries: u64,
    display_retries: u64,
    websocket_failures: u64,
    compaction_size_failures: u64,
}

impl Default for ResponsesStreamRetryState {
    fn default() -> Self {
        Self {
            retries: 0,
            display_retries: 0,
            websocket_failures: 0,
            compaction_size_failures: 0,
        }
    }
}

impl ResponsesStreamRetryState {
    pub(crate) fn observe_image_failure(&mut self, err: &CodexErr) -> bool {
        if err.requires_http_fallback() {
            return false;
        }
        if !is_request_size_error(err) {
            self.compaction_size_failures = 0;
            return false;
        }
        self.compaction_size_failures += 1;
        if self.compaction_size_failures == 3 {
            self.compaction_size_failures = 0;
            true
        } else {
            false
        }
    }

    /// Decide image recovery before the shared retry wait. The returned tier must
    /// also be applied to the compaction caller's snapshot so stale images are never resent.
    pub(crate) async fn prepare_compaction_retry(
        &mut self,
        max_retries: u64,
        err: &CodexErr,
        sess: &Session,
        turn_context: &TurnContext,
    ) -> Option<codex_history::ImagesShrunkItem> {
        let image_round_due = self.observe_image_failure(err);
        if self.retries >= max_retries || matches!(err.details(),
            CodexErrorDetails::Interrupted | CodexErrorDetails::TurnAborted
                | CodexErrorDetails::SessionBudgetExceeded | CodexErrorDetails::ContextWindowExceeded) {
            return None;
        }
        if matches!(err.details(), CodexErrorDetails::Stream(message)
            if message == crate::client::PROVIDER_RUNTIME_REFRESHED) {
            return None;
        }
        if image_round_due {
            if let Some(report) = sess.apply_context_overflow_image_ladder(turn_context,
                err.image_recovery_hint() == Some(codex_protocol::error::ImageRecoveryHint::Dimensions)).await {
                sess.notify_stream_error(turn_context, report.message, CodexErr::ContextWindowExceeded).await;
                return Some(report.record);
            }
        }
        None
    }
}

/// Context-window overflow or HTTP 413: rebuilding the request with smaller images can help.
pub(crate) fn is_request_size_error(err: &CodexErr) -> bool {
    !is_websocket_message_too_big(err)
        && (err.is_response_failed() || err.image_recovery_hint().is_some()
            || err.http_status_code_value() == Some(413))
}

/// The server closed the WebSocket because one message exceeded its size limit.
fn is_websocket_message_too_big(err: &CodexErr) -> bool {
    matches!(err.details(), CodexErrorDetails::Stream(message)
        if message.contains("(close code: 1009)"))
}

/// Server retry advice retained after stream retries are exhausted. The turn ID
/// prevents a reused Guardian session from applying advice from an earlier review.
pub(crate) struct ExhaustedResponseRetry {
    pub(crate) turn_id: String,
    pub(crate) retry_at: Option<tokio::time::Instant>,
}

/// Returns `Ok(())` when the caller should retry the request loop, or the original error when
/// it is terminal or the retry budget is exhausted.
#[tracing::instrument(level = "trace", skip_all, fields(request = ?request))]
pub(crate) async fn handle_response_stream_error(
    retry_state: &mut ResponsesStreamRetryState,
    err: CodexErr,
    client_session: &mut ModelClientSession,
    sess: &Session,
    step_context: &StepContext,
    request: ResponsesStreamRequest,
) -> Result<(), CodexErr> {
    let turn_context = &step_context.turn;
    let max_retries = turn_context.provider.info().stream_retry_budget().unwrap_or(u64::MAX);
let operation = match request {
    ResponsesStreamRequest::Sampling => RetryOperation::Sampling,
ResponsesStreamRequest::LocalCompaction(_) => RetryOperation::LocalCompaction,
ResponsesStreamRequest::RemoteCompactionV2(_) => RetryOperation::RemoteCompactionV2,
    };
    let mut runtime = sess.services.model_client.provider_runtime_receiver();
    if is_terminal_sampling_outcome(&err) {
        return Err(err);
}
if matches!(err.details(), CodexErrorDetails::Stream(message)
    if message == crate::client::PROVIDER_RUNTIME_REFRESHED) {
client_session.reset_retry_websocket_connection();
return Ok(());
    }
// The peer's advertised limit rejected no upload: choose HTTP without
// spending a retry, waiting, reporting failure, or changing image counters.
if err.requires_http_fallback() {
    client_session.try_switch_fallback_transport();
        return Ok(());
    }
    let retry_at = err.retry_after().map(|advice| advice.deadline())
        .unwrap_or_else(|| tokio::time::Instant::now() + fixed_retry_delay());
    let delay = retry_at.saturating_duration_since(tokio::time::Instant::now());
    if matches!(
        err.details(),
        CodexErrorDetails::Interrupted
            | CodexErrorDetails::TurnAborted
            | CodexErrorDetails::SessionBudgetExceeded
            | CodexErrorDetails::ContextWindowExceeded
    ) {
        return Err(err);
    }

    // Retire a failed socket; the fallback check below decides the next transport.
    let attempt_used_websocket = client_session.responses_websocket_enabled();
    client_session.reset_retry_websocket_connection();

    if retry_state.retries < max_retries {
retry_state.retries = retry_state.retries.saturating_add(1);
let retry_count = retry_state.retries;
retry_state.display_retries = retry_state.display_retries.saturating_add(1);
maybe_activate_route_recovery(client_session, retry_state.display_retries);
let mut switched_to_http = false;
if attempt_used_websocket {
    retry_state.websocket_failures = retry_state.websocket_failures.saturating_add(1);
let message_too_big = is_websocket_message_too_big(&err);
// Resending an oversized message over WS cannot succeed; repeated failures fall back
// too. Either way the session stays on HTTP until a new session starts.
if (message_too_big
    || retry_state.websocket_failures >= WEBSOCKET_HTTP_FALLBACK_THRESHOLD)
&& client_session.try_switch_fallback_transport()
            {
    switched_to_http = true;
debug!(
    turn_id = %turn_context.sub_id,
message_too_big,
websocket_failures = retry_state.websocket_failures,
"Responses WebSocket failed; using HTTP for the rest of this session",
                );
            }
        }
        log_retry(
            request,
            turn_context,
            &err,
            retry_state.display_retries,
            max_retries,
            delay,
        );
        let mut message = retry_status_message(&err, retry_state.display_retries);
        if switched_to_http {
            message.push_str("; switched to HTTP for this session");
        }
        sess.notify_stream_error(
            turn_context,
            message,
            err,
        )
        .await;
        codex_client::record_retry!(retry_count, delay, operation);
        tokio::select! {
            _ = tokio::time::sleep_until(retry_at) => {},
            _ = runtime.changed() => {},
        }
        return Ok(());
    }

    sess.services
        .thread_extension_data
        .insert(ExhaustedResponseRetry {
            turn_id: turn_context.sub_id.clone(),
            retry_at: Some(retry_at),
        });
    Err(err)
}

fn maybe_activate_route_recovery(client_session: &mut ModelClientSession, retry_count: u64) {
    if retry_count > 0 && retry_count % ROUTE_RECOVERY_RETRY_THRESHOLD == 0 {
    client_session.activate_retry_route_recovery();
    }
}

fn retry_status_message(_err: &CodexErr, retry_count: u64) -> String {
    format!("Reconnecting... {retry_count} (auto retry)")
}

fn log_retry(
    request: ResponsesStreamRequest,
    turn_context: &TurnContext,
    err: &CodexErr,
    retries: u64,
    max_retries: u64,
    delay: Duration,
) {
match request {
    ResponsesStreamRequest::Sampling => {
    debug!(
    turn_id = %turn_context.sub_id,
retries,
max_retries,
sampling_error = %err,
delay_ms = delay.as_millis() as u64,
"stream disconnected - retrying sampling request",
            );
        }
ResponsesStreamRequest::LocalCompaction(_) | ResponsesStreamRequest::RemoteCompactionV2(_) => {
    debug!(
    turn_id = %turn_context.sub_id,
retries,
max_retries,
compact_error = %err,
delay_ms = delay.as_millis() as u64,
request = ?request,
"compaction stream failed; retrying request after delay"
            );
        }
    }
}

#[cfg(test)]
#[path = "responses_retry_tests.rs"]
mod tests;
