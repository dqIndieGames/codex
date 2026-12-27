use super::ResponsesStreamRequest;
use super::ResponsesStreamRetryState;
use super::handle_response_stream_error;
use super::log_retry;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::session::tests::make_session_and_context_with_auth_and_config_and_rx;
use codex_login::CodexAuth;
use codex_analytics::CompactionPhase;
use codex_http_client::RetryAfter;
use codex_protocol::error::CodexErr;
use codex_protocol::error::RetryLimitReachedError;
use codex_protocol::error::UnexpectedResponseError;
use http::StatusCode;
use std::sync::Arc;
use std::time::Duration;
use tracing_test::internal::MockWriter;

// Product contract: local3 checklist 3.4, the third consecutive WS failure locks the session onto
// HTTP even with an unlimited budget; official sticky state stays intact.
#[tokio::test(start_paused = true)]
async fn websocket_recovery_falls_back_to_http_for_sampling_and_both_compaction_paths() {
    for official in [true, false] {
        for request in [
            ResponsesStreamRequest::Sampling,
            ResponsesStreamRequest::LocalCompaction(CompactionPhase::PreTurn),
            ResponsesStreamRequest::RemoteCompactionV2(CompactionPhase::PreTurn),
        ] {
            let (session, context, _events) = make_session_and_context_with_auth_and_config_and_rx(
                CodexAuth::from_api_key("fixture-key"),
                Vec::new(),
                |config| {
                    config.model_provider.base_url = Some(if official {
                        "https://chatgpt.com/backend-api/codex".to_string()
                    } else {
                        "http://127.0.0.1:1/v1".to_string()
                    });
                    config.model_provider.supports_websockets = true;
                },
            )
            .await;
            let context = StepContext::for_test(context);
            let mut client = session.services.model_client.new_session();
            // This fixture models an already resolved, failed Responses request.
            client.set_resolved_responses_route(
                context.turn.provider.info().base_url.as_deref().unwrap(),
            );
            client
                .turn_state()
                .set("sticky-fixture".to_string())
                .unwrap();
            let mut state = ResponsesStreamRetryState::default();
            for attempt in 1..=6 {
                let start = tokio::time::Instant::now();
                handle_response_stream_error(
                    &mut state,
                    CodexErr::Stream("websocket closed before completion".to_string()),
                    &mut client,
                    &session,
            &context,
                    request,
                )
                .await
                .unwrap();
                assert_eq!(
                    state.display_retries, attempt,
                    "recovery must not reset visible retries"
                );
                assert_eq!(
                    session.services.model_client.responses_websocket_enabled(),
                    attempt < 3,
                    "checklist 3.4: three consecutive WS failures switch the session to HTTP",
                );
                assert!(start.elapsed() >= Duration::from_secs(10));
                if official {
                    assert_eq!(
                        client.turn_state().get().map(String::as_str),
                        Some("sticky-fixture")
                    );
                } else if attempt >= 3 {
                    assert!(client.turn_state().get().is_none());
                }
            }
        }
    }
}

// Product contract: local3 checklist 3.4, a WS 1009 switches to HTTP without another WS attempt.
#[tokio::test(start_paused = true)]
async fn websocket_message_too_big_switches_session_to_http() {
    let (session, context, _events) = make_session_and_context_with_auth_and_config_and_rx(
        CodexAuth::from_api_key("fixture-key"),
        Vec::new(),
        |config| {
            config.model_provider.supports_websockets = true;
        },
    )
    .await;
    let context = StepContext::for_test(context);
    let mut client = session.services.model_client.new_session();
    let mut state = ResponsesStreamRetryState::default();
    handle_response_stream_error(
        &mut state,
        CodexErr::Stream(
            "websocket closed by server before response.completed (close code: 1009)".to_string(),
        ),
        &mut client,
        &session,
            &context,
        ResponsesStreamRequest::Sampling,
    )
    .await
    .unwrap();
    assert!(!session.services.model_client.responses_websocket_enabled());
}

