pub mod client;
pub mod manager;
pub mod wire;

pub use crate::agent_runtime::{AgentProcessInfo, AgentRuntime};

pub use client::{
    AcpProcess, AcpStarter, AcpTransport, DefaultAcpStarter, build_acp_args, build_cursor_acp_args,
    build_devin_acp_args, build_opencode_acp_args, resolve_agy_binary, resolve_cline_binary,
    resolve_cursor_binary, resolve_devin_binary, resolve_opencode_binary,
};
pub use manager::{
    AcpConfig, AcpEvent, AcpManager, ResolvedSubagentParent, SendPromptOptions,
    SessionCreateFailedCallback, SessionCreatedCallback, StartSessionOptions,
    SubagentParentResolver,
};
pub use wire::{
    AcpPermissionOption, AcpToolStatus, AcpToolUpdate, AcpUpdateKind, AgentModelInfo,
    CLINE_IMAGE_UNSUPPORTED_CODE, ParsedAcpModels, ParsedPermissionRequest, ParsedSessionUpdate,
    PendingPermissionInfo, RpcError, RpcIncoming, RpcNotification, RpcOutgoingResponse, RpcRequest,
    build_acp_prompt_blocks, build_acp_prompt_text, build_cline_prompt_blocks,
    build_initialize_params, build_permission_cancelled_result, build_permission_selected_result,
    build_session_cancel_params, build_session_load_params, build_session_new_params,
    build_session_prompt_params, build_session_prompt_params_with_blocks,
    build_session_set_config_option_params, build_session_set_mode_params,
    build_session_set_model_params, parse_acp_models, parse_config_option_models,
    parse_permission_request, parse_rpc_line, parse_session_update, select_permission_options,
};
