use super::*;
use codex_app_server_protocol::ThreadSettingsUpdatedNotification;
use codex_protocol::config_types::MultiAgentMode;
use codex_utils_path_uri::LegacyAppPathString;

pub(super) fn with_thread_spawn_agent_metadata(
    source: codex_protocol::protocol::SessionSource,
    agent_nickname: Option<String>,
    agent_role: Option<String>,
) -> codex_protocol::protocol::SessionSource {
    if agent_nickname.is_none() && agent_role.is_none() {
        return source;
    }

    match source {
        codex_protocol::protocol::SessionSource::SubAgent(
            codex_protocol::protocol::SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth,
                agent_path,
                agent_nickname: existing_agent_nickname,
                agent_role: existing_agent_role,
            },
        ) => codex_protocol::protocol::SessionSource::SubAgent(
            codex_protocol::protocol::SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth,
                agent_path,
                agent_nickname: agent_nickname.or(existing_agent_nickname),
                agent_role: agent_role.or(existing_agent_role),
            },
        ),
        _ => source,
    }
}

pub(crate) fn thread_response_active_permission_profile(
    active_permission_profile: Option<codex_protocol::models::ActivePermissionProfile>,
) -> Option<codex_app_server_protocol::ActivePermissionProfile> {
    active_permission_profile.map(Into::into)
}

pub(super) fn thread_cwd_for_api(
    cwd: &AbsolutePathBuf,
) -> Result<LegacyAppPathString, JSONRPCErrorError> {
    cwd.to_str()
        .map(LegacyAppPathString::from_string)
        .ok_or_else(|| internal_error("cannot encode thread cwd: path contains invalid UTF-8"))
}

pub(crate) async fn thread_settings_updated_notification(
    thread_id: ThreadId,
    thread: &CodexThread,
) -> Option<ThreadSettingsUpdatedNotification> {
    let (mut snapshot, selected_service_tier) = thread.resume_config_snapshot().await;
    snapshot.service_tier = selected_service_tier;
    let thread_settings = thread_settings_from_config_snapshot(&snapshot)
        .inspect_err(|error| {
            tracing::warn!(%thread_id, message = %error.message, "cannot publish thread settings");
        })
        .ok()?;
    Some(ThreadSettingsUpdatedNotification {
        thread_id: thread_id.to_string(),
        thread_settings,
    })
}

pub(super) fn thread_settings_from_config_snapshot(
    config_snapshot: &ThreadConfigSnapshot,
) -> Result<ThreadSettings, JSONRPCErrorError> {
    Ok(ThreadSettings {
        disabled_plugin_ids: config_snapshot.disabled_plugin_ids.clone(),
        cwd: thread_cwd_for_api(config_snapshot.cwd())?,
        environments: Some(
            config_snapshot
                .environment_selections()
                .iter()
                .map(Into::into)
                .collect(),
        ),
        approval_policy: config_snapshot.approval_policy.into(),
        approvals_reviewer: config_snapshot.approvals_reviewer.into(),
        sandbox_policy: config_snapshot.sandbox_policy().into(),
        active_permission_profile: thread_response_active_permission_profile(
            config_snapshot.active_permission_profile.clone(),
        ),
        model: config_snapshot.model.clone(),
        model_provider: config_snapshot.model_provider_id.clone(),
        model_provider_is_official: Some(config_snapshot.model_provider_is_official),
        service_tier: config_snapshot.service_tier.clone(),
        effort: config_snapshot.reasoning_effort.clone(),
        summary: config_snapshot.reasoning_summary,
        collaboration_mode: config_snapshot.collaboration_mode.clone(),
        multi_agent_mode: MultiAgentMode::ExplicitRequestOnly,
        personality: config_snapshot.personality,
    })
}

pub(super) fn thread_started_notification(mut thread: Thread) -> ThreadStartedNotification {
    thread.turns.clear();
    ThreadStartedNotification { thread }
}

#[cfg(test)]
pub(crate) fn summary_to_thread(
    summary: ConversationSummary,
fallback_cwd: &AbsolutePathBuf,
) -> Thread {
    let ConversationSummary {
    conversation_id,
path,
preview,
timestamp,
updated_at,
model_provider,
cwd,
cli_version,
source,
git_info,
    } = summary;

    let created_at = parse_datetime(timestamp.as_deref());
let updated_at = parse_datetime(updated_at.as_deref()).or(created_at);
let git_info = git_info.map(|info| ApiGitInfo {
    sha: info.sha,
branch: info.branch,
origin_url: info.origin_url,
    });
let cwd =
    AbsolutePathBuf::relative_to_current_dir(path_utils::normalize_for_native_workdir(cwd))
    .unwrap_or_else(|err| {
    warn!(
    conversation_id = %conversation_id,
path = %path.display(),
"failed to normalize thread cwd while summarizing thread: {err}"
                );
fallback_cwd.clone()
            });

    let thread_id = conversation_id.to_string();
Thread {
    originator: None,
environments: None,
id: thread_id.clone(),
extra: None,
session_id: thread_id,
forked_from_id: None,
attached_to_thread_id: None,
parent_thread_id: None,
preview,
ephemeral: false,
section: None,
section_entered_at: None,
project_id: None,
history_mode: ThreadHistoryMode::Legacy,
model_provider,
created_at: created_at.map(|dt| dt.timestamp()).unwrap_or(0),
model: None,
reasoning_effort: None,
updated_at: updated_at.map(|dt| dt.timestamp()).unwrap_or(0),
recency_at: updated_at.map(|dt| dt.timestamp()),
status: ThreadStatus::NotLoaded,
path: (!path.as_os_str().is_empty()).then_some(path),
cwd: cwd.into(),
cli_version,
agent_nickname: source.get_nickname(),
agent_role: source.get_agent_role(),
source: source.into(),
can_accept_direct_input: None,
thread_source: None,
git_info,
name: None,
daybreak_enabled: None,
daybreak_program_propagation_enrolled: None,
turns: Vec::new(),
    }
}

#[cfg(test)]
#[path = "thread_summary_tests.rs"]
mod thread_summary_tests;