#[tokio::test(start_paused = true)]
async fn websocket_recovery_keeps_cancellation_terminal() {
    let (session, context) = make_session_and_context().await;
    let context = StepContext::for_test(Arc::new(context));
    let mut client = session.services.model_client.new_session();
    let mut state = ResponsesStreamRetryState::default();
    for error in [
        CodexErr::Interrupted,
        CodexErr::TurnAborted,
        CodexErr::SessionBudgetExceeded,
    ] {
        let result = handle_response_stream_error(
            &mut state,
            error,
            &mut client,
            &session,
            &context,
            ResponsesStreamRequest::RemoteCompactionV2(CompactionPhase::PreTurn),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(
            state.display_retries, 0,
            "cancellation must not schedule another retry"
        );
    }
}

#[test_case::test_case(ResponsesStreamRequest::Sampling; "sampling")]
#[test_case::test_case(ResponsesStreamRequest::LocalCompaction(CompactionPhase::PreTurn); "local compaction")]
#[tokio::test]
async fn sampling_retry_does_not_warn_on_intermediate_stream_error(request: ResponsesStreamRequest) {
    let (_session, turn_context) = make_session_and_context().await;
    let buffer: &'static std::sync::Mutex<Vec<u8>> =
        Box::leak(Box::new(std::sync::Mutex::new(Vec::new())));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(MockWriter::new(buffer))
        .finish();
    let _subscriber_guard = tracing::subscriber::set_default(subscriber);

    let err = CodexErr::UnexpectedStatus(UnexpectedResponseError {
        status: StatusCode::BAD_GATEWAY,
        body: "private response body".into(),
        user_message: None,
        url: Some("https://provider.test/responses?api_key=private-key".into()),
        cf_ray: None,
        request_id: None,
        identity_authorization_error: None,
        identity_error_code: None,
    });
    log_retry(
        request,
        &turn_context,
        &err,
        /*retries*/ 2,
        /*max_retries*/ 5,
        Duration::from_secs(10),
    );

    let logs = String::from_utf8(
        buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    )
    .expect("retry log should be valid utf-8");
    assert!(
        logs.is_empty(),
        "retry intermediate state must not write warn/error logs: {logs}"
    );
}

#[tokio::test]
async fn http_lock_outlasts_retry_deadline_and_next_request() {
    let (session, _turn) = make_session_and_context().await;
    let client = &session.services.model_client;
    let mut stream = client.new_session();
    tokio::time::pause();
    let advice = RetryAfter::from_delay(Duration::from_mins(10)).expect("retry deadline");
    let error = CodexErr::ServerOverloaded.with_retry_after(advice);
    assert!(stream.try_switch_fallback_transport());

    tokio::time::advance(Duration::from_mins(5)).await;
    assert!(!client.responses_websocket_enabled());

    tokio::time::advance(Duration::from_mins(5)).await;
    assert!(tokio::time::Instant::now() >= error.retry_after().expect("deadline").deadline());
    // A 426 on the HTTP POST is not a WebSocket handshake rejection.
    let http_error = CodexErr::UnexpectedStatus(UnexpectedResponseError {
        status: StatusCode::UPGRADE_REQUIRED,
        body: String::new(),
        user_message: None,
        url: None,
        cf_ray: None,
        request_id: None,
        identity_authorization_error: None,
        identity_error_code: None,
    });
    assert!(!http_error.requires_http_fallback());
    assert!(!stream.try_switch_fallback_transport());
    assert!(!client.responses_websocket_enabled());
}

/// Product truth: local3 checklist section 3.1 preserves the server deadline.
#[tokio::test(start_paused = true)]
async fn stream_retry_preserves_short_and_long_server_deadlines() {
    let (session, context) = make_session_and_context().await;
    let context = StepContext::for_test(Arc::new(context));
    let mut client = session.services.model_client.new_session();
    let mut state = ResponsesStreamRetryState::default();
    for advised in [Duration::ZERO, Duration::from_secs(30)] {
        let advice = RetryAfter::from_delay(advised).expect("retry deadline");
        let start = tokio::time::Instant::now();
        handle_response_stream_error(
            &mut state, CodexErr::InternalServerError.with_retry_after(advice),
            &mut client, &session, &context, ResponsesStreamRequest::Sampling,
        ).await.expect("retry allowed");
        assert!((advised..=advised + Duration::from_millis(1)).contains(&start.elapsed()));
    }
}

/// 清单 3.1：处理错误花掉的时间必须计入原服务端截止时间。
#[tokio::test(start_paused = true)]
async fn stream_retry_preserves_deadline_after_error_processing() {
    let (session, turn_context) = make_session_and_context().await;
    let step_context = StepContext::for_test(Arc::new(turn_context));
    let mut client_session = session.services.model_client.new_session();
    let mut retry_state = ResponsesStreamRetryState::default();
    let advice = RetryAfter::from_delay(Duration::from_secs(10)).expect("retry deadline");
    tokio::time::advance(Duration::from_secs(4)).await;
    handle_response_stream_error(
        &mut retry_state,
        CodexErr::InternalServerError.with_retry_after(advice),
        &mut client_session,
        &session,
        &step_context,
        ResponsesStreamRequest::Sampling,
    ).await.expect("retry should be allowed");
    let resumed_at = tokio::time::Instant::now();
    assert!((advice.deadline()..=advice.deadline() + Duration::from_millis(1)).contains(&resumed_at));
}

/// 清单 3.1/3.7：首次失败同样可见，保留官方限流、过载和其他错误输入。
#[tokio::test(start_paused = true)]
async fn first_websocket_retry_is_visible_for_all_server_delay_cases() {
    use codex_protocol::protocol::EventMsg;
    for status in [StatusCode::TOO_MANY_REQUESTS, StatusCode::SERVICE_UNAVAILABLE] {
        for advised in [None, Some(Duration::from_secs(10))] {
            let error = CodexErr::RetryLimit(RetryLimitReachedError { status, request_id: None });
            check_first_retry_notice(error, advised).await;
        }
    }
    for error in [CodexErr::ServerOverloaded, CodexErr::QuotaExceeded] {
        check_first_retry_notice(error, Some(Duration::from_secs(10))).await;
    }

    async fn check_first_retry_notice(error: CodexErr, delay: Option<Duration>) {
        let (session, turn_context, rx) =
            crate::session::tests::make_session_and_context_with_rx().await;
        let context = StepContext::for_test(turn_context);
        let mut client = session.services.model_client.new_session();
        let mut state = ResponsesStreamRetryState::default();
        let error = match delay {
            Some(delay) => error.with_retry_after(RetryAfter::from_delay(delay).expect("deadline")),
            None => error,
        };
        handle_response_stream_error(
            &mut state, error, &mut client, &session, &context, ResponsesStreamRequest::Sampling,
        ).await.expect("retry allowed");
        assert!(std::iter::from_fn(|| rx.try_recv().ok())
            .any(|event| matches!(event.msg, EventMsg::StreamError(_))));
    }
}
